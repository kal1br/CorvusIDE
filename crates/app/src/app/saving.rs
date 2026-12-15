//! Keep tabs open until the user has resolved every pending save.
use super::{IdeApp, write_atomic};
use gpui_kit::*;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(super) enum ActionAfterSave {
    Save(u64),
    SaveAll,
    Close(u64),
    OpenProject(PathBuf, Option<PathBuf>),
    Quit,
}

impl ActionAfterSave {
    fn includes(&self, id: u64) -> bool {
        match self {
            Self::Save(target) | Self::Close(target) => *target == id,
            Self::OpenProject(..) | Self::Quit | Self::SaveAll => true,
        }
    }
}

#[derive(Debug, PartialEq)]
enum SaveResult {
    Saved,
    Conflict(Option<Vec<u8>>),
}

// None means the user confirmed recreation of a missing file. Never treat
// permissions or other I/O errors as evidence that the file was deleted.
fn save_checked(path: &Path, expected: Option<&[u8]>, text: &str) -> io::Result<SaveResult> {
    let current = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    if current.as_deref() == Some(text.as_bytes()) {
        return Ok(SaveResult::Saved);
    }
    if current.as_deref() != expected {
        return Ok(SaveResult::Conflict(current));
    }
    write_atomic(path, text)?;
    Ok(SaveResult::Saved)
}

impl IdeApp {
    // A native dialog resolves asynchronously. Its answer only applies to
    // the same set of edited documents and the same versions.
    fn revisions(&self, action: &ActionAfterSave) -> Vec<(u64, i64)> {
        self.buffers
            .iter()
            .filter(|b| {
                action.includes(b.id) && (b.dirty || matches!(action, ActionAfterSave::Save(_)))
            })
            .map(|b| (b.id, b.version))
            .collect()
    }

    fn ask(
        &mut self,
        action: ActionAfterSave,
        message: &str,
        detail: &str,
        buttons: &[PromptButton],
        window: &mut Window,
        cx: &mut Context<Self>,
        answer: impl FnOnce(&mut Self, ActionAfterSave, usize, &mut Window, &mut Context<Self>)
        + 'static,
    ) {
        self.prompt_pending = true;
        let revisions = self.revisions(&action);
        let receiver = window.prompt(PromptLevel::Warning, message, Some(detail), buttons, cx);
        let this = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let choice = receiver.await;
                cx.update(|window, cx| {
                    this.update(cx, |this, cx| {
                        this.prompt_pending = false;
                        if this.revisions(&action) != revisions {
                            this.status = "Текст изменился. Повторите действие.".into();
                            cx.notify();
                        } else if let Ok(index) = choice {
                            answer(this, action, index, window, cx);
                        }
                    })
                    .ok();
                })
                .ok();
            })
            .detach();
    }

    pub(super) fn request_action(
        &mut self,
        action: ActionAfterSave,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.prompt_pending || self.file_busy {
            return;
        }
        if matches!(action, ActionAfterSave::Save(_) | ActionAfterSave::SaveAll) {
            self.save_pending(action, None, window, cx);
            return;
        }
        let paths: Vec<_> = self
            .buffers
            .iter()
            .filter(|b| b.dirty && action.includes(b.id))
            .map(|b| b.path.display().to_string())
            .collect();
        if paths.is_empty() {
            self.finish_action(action, window, cx);
            return;
        }
        let save = if paths.len() > 1 {
            "Сохранить все"
        } else {
            "Сохранить"
        };
        self.ask(
            action,
            "Сохранить изменения перед закрытием?",
            &paths.join("\n"),
            &[
                PromptButton::ok(save),
                PromptButton::new("Не сохранять"),
                PromptButton::cancel("Отмена"),
            ],
            window,
            cx,
            |this, action, choice, window, cx| match choice {
                0 => this.save_pending(action, None, window, cx),
                1 => this.finish_action(action, window, cx),
                _ => {}
            },
        );
    }

    fn finish_action(
        &mut self,
        action: ActionAfterSave,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ActionAfterSave::Save(_) | ActionAfterSave::SaveAll => self.git_refresh(cx),
            ActionAfterSave::Close(id) => self.remove_buffer(id, window, cx),
            ActionAfterSave::OpenProject(root, file) => {
                self.replace_project(root, file, window, cx)
            }
            ActionAfterSave::Quit => {
                self.checkpoint(true, true, cx);
                self.persist(cx);
                window.remove_window()
            }
        }
    }

    fn save_pending(
        &mut self,
        action: ActionAfterSave,
        approved: Option<(u64, Option<Vec<u8>>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let php_engine = self.php.as_ref().map(|php| php.engine.clone());
        let mut php_diagnostics = Vec::new();
        for (id, _) in self.revisions(&action) {
            let Some(buffer) = self.buffers.iter_mut().find(|b| b.id == id) else {
                continue;
            };
            let path = buffer.path.display().to_string();
            let text = buffer.editor.read(cx).text().to_string();
            let expected = match &approved {
                Some((target, bytes)) if *target == id => bytes.as_deref(),
                _ => Some(buffer.saved_text.as_bytes()),
            };
            let result = match self
                .agent
                .as_ref()
                .and_then(|a| a.save(&buffer.path, expected, &text))
            {
                Some(Ok(true)) => Ok(SaveResult::Saved),
                Some(Ok(false)) => match fs::read(&buffer.path) {
                    Ok(bytes) => Ok(SaveResult::Conflict(Some(bytes))),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        Ok(SaveResult::Conflict(None))
                    }
                    Err(err) => Err(err),
                },
                Some(Err(err)) => Err(err),
                None => save_checked(&buffer.path, expected, &text),
            };
            match result {
                Ok(SaveResult::Saved) => {
                    buffer.dirty = false;
                    buffer.recovered = false;
                    buffer.autosave_at = None;
                    self.recovery.changed = true;
                    let previous = expected.and_then(|data| std::str::from_utf8(data).ok());
                    let mut history_error = None;
                    if let Some(previous) = previous.filter(|s| *s != text) {
                        self.changes.remember(&buffer.path, previous);
                        if self.preferences.history
                            && let Some(dir) =
                                self.root.as_deref().and_then(super::history::directory)
                        {
                            history_error =
                                super::history::record(&dir, &buffer.path, previous).err();
                        }
                    }
                    buffer.saved_text = text;
                    if buffer.language == super::Language::Php {
                        if let Some(engine) = &php_engine {
                            let diagnostics = engine.upsert_file(&buffer.path, &buffer.saved_text);
                            php_diagnostics.push((buffer.path.clone(), diagnostics));
                        }
                    } else if buffer.opened
                        && let Some(super::ClientSlot::Ready { client, .. }) =
                            self.clients.get(&buffer.language)
                    {
                        let _ = client.did_save(&buffer.uri);
                    }
                    self.refresh_status();
                    self.status.push_str("  ·  сохранено");
                    if let Some(err) = history_error {
                        self.status.push_str(&format!(" · ошибка истории: {err}"));
                    }
                    self.mark_changes(id, true, cx);
                    cx.notify();
                }
                Ok(SaveResult::Conflict(current)) => {
                    let (message, label) = if current.is_some() {
                        (
                            "Файл изменён вне CorvusIDE. Заменить версию на диске?",
                            "Перезаписать",
                        )
                    } else {
                        (
                            "Файл удалён или перемещён. Создать его заново?",
                            "Создать заново",
                        )
                    };
                    self.ask(
                        action,
                        message,
                        &path,
                        &[PromptButton::cancel("Отмена"), PromptButton::new(label)],
                        window,
                        cx,
                        move |this, action, choice, window, cx| {
                            if choice == 1 {
                                this.save_pending(action, Some((id, current)), window, cx);
                            }
                        },
                    );
                    return;
                }
                Err(err) => {
                    self.status = format!("Не удалось сохранить {path}: {err}");
                    cx.notify();
                    return;
                }
            }
        }
        if let Some(php) = &mut self.php {
            for (path, diagnostics) in php_diagnostics {
                php.note_change(&path, diagnostics);
            }
        }
        self.finish_action(action, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::temp_dir;
    use super::{ActionAfterSave, SaveResult, save_checked};
    use std::fs;

    #[test]
    fn tab_actions_are_scoped_but_project_and_window_actions_cover_all_files() {
        for action in [ActionAfterSave::Close(1), ActionAfterSave::Save(1)] {
            assert!(action.includes(1));
            assert!(!action.includes(2));
        }
        for action in [
            ActionAfterSave::Quit,
            ActionAfterSave::OpenProject("project".into(), None),
        ] {
            assert!(action.includes(1) && action.includes(2));
        }
    }

    #[test]
    fn overwrite_requires_consent_for_the_latest_disk_version() {
        let dir = temp_dir("conflict");
        let path = dir.join("main.go");
        fs::write(&path, "other").unwrap();
        let SaveResult::Conflict(first) = save_checked(&path, Some(b"saved"), "mine").unwrap()
        else {
            panic!("expected conflict")
        };
        assert_eq!(fs::read(&path).unwrap(), b"other");
        fs::write(&path, "again").unwrap();
        assert_eq!(
            save_checked(&path, first.as_deref(), "mine").unwrap(),
            SaveResult::Conflict(Some(b"again".to_vec()))
        );
        assert_eq!(fs::read(&path).unwrap(), b"again");
        assert_eq!(
            save_checked(&path, Some(b"again"), "mine").unwrap(),
            SaveResult::Saved
        );
        assert_eq!(fs::read(&path).unwrap(), b"mine");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_file_requires_confirmation_even_when_original_was_empty() {
        let dir = temp_dir("missing");
        let path = dir.join("main.go");
        assert_eq!(
            save_checked(&path, Some(b""), "mine").unwrap(),
            SaveResult::Conflict(None)
        );
        assert!(!path.exists());
        fs::write(&path, "returned").unwrap();
        assert!(matches!(
            save_checked(&path, None, "mine").unwrap(),
            SaveResult::Conflict(Some(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), b"returned");
        fs::remove_file(&path).unwrap();
        assert_eq!(
            save_checked(&path, None, "mine").unwrap(),
            SaveResult::Saved
        );
        assert_eq!(fs::read(&path).unwrap(), b"mine");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn read_failure_does_not_allow_overwrite() {
        let dir = temp_dir("unreadable");
        assert!(save_checked(&dir, Some(b""), "mine").is_err());
        assert!(dir.is_dir());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn matching_disk_text_needs_no_conflict_prompt() {
        let dir = temp_dir("matching");
        let path = dir.join("main.go");
        fs::write(&path, "original").unwrap();
        assert_eq!(
            save_checked(&path, Some(b"original"), "mine").unwrap(),
            SaveResult::Saved
        );
        assert_eq!(fs::read(&path).unwrap(), b"mine");
        assert_eq!(
            save_checked(&path, Some(b"original"), "mine").unwrap(),
            SaveResult::Saved
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
