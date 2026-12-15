//! Project-local recovery in the user's configuration directory. Never restore
//! by writing a project file. Keep the original baseline for save conflicts.
use super::{IdeApp, Position, session::config_path};
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

/// Upper bound for a recovery snapshot read from disk.
const MAX_RECOVERY_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Draft {
    path: PathBuf,
    text: String,
    base: String,
    line: u32,
    column: u32,
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    root: PathBuf,
    drafts: Vec<Draft>,
}

struct Store {
    path: PathBuf,
    lock: File,
    revision: Mutex<u64>,
}

impl Drop for Store {
    fn drop(&mut self) {
        // Release immediately even if a concurrent fork still has a copy of the descriptor.
        let _ = self.lock.unlock();
    }
}

impl Store {
    fn open(dir: &Path, root: &Path) -> io::Result<(Self, Vec<Draft>)> {
        fs::create_dir_all(dir)?;
        let mut hash = DefaultHasher::new();
        root.hash(&mut hash);
        let path = dir.join(format!("{:016x}.json", hash.finish()));
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.with_extension("lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let too_large = fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_RECOVERY_BYTES);
        if too_large {
            return Err(io::Error::other("Резервная копия слишком большая"));
        }
        let drafts = match fs::read(&path) {
            Ok(data) => {
                let snapshot: Snapshot = serde_json::from_slice(&data)?;
                if snapshot.root != root {
                    return Err(io::Error::other("Другой проект в резервной копии"));
                }
                snapshot.drafts
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(e),
        };
        Ok((
            Self {
                path,
                lock,
                revision: Mutex::new(0),
            },
            drafts,
        ))
    }

    fn commit(&self, revision: u64, snapshot: Snapshot) -> io::Result<()> {
        let temp = if snapshot.drafts.is_empty() {
            None
        } else {
            let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            serde_json::to_writer(&mut file, &snapshot)?;
            file.flush()?;
            file.as_file().sync_data()?;
            Some(file)
        };
        let mut latest = self
            .revision
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if revision <= *latest {
            return Ok(());
        }
        *latest = revision;
        if let Some(file) = temp {
            file.persist(&self.path)?;
        } else if let Err(e) = fs::remove_file(&self.path)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e);
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Recovery {
    store: Option<Arc<Store>>,
    revision: u64,
    pub(super) changed: bool,
    pending: Vec<Draft>,
    tabs: Vec<(u64, PathBuf)>,
    active: Option<u64>,
}

impl IdeApp {
    pub(super) fn begin_recovery(&mut self, root: &Path) {
        self.recovery = Recovery::default();
        let Some(path) = config_path() else { return };
        match Store::open(&path.with_file_name("recovery"), root) {
            Ok((store, drafts)) => {
                self.recovery.store = Some(Arc::new(store));
                self.recovery.pending = drafts;
            }
            Err(e) => self.status = format!("Резервная копия недоступна: {e}"),
        }
    }

    pub(super) fn restore_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let mut count = 0;
        for draft in std::mem::take(&mut self.recovery.pending) {
            let buffer = if let Some(b) = self.buffers.iter_mut().find(|b| b.path == draft.path) {
                if b.dirty {
                    self.recovery.pending.push(draft);
                    continue;
                }
                if b.saved_text == draft.text {
                    continue;
                }
                b.editor
                    .update(cx, |state, cx| state.replace_all(draft.text, window, cx));
                b
            } else {
                self.install_file(draft.path, draft.text, window, cx);
                let Some(buffer) = self.buffers.last_mut() else {
                    continue;
                };
                buffer
            };
            buffer.recovered = true;
            buffer.saved_text = draft.base;
            buffer.dirty = true;
            buffer.editor.update(cx, |state, cx| {
                state.set_cursor_position(Position::new(draft.line, draft.column), window, cx)
            });
            count += 1;
        }
        self.recovery.changed = true;
        count
    }

    pub(super) fn checkpoint(&mut self, synchronous: bool, discard: bool, cx: &mut Context<Self>) {
        if self.restoring || !self.recovery.pending.is_empty() {
            return;
        }
        let Some(root) = self.root.clone() else {
            return;
        };
        if !synchronous {
            let tabs = self
                .buffers
                .iter()
                .map(|b| (b.id, b.path.clone()))
                .collect::<Vec<_>>();
            if tabs != self.recovery.tabs || self.active != self.recovery.active {
                self.recovery.tabs = tabs;
                self.recovery.active = self.active;
                self.persist(cx);
            }
            if !self.recovery.changed {
                return;
            }
        }
        let Some(store) = self.recovery.store.clone() else {
            if self.buffers.iter().any(|b| b.dirty) {
                self.status = "Восстановление недоступно. Сохраните изменения вручную".into();
                cx.notify();
            }
            return;
        };
        self.recovery.changed = false;
        self.recovery.revision += 1;
        let revision = self.recovery.revision;
        let snapshot = Snapshot {
            root,
            drafts: self
                .buffers
                .iter()
                .filter(|b| !discard && b.dirty)
                .map(|b| {
                    let editor = b.editor.read(cx);
                    let pos = editor.cursor_position();
                    Draft {
                        path: b.path.clone(),
                        text: editor.text().to_string(),
                        base: b.saved_text.clone(),
                        line: pos.line,
                        column: pos.character,
                    }
                })
                .collect(),
        };
        if synchronous {
            if let Err(e) = store.commit(revision, snapshot) {
                self.recovery.changed = true;
                self.status = format!("Ошибка резервной копии: {e}");
                cx.notify();
            }
        } else {
            cx.spawn(async move |view, cx| {
                let writer = store.clone();
                if let Err(e) = smol::unblock(move || writer.commit(revision, snapshot)).await {
                    let _ = view.update(cx, |this, cx| {
                        if this
                            .recovery
                            .store
                            .as_ref()
                            .is_some_and(|s| Arc::ptr_eq(s, &store))
                            && this.recovery.revision == revision
                        {
                            this.recovery.changed = true;
                            this.status = format!("Ошибка резервной копии: {e}");
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }
    }

    pub(super) fn watch_recovery(window: &Window, cx: &mut Context<Self>) {
        let handle = window.window_handle();
        let view = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let mut tick = 0;
                loop {
                    smol::Timer::after(Duration::from_secs(1)).await;
                    tick += 1;
                    if cx
                        .update(|window, cx| {
                            view.update(cx, |this, cx| {
                                this.checkpoint(false, false, cx);
                                if this.preferences.autosave
                                    && !this.prompt_pending
                                    && !this.file_busy
                                    && !this.restoring
                                {
                                    let now = std::time::Instant::now();
                                    if let Some(b) = this.buffers.iter_mut().find(|b| {
                                        b.dirty
                                            && !b.recovered
                                            && b.autosave_at.is_some_and(|t| t <= now)
                                    }) {
                                        b.autosave_at = None;
                                        let id = b.id;
                                        this.request_action(
                                            super::ActionAfterSave::Save(id),
                                            window,
                                            cx,
                                        );
                                    }
                                }
                                if tick == 3 || tick == 6 {
                                    this.check_disk(handle, cx);
                                }
                                if tick == 6 {
                                    tick = 0;
                                    this.poll_git(cx);
                                }
                            })
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
    }
}

pub(crate) fn install_panic_log() {
    let Some(path) = config_path().map(|p| p.with_file_name("crash.log")) else {
        return;
    };
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if fs::metadata(&path).is_ok_and(|m| m.len() > 2_000_000) {
            let _ = fs::rename(&path, path.with_extension("previous.log"));
        }
        if let Ok(mut file) = File::options().create(true).append(true).open(&path) {
            let now = std::time::SystemTime::now();
            let trace = std::backtrace::Backtrace::force_capture();
            // Panic payloads can contain source code or credentials.
            let _ = writeln!(
                file,
                "{now:?} CorvusIDE {} thread {:?} location {:?}\n{trace}",
                env!("CARGO_PKG_VERSION"),
                std::thread::current().name(),
                info.location()
            );
        }
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::{Draft, Snapshot, Store};
    #[test]
    fn snapshot_survives_crash_and_preserves_conflict_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        let make = || Snapshot {
            root: root.clone(),
            drafts: vec![Draft {
                path: root.join("file"),
                base: "old".into(),
                text: "правки".into(),
                line: 5,
                column: 2,
            }],
        };
        let (store, _) = Store::open(dir.path(), &root).unwrap();
        assert!(Store::open(dir.path(), &root).is_err());
        store.commit(1, make()).unwrap();
        drop(store);
        let (store, drafts) = Store::open(dir.path(), &root).unwrap();
        assert_eq!(drafts[0].base, "old");
        assert_eq!(drafts[0].text, "правки");
        store
            .commit(
                3,
                Snapshot {
                    root: root.clone(),
                    drafts: vec![],
                },
            )
            .unwrap();
        store.commit(2, make()).unwrap();
        assert!(!store.path.exists());
    }
}
