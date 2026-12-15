use super::{ClientSlot, IdeApp, Language, workspace};
use gpui_kit::{
    component::{
        WindowExt,
        input::{Input, InputState},
        menu::{PopupMenu, PopupMenuItem},
    },
    *,
};
use std::{
    cell::Cell,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, PartialEq)]
enum Operation {
    File,
    Folder,
    Rename,
    Delete,
}

fn destination(parent: &Path, name: &str) -> Result<PathBuf, String> {
    if name.is_empty()
        || name.trim() != name
        || name.ends_with('.')
        || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || name.chars().any(char::is_control)
    {
        return Err("Введите одно имя без разделителей пути и служебных символов".into());
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
    {
        return Err("Это имя зарезервировано Windows".into());
    }
    Ok(parent.join(name))
}

pub(super) fn restore_new(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    let mut tmp =
        tempfile::NamedTempFile::new_in(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    tmp.write_all(text.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}
pub(super) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::MoveFileW;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let (from, to) = (wide(from), wide(to));
        // SAFETY: both UTF-16 paths are NUL-terminated and live through the call.
        // MoveFileW atomically refuses an existing destination.
        if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        if fs::symlink_metadata(to).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(from, to)
    }
}

pub(super) fn moved(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let tail = path.strip_prefix(from).ok()?;
    Some(if tail.as_os_str().is_empty() {
        to.to_owned()
    } else {
        to.join(tail)
    })
}

// Everything that may wait for a WSL share runs on a blocking worker.
fn apply(root: &Path, op: Operation, path: &Path, dir: bool, target: &Path) -> io::Result<()> {
    let parent = target.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if !parent.canonicalize()?.starts_with(root.canonicalize()?) {
        return Err(io::Error::other("Папка находится за пределами проекта"));
    }
    match op {
        Operation::File => fs::File::create_new(target).map(drop),
        Operation::Folder => fs::create_dir(target),
        Operation::Rename => rename_new(path, target),
        Operation::Delete if dir => fs::remove_dir_all(path),
        Operation::Delete => fs::remove_file(path),
    }
}

impl IdeApp {
    pub(super) fn file_menu(
        view: WeakEntity<Self>,
        mut menu: PopupMenu,
        id: &str,
        root: &Path,
    ) -> PopupMenu {
        let Some((dir, path)) = workspace::parse_entry_id(id) else {
            return menu;
        };
        let parent = if dir {
            path.clone()
        } else {
            path.parent().unwrap_or(root).to_owned()
        };
        for (op, label) in [
            (Operation::File, "Новый файл…"),
            (Operation::Folder, "Новая папка…"),
            (Operation::Rename, "Переименовать…"),
            (Operation::Delete, "Удалить…"),
        ] {
            let target = match op {
                Operation::File | Operation::Folder => parent.clone(),
                _ if path == root => continue,
                _ => path.clone(),
            };
            if op == Operation::Rename {
                menu = menu.separator();
            }
            let view = view.clone();
            let item = PopupMenuItem::new(label).on_click(move |_, window, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.file_dialog(op, target.clone(), dir, window, cx)
                });
            });
            menu = menu.item(if op == Operation::Delete {
                item.danger()
            } else {
                item
            });
        }
        let relative = path.strip_prefix(root).unwrap_or(&path);
        menu = menu.separator();
        if !dir {
            let file = path.clone();
            menu = menu.item(PopupMenuItem::new("Добавить в OpenCode").on_click(
                move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.oc_attach(Some(file.clone()), false, window, cx)
                    });
                },
            ));
        }
        for (label, value) in [
            ("Копировать путь", path.as_path()),
            ("Копировать относительный путь", relative),
        ] {
            let value = value.display().to_string();
            menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(value.clone()))
            }));
        }
        menu
    }

    pub(super) fn rename_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.as_deref() else {
            return;
        };
        let selection = if self.tree.focus_handle(cx).is_focused(window) {
            self.tree
                .read(cx)
                .selected_item()
                .and_then(|item| workspace::parse_entry_id(&item.id))
        } else {
            self.buffers
                .iter()
                .find(|b| Some(b.id) == self.active)
                .map(|b| (false, b.path.clone()))
        };
        if let Some((dir, path)) = selection
            && path != root
            && path.starts_with(root)
        {
            self.file_dialog(Operation::Rename, path, dir, window, cx);
        }
    }

    fn file_dialog(
        &mut self,
        op: Operation,
        path: PathBuf,
        dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (title, ok) = match op {
            Operation::File => ("Новый файл", "Создать"),
            Operation::Folder => ("Новая папка", "Создать"),
            Operation::Rename => ("Переименовать", "Переименовать"),
            Operation::Delete if dir => {
                ("Удалить папку со всем содержимым безвозвратно?", "Удалить")
            }
            Operation::Delete => ("Удалить файл безвозвратно?", "Удалить"),
        };
        let initial = if op == Operation::Rename {
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string()
        } else {
            String::new()
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(initial)
                .placeholder("Имя")
        });
        let focus = Cell::new(true);
        let view = cx.weak_entity();
        let generation = self.project_generation;
        window.open_alert_dialog(cx, move |dialog, window, cx| {
            let view = view.clone();
            let path = path.clone();
            let input = input.clone();
            let mut dialog = dialog
                .confirm()
                .title(title)
                .ok_text(ok)
                .cancel_text("Отмена")
                .description(path.display().to_string());
            if op != Operation::Delete {
                if focus.replace(false) {
                    input.focus_handle(cx).focus(window, cx);
                    if op == Operation::Rename {
                        input.update(cx, |input, cx| input.select_all(window, cx));
                    }
                }
                dialog = dialog.child(Input::new(&input));
            } else {
                dialog = dialog.ok_variant(gpui_kit::component::button::ButtonVariant::Danger);
            }
            dialog.on_ok(move |_, window, cx| {
                let name = input.read(cx).value().to_string();
                let _ = view.update(cx, |this, cx| {
                    if this.project_generation != generation {
                        return;
                    }
                    if let Err(message) = this.change_file(op, &path, dir, &name, window, cx) {
                        this.file_error(message, window, cx);
                    }
                });
                true
            })
        });
    }

    fn change_file(
        &mut self,
        op: Operation,
        path: &Path,
        dir: bool,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let root = self.root.as_deref().ok_or("Нет проекта")?;
        if !path.starts_with(root)
            || (path == root && matches!(op, Operation::Rename | Operation::Delete))
        {
            return Err("Нельзя изменить корень проекта".into());
        }
        let parent = if matches!(op, Operation::File | Operation::Folder) {
            path
        } else {
            path.parent().ok_or("Нет родительской папки")?
        };
        if self.file_busy || self.prompt_pending || self.restoring {
            return Err("Дождитесь окончания предыдущей операции".into());
        }
        let target = if op == Operation::Delete {
            if self
                .buffers
                .iter()
                .any(|b| b.path.starts_with(path) && b.dirty)
            {
                return Err("Сначала сохраните или закройте изменённые вкладки".into());
            }
            path.to_owned()
        } else {
            let new = destination(parent, name)?;
            if op == Operation::Rename && path == new {
                return Ok(());
            }
            if self.buffers.iter().any(|b| b.path.starts_with(&new)) {
                return Err("Путь уже открыт в редакторе".into());
            }
            new
        };
        let root = root.to_owned();
        let path = path.to_owned();
        let agent = self.agent.clone();
        self.file_busy = true;
        self.status = format!("Изменение: {}", target.display());
        cx.notify();
        let view = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let (path, target, result) = smol::unblock(move || {
                    let remote=agent.and_then(|a|{
                        let operation=match op{Operation::File=>"file",Operation::Folder=>"folder",Operation::Rename=>"rename",Operation::Delete=>"delete"};
                        a.request(serde_json::json!({"op":operation,"path":a.rel(&target)?,"dir":dir,"source":a.rel(&path)?}))
                    });
                    let result=match remote{Some(result)=>result.and_then(|v|if v=="ok"{Ok(())}else{Err(io::Error::other("Нет подтверждения WSL"))}),None=>apply(&root,op,&path,dir,&target)};
                    (path, target, result)
                })
                .await;
                let _ = cx.update(|window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.file_busy = false;
                        match result {
                            Ok(()) => this.file_changed(op, &path, target, window, cx),
                            Err(err) => {
                                this.file_error(format!("{}: {err}", target.display()), window, cx)
                            }
                        }
                        this.refresh_files(cx);
                    });
                });
            })
            .detach();
        Ok(())
    }

    fn file_error(&mut self, message: String, window: &mut Window, cx: &mut Context<Self>) {
        self.status = message.clone();
        let response = window.prompt(
            PromptLevel::Warning,
            "Операция не выполнена",
            Some(&message),
            &["OK"],
            cx,
        );
        cx.spawn(async move |_, _| {
            let _ = response.await;
        })
        .detach();
        cx.notify();
    }

    fn file_changed(
        &mut self,
        op: Operation,
        path: &Path,
        target: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(op, Operation::Rename | Operation::Delete) {
            self.file_epoch += 1;
            self.forget_locations(path);
        }
        if let Some(parent) = target.parent() {
            self.expanded.insert(parent.to_owned());
        }
        match op {
            Operation::Delete => {
                self.php_file_op(Some(path), None, cx);
                // An edit may have arrived after the confirmation. Keep it open.
                let ids: Vec<_> = self
                    .buffers
                    .iter()
                    .filter(|b| b.path.starts_with(path) && !b.dirty)
                    .map(|b| b.id)
                    .collect();
                for id in ids {
                    self.remove_buffer(id, window, cx);
                }
                self.expanded.retain(|p| !p.starts_with(path));
            }
            Operation::Rename => {
                self.retarget_buffers(path, &target, cx);
                self.php_file_op(Some(path), Some(&target), cx);
                self.checkpoint(true, false, cx);
                self.expanded = self
                    .expanded
                    .drain()
                    .map(|p| moved(&p, path, &target).unwrap_or(p))
                    .collect();
            }
            Operation::File => {
                self.php_file_op(None, Some(&target), cx);
                self.open_file(target, window, cx)
            }
            Operation::Folder => {}
        }
        self.refresh_status();
        cx.notify();
    }

    /// Update open tabs and the tree after `WorkspaceEdit` resource operations
    /// have already been applied on disk.
    pub(super) fn apply_file_ops_ui(
        &mut self,
        ops: &[super::edits::FileOp],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for op in ops {
            match op {
                super::edits::FileOp::Rename { from, to, .. } => {
                    self.file_epoch += 1;
                    self.forget_locations(from);
                    self.retarget_buffers(from, to, cx);
                    self.php_file_op(Some(from), Some(to), cx);
                    self.checkpoint(true, false, cx);
                    self.expanded = self
                        .expanded
                        .drain()
                        .map(|path| moved(&path, from, to).unwrap_or(path))
                        .collect();
                }
                super::edits::FileOp::Delete { path, .. } => {
                    self.file_epoch += 1;
                    self.forget_locations(path);
                    self.php_file_op(Some(path), None, cx);
                    let ids: Vec<_> = self
                        .buffers
                        .iter()
                        .filter(|buffer| buffer.path.starts_with(path))
                        .map(|buffer| buffer.id)
                        .collect();
                    for id in ids {
                        self.remove_buffer(id, window, cx);
                    }
                    self.expanded.retain(|entry| !entry.starts_with(path));
                }
                super::edits::FileOp::Create { path, .. } => {
                    self.php_file_op(None, Some(path), cx);
                    if let Some(parent) = path.parent() {
                        self.expanded.insert(parent.to_path_buf());
                    }
                }
            }
        }
        self.refresh_status();
    }

    pub(super) fn retarget_buffers(&mut self, from: &Path, to: &Path, cx: &mut Context<Self>) {
        let php_engine = self.php.as_ref().map(|php| php.engine.clone());
        let mut php_closes = Vec::new();
        for i in 0..self.buffers.len() {
            let Some(path) = moved(&self.buffers[i].path, from, to) else {
                continue;
            };
            let uri = self.uri_for(&path);
            let text = self.buffers[i].editor.read(cx).text().to_string();
            let prefix: String = text.chars().take(4096).collect();
            let language = Language::from_source(&path, &prefix);
            let old_path = self.buffers[i].path.clone();
            let old_uri = self.buffers[i].uri.clone();
            let old_language = self.buffers[i].language;
            if old_language == Language::Php {
                if let Some(engine) = &php_engine {
                    let token = engine.did_close_begin(&old_path);
                    php_closes.push((old_path.clone(), token));
                    if let Some(php) = &mut self.php {
                        php.note_close(&old_path);
                    }
                }
            } else if self.buffers[i].opened
                && let Some(ClientSlot::Ready { client, .. }) = self.clients.get(&old_language)
            {
                let _ = client.did_close(&old_uri);
            }
            {
                let buffer = &mut self.buffers[i];
                buffer.path = path.clone();
                buffer.uri = uri;
                buffer.language = language;
                buffer.opened = false;
                buffer.diagnostics = 0;
                buffer.editor.update(cx, |state, cx| {
                    let lsp = state.lsp_mut();
                    lsp.inlay_hint_provider = None;
                    lsp.code_action_providers.clear();
                    lsp.hover_provider = None;
                    lsp.definition_provider = None;
                    lsp.completion_provider = None;
                    lsp.show_document = None;
                    if let Some(set) = state.diagnostics_mut() {
                        set.clear();
                    }
                    state.set_highlighter(language.highlighter_name().to_string(), cx);
                });
            }
            if language == Language::Php {
                if let Some(engine) = &php_engine {
                    let diagnostics = engine.did_open(&path, &text);
                    if let Some(php) = &mut self.php {
                        php.note_open(&path, diagnostics);
                    }
                    self.buffers[i].opened = true;
                    let buffer = &self.buffers[i];
                    self.attach_php_providers(buffer, engine.clone(), cx);
                }
            } else if language.has_language_server() && self.ensure_client(language, cx).is_some() {
                self.sync_language_buffers(language, cx);
            }
        }
        self.finish_php_close(php_closes, cx);
        self.refresh_status();
    }
}

#[cfg(test)]
mod tests {
    use super::{Operation, apply, destination, moved, rename_new};
    use std::{fs, path::Path};
    #[test]
    fn file_lifecycle_and_collision() {
        let root = super::super::tests::temp_dir("lifecycle");
        let folder = root.join("nested");
        let file = folder.join("main.go");
        apply(&root, Operation::Folder, &root, true, &folder).unwrap();
        apply(&root, Operation::File, &folder, true, &file).unwrap();
        fs::write(&file, "work").unwrap();
        assert!(apply(&root, Operation::File, &folder, true, &file).is_err());
        let next = folder.join("other.go");
        apply(&root, Operation::Rename, &file, false, &next).unwrap();
        assert_eq!(fs::read(&next).unwrap(), b"work");
        apply(&root, Operation::Delete, &next, false, &next).unwrap();
        assert!(!next.exists());
        apply(&root, Operation::Delete, &folder, true, &folder).unwrap();
        assert!(!folder.exists());
        fs::remove_dir(root).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape() {
        let root = super::super::tests::temp_dir("boundary");
        let project = root.join("project");
        fs::create_dir(&project).unwrap();
        let link = project.join("outside");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        assert!(
            apply(
                &project,
                Operation::File,
                &link,
                true,
                &link.join("unexpected")
            )
            .is_err()
        );
        assert!(!root.join("unexpected").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn validates_single_portable_names() {
        let dir = Path::new("root");
        for name in [
            "", ".", "..", "../file", "a/b", "a\\b", "NUL.txt", "x:stream", "file.", " COM1",
            "COM1",
        ] {
            assert!(destination(dir, name).is_err(), "{name}");
        }
        for name in [".env", "файл.go", "my file.php"] {
            assert_eq!(destination(dir, name).unwrap(), dir.join(name));
        }
    }
    #[test]
    fn rename_preserves_other_files_and_rebases_descendants() {
        let dir = super::super::tests::temp_dir("rename");
        let a = dir.join("a");
        let b = dir.join("b");
        fs::write(&a, "first").unwrap();
        fs::write(&b, "second").unwrap();
        assert!(rename_new(&a, &b).is_err());
        assert_eq!(fs::read(&b).unwrap(), b"second");
        assert_eq!(moved(&a, &a, &b), Some(b.clone()));
        assert_eq!(moved(&a.join("x"), &a, &b), Some(b.join("x")));
        assert_eq!(moved(&dir.join("ab"), &a, &b), None);
        rename_new(&a, &dir.join("c")).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }
}
