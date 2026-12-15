//! Validate every edit against the same snapshot before changing any editor.
use super::{agent::Agent, target_path, workspace::WslPathMap};
use lsp_types::{
    DocumentChangeOperation, DocumentChanges, OneOf, Position, ResourceOp, TextDocumentEdit,
    TextEdit, Uri, WorkspaceEdit,
};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone)]
pub(super) struct Snapshot {
    pub version: i64,
    pub text: String,
}

#[derive(Clone)]
pub(super) struct Change {
    pub path: PathBuf,
    pub before: String,
    pub after: String,
}

pub(super) struct Document {
    pub uri: Uri,
    pub version: Option<i32>,
    pub edits: Vec<TextEdit>,
}

/// One file-system operation from `WorkspaceEdit.documentChanges`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FileOp {
    Create {
        path: PathBuf,
        content: String,
        overwrite: bool,
        ignore_if_exists: bool,
    },
    Rename {
        from: PathBuf,
        to: PathBuf,
        overwrite: bool,
        ignore_if_exists: bool,
    },
    Delete {
        path: PathBuf,
        recursive: bool,
        ignore_if_not_exists: bool,
    },
}

/// Result of validating a workspace edit: text edits stay in buffers (as
/// before), file operations are applied transactionally on disk.
#[derive(Clone, Default)]
pub(super) struct Prepared {
    pub changes: Vec<Change>,
    pub ops: Vec<FileOp>,
}

impl Prepared {
    pub(super) fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.ops.is_empty()
    }
}

enum Step {
    Document(Document),
    Create {
        path: PathBuf,
        overwrite: bool,
        ignore_if_exists: bool,
    },
    Rename {
        from: PathBuf,
        to: PathBuf,
        overwrite: bool,
        ignore_if_exists: bool,
    },
    Delete {
        path: PathBuf,
        recursive: bool,
        ignore_if_not_exists: bool,
    },
}

fn document_from(edit: TextDocumentEdit) -> Document {
    Document {
        uri: edit.text_document.uri,
        version: edit.text_document.version,
        edits: edit
            .edits
            .into_iter()
            .map(|e| match e {
                OneOf::Left(e) => e,
                OneOf::Right(a) => a.text_edit,
            })
            .collect(),
    }
}

fn uri_path(map: &Option<WslPathMap>, uri: &Uri, operation: &str) -> Result<PathBuf, String> {
    target_path(map, uri).ok_or_else(|| {
        format!(
            "Неподдерживаемый URI операции {operation}: {}",
            uri.as_str()
        )
    })
}

fn parse_steps(edit: WorkspaceEdit, map: &Option<WslPathMap>) -> Result<Vec<Step>, String> {
    match edit.document_changes {
        Some(DocumentChanges::Operations(items)) => items
            .into_iter()
            .map(|item| match item {
                DocumentChangeOperation::Edit(edit) => Ok(Step::Document(document_from(edit))),
                DocumentChangeOperation::Op(ResourceOp::Create(create)) => Ok(Step::Create {
                    path: uri_path(map, &create.uri, "create")?,
                    overwrite: create
                        .options
                        .as_ref()
                        .and_then(|o| o.overwrite)
                        .unwrap_or(false),
                    ignore_if_exists: create
                        .options
                        .as_ref()
                        .and_then(|o| o.ignore_if_exists)
                        .unwrap_or(false),
                }),
                DocumentChangeOperation::Op(ResourceOp::Rename(rename)) => Ok(Step::Rename {
                    from: uri_path(map, &rename.old_uri, "rename")?,
                    to: uri_path(map, &rename.new_uri, "rename")?,
                    overwrite: rename
                        .options
                        .as_ref()
                        .and_then(|o| o.overwrite)
                        .unwrap_or(false),
                    ignore_if_exists: rename
                        .options
                        .as_ref()
                        .and_then(|o| o.ignore_if_exists)
                        .unwrap_or(false),
                }),
                DocumentChangeOperation::Op(ResourceOp::Delete(delete)) => Ok(Step::Delete {
                    path: uri_path(map, &delete.uri, "delete")?,
                    recursive: delete
                        .options
                        .as_ref()
                        .and_then(|o| o.recursive)
                        .unwrap_or(false),
                    ignore_if_not_exists: delete
                        .options
                        .as_ref()
                        .and_then(|o| o.ignore_if_not_exists)
                        .unwrap_or(false),
                }),
            })
            .collect(),
        Some(DocumentChanges::Edits(items)) => Ok(items
            .into_iter()
            .map(|edit| Step::Document(document_from(edit)))
            .collect()),
        None => Ok(edit
            .changes
            .unwrap_or_default()
            .into_iter()
            .map(|(uri, edits)| {
                Step::Document(Document {
                    uri,
                    version: None,
                    edits,
                })
            })
            .collect()),
    }
}

/// Text-edit documents of a workspace edit (used for previews and tests).
pub(super) fn documents(edit: WorkspaceEdit) -> Result<Vec<Document>, String> {
    match edit.document_changes {
        Some(DocumentChanges::Operations(items)) => Ok(items
            .into_iter()
            .filter_map(|item| match item {
                DocumentChangeOperation::Edit(edit) => Some(document_from(edit)),
                DocumentChangeOperation::Op(_) => None,
            })
            .collect()),
        Some(DocumentChanges::Edits(items)) => Ok(items.into_iter().map(document_from).collect()),
        None => Ok(edit
            .changes
            .unwrap_or_default()
            .into_iter()
            .map(|(uri, edits)| Document {
                uri,
                version: None,
                edits,
            })
            .collect()),
    }
}

/// True if the workspace edit contains any text edit or resource operation.
pub(super) fn has_payload(edit: &WorkspaceEdit) -> bool {
    match &edit.document_changes {
        Some(DocumentChanges::Operations(items)) => !items.is_empty(),
        Some(DocumentChanges::Edits(items)) => items.iter().any(|d| !d.edits.is_empty()),
        None => edit
            .changes
            .as_ref()
            .is_some_and(|changes| changes.values().any(|edits| !edits.is_empty())),
    }
}

/// Combine text-only workspace edits (for `source.fixAll` with several
/// actions) into one edit. Returns `None` if resource operations are present.
pub(super) fn merge_text_edits(edits: &[WorkspaceEdit]) -> Option<WorkspaceEdit> {
    let mut changes: HashMap<Uri, Vec<TextEdit>> = HashMap::new();
    let mut any = false;
    for edit in edits {
        if matches!(edit.document_changes, Some(DocumentChanges::Operations(_))) {
            return None;
        }
        for doc in documents(edit.clone()).ok()? {
            if doc.edits.is_empty() {
                continue;
            }
            any = true;
            changes.entry(doc.uri).or_default().extend(doc.edits);
        }
    }
    any.then(|| WorkspaceEdit {
        changes: Some(changes),
        ..Default::default()
    })
}

fn offset(text: &str, lines: &[usize], pos: Position) -> Option<usize> {
    let row = pos.line as usize;
    let start = *lines.get(row)?;
    let end = lines.get(row + 1).map(|n| n - 1).unwrap_or(text.len());
    let line = text[start..end]
        .strip_suffix('\r')
        .unwrap_or(&text[start..end]);
    let mut units = 0;
    for (byte, ch) in line.char_indices() {
        if units == pos.character {
            return Some(start + byte);
        }
        units += ch.len_utf16() as u32;
        if units > pos.character {
            return None;
        }
    }
    (units == pos.character).then_some(start + line.len())
}

pub(super) fn apply(text: &str, edits: Vec<TextEdit>) -> Result<String, String> {
    let lines: Vec<_> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let mut ranges = Vec::with_capacity(edits.len());
    for edit in edits {
        let start =
            offset(text, &lines, edit.range.start).ok_or("Недопустимое начало правки LSP")?;
        let end = offset(text, &lines, edit.range.end).ok_or("Недопустимый конец правки LSP")?;
        ranges.push((start, end, edit.new_text));
    }
    ranges.sort_by_key(|(start, end, _)| (*start, *end));
    let mut result = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end, new) in ranges {
        if start < cursor || end < start {
            return Err("Некорректные или пересекающиеся правки LSP".into());
        }
        result.push_str(&text[cursor..start]);
        result.push_str(&new);
        cursor = end;
    }
    result.push_str(&text[cursor..]);
    Ok(result)
}

fn lexical_inside(root: &Path, path: &Path) -> bool {
    path != root
        && path.starts_with(root)
        && !path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
}

fn validate_new_path(canonical: &Path, root: &Path, path: &Path) -> Result<(), String> {
    if super::opencode::sensitive(path) {
        return Err(format!(
            "Защищённый файл нельзя изменять: {}",
            path.display()
        ));
    }
    if !lexical_inside(root, path) {
        return Err(format!("Недопустимый путь правки: {}", path.display()));
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("Нет родительской папки: {}", path.display()))?;
    let parent_canonical = parent
        .canonicalize()
        .map_err(|err| format!("{}: {err}", parent.display()))?;
    if !parent_canonical.starts_with(canonical) {
        return Err(format!("Путь вне проекта: {}", path.display()));
    }
    if fs::symlink_metadata(path).is_ok() {
        let target = path
            .canonicalize()
            .map_err(|err| format!("{}: {err}", path.display()))?;
        if !target.starts_with(canonical) || target == canonical {
            return Err(format!("Путь вне проекта: {}", path.display()));
        }
    }
    Ok(())
}

fn validate_existing_disk(
    canonical: &Path,
    root: &Path,
    path: &Path,
    allow_dir: bool,
) -> Result<(), String> {
    if super::opencode::sensitive(path) {
        return Err(format!(
            "Защищённый файл нельзя изменять: {}",
            path.display()
        ));
    }
    if !lexical_inside(root, path) {
        return Err(format!("Недопустимый путь правки: {}", path.display()));
    }
    let target = path
        .canonicalize()
        .map_err(|err| format!("{}: {err}", path.display()))?;
    if !target.starts_with(canonical) || target == canonical {
        return Err(format!("Путь вне проекта: {}", path.display()));
    }
    let meta = fs::metadata(&target).map_err(|err| err.to_string())?;
    if !meta.is_file() && !(allow_dir && meta.is_dir()) {
        return Err(format!("Недопустимый путь правки: {}", path.display()));
    }
    Ok(())
}

fn read_from_disk(path: &Path, agent: Option<&Agent>) -> Result<String, String> {
    if let Some(agent) = agent
        && let Some(text) = agent.read(path)
    {
        return Ok(text);
    }
    fs::read_to_string(path).map_err(|err| format!("{}: {err}", path.display()))
}

fn disk_meta(path: &Path, agent: Option<&Agent>) -> Result<Option<bool>, String> {
    if let Some(agent) = agent
        && let Some(result) = agent.stat(path)
    {
        let (exists, is_dir) = result.map_err(|err| err.to_string())?;
        return Ok(exists.then_some(is_dir));
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta.is_dir())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

fn map_renamed(path: &Path, renames: &[(PathBuf, PathBuf)]) -> PathBuf {
    let mut current = path.to_path_buf();
    for (from, to) in renames {
        if current == *from {
            current = to.clone();
        } else if let Ok(tail) = current.strip_prefix(from) {
            current = to.join(tail);
        }
    }
    current
}

fn reverse_renamed(path: &Path, renames: &[(PathBuf, PathBuf)]) -> Option<PathBuf> {
    for (from, to) in renames.iter().rev() {
        if path == to {
            return Some(from.clone());
        }
        if let Ok(tail) = path.strip_prefix(to) {
            return Some(from.join(tail));
        }
    }
    None
}

fn virtual_meta(
    path: &Path,
    overlay: &HashMap<PathBuf, Option<String>>,
    open: &HashMap<PathBuf, Snapshot>,
    agent: Option<&Agent>,
    renames: &[(PathBuf, PathBuf)],
) -> Result<Option<bool>, String> {
    if let Some(entry) = overlay.get(path) {
        return Ok(entry.as_ref().map(|_| false));
    }
    if open.contains_key(path) {
        return Ok(Some(false));
    }
    if let Some(is_dir) = disk_meta(path, agent)? {
        return Ok(Some(is_dir));
    }
    if let Some(old) = reverse_renamed(path, renames) {
        if let Some(entry) = overlay.get(&old) {
            return Ok(entry.as_ref().map(|_| false));
        }
        if open.contains_key(&old) {
            return Ok(Some(false));
        }
        return disk_meta(&old, agent);
    }
    Ok(None)
}

fn virtual_read(
    path: &Path,
    overlay: &HashMap<PathBuf, Option<String>>,
    open: &HashMap<PathBuf, Snapshot>,
    agent: Option<&Agent>,
    renames: &[(PathBuf, PathBuf)],
) -> Result<String, String> {
    if let Some(entry) = overlay.get(path) {
        return entry
            .as_ref()
            .cloned()
            .ok_or_else(|| format!("Файл удалён: {}", path.display()));
    }
    if let Some(snapshot) = open.get(path) {
        return Ok(snapshot.text.clone());
    }
    if let Ok(text) = read_from_disk(path, agent) {
        return Ok(text);
    }
    if let Some(old) = reverse_renamed(path, renames) {
        return virtual_read(&old, overlay, open, agent, &[]);
    }
    read_from_disk(path, agent)
}

fn move_open(open: &mut HashMap<PathBuf, Snapshot>, from: &Path, to: &Path) {
    let keys: Vec<_> = open
        .keys()
        .filter(|path| path.starts_with(from))
        .cloned()
        .collect();
    for key in keys {
        if let Some(snapshot) = open.remove(&key) {
            let tail = key.strip_prefix(from).unwrap_or(Path::new(""));
            let target = if tail.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(tail)
            };
            open.insert(target, snapshot);
        }
    }
}

fn remove_open_under(open: &mut HashMap<PathBuf, Snapshot>, path: &Path) {
    open.retain(|key, _| !key.starts_with(path));
}

fn prepare_steps(
    root: &Path,
    map: &Option<WslPathMap>,
    steps: Vec<Step>,
    mut open: HashMap<PathBuf, Snapshot>,
    agent: Option<&Agent>,
) -> Result<Prepared, String> {
    let canonical = root.canonicalize().map_err(|err| err.to_string())?;
    let mut overlay: HashMap<PathBuf, Option<String>> = HashMap::new();
    let mut renames: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut ops: Vec<FileOp> = Vec::new();
    let mut create_index: HashMap<PathBuf, usize> = HashMap::new();
    let mut created: HashSet<PathBuf> = HashSet::new();
    let mut changes: Vec<Change> = Vec::new();
    let mut seen_docs: HashSet<PathBuf> = HashSet::new();

    for step in steps {
        match step {
            Step::Create {
                path,
                overwrite,
                ignore_if_exists,
            } => {
                let path = map_renamed(&path, &renames);
                validate_new_path(&canonical, root, &path)?;
                let existing = virtual_meta(&path, &overlay, &open, agent, &renames)?.is_some();
                if existing {
                    if ignore_if_exists {
                        continue;
                    }
                    if !overwrite {
                        return Err(format!("Файл уже существует: {}", path.display()));
                    }
                    if let Some(is_dir) = virtual_meta(&path, &overlay, &open, agent, &renames)?
                        && is_dir
                    {
                        return Err(format!(
                            "Нельзя перезаписать папку файлом: {}",
                            path.display()
                        ));
                    }
                }
                let index = ops.len();
                ops.push(FileOp::Create {
                    path: path.clone(),
                    content: String::new(),
                    overwrite,
                    ignore_if_exists,
                });
                create_index.insert(path.clone(), index);
                created.insert(path.clone());
                overlay.insert(path, Some(String::new()));
            }
            Step::Rename {
                from,
                to,
                overwrite,
                ignore_if_exists,
            } => {
                let from = map_renamed(&from, &renames);
                let to = map_renamed(&to, &renames);
                if from == to {
                    continue;
                }
                let from_meta = virtual_meta(&from, &overlay, &open, agent, &renames)?;
                let Some(is_dir) = from_meta else {
                    return Err(format!(
                        "Источник переименования не найден: {}",
                        from.display()
                    ));
                };
                if from.canonicalize().is_ok() {
                    validate_existing_disk(&canonical, root, &from, true)?;
                } else {
                    validate_new_path(&canonical, root, &from)?;
                }
                validate_new_path(&canonical, root, &to)?;
                let to_meta = virtual_meta(&to, &overlay, &open, agent, &renames)?;
                if let Some(to_is_dir) = to_meta {
                    if ignore_if_exists {
                        continue;
                    }
                    if !overwrite {
                        return Err(format!(
                            "Цель переименования уже существует: {}",
                            to.display()
                        ));
                    }
                    if to_is_dir != is_dir {
                        return Err(format!(
                            "Нельзя заменить папку файлом или наоборот: {}",
                            to.display()
                        ));
                    }
                    overlay.remove(&to);
                }
                if let Some(index) = create_index.remove(&from) {
                    let content = overlay.remove(&from).flatten().unwrap_or_default();
                    if let Some(FileOp::Create {
                        path, content: op, ..
                    }) = ops.get_mut(index)
                    {
                        *path = to.clone();
                        *op = content.clone();
                    }
                    created.remove(&from);
                    created.insert(to.clone());
                    create_index.insert(to.clone(), index);
                    overlay.insert(to.clone(), Some(content));
                    move_open(&mut open, &from, &to);
                    renames.push((from, to));
                    continue;
                }
                if is_dir {
                    // Directories are mapped through `renames`; no file content.
                    created.remove(&from);
                    move_open(&mut open, &from, &to);
                } else {
                    let content = virtual_read(&from, &overlay, &open, agent, &renames)?;
                    overlay.insert(from.clone(), None);
                    overlay.insert(to.clone(), Some(content));
                    created.remove(&from);
                    move_open(&mut open, &from, &to);
                }
                renames.push((from.clone(), to.clone()));
                ops.push(FileOp::Rename {
                    from,
                    to,
                    overwrite,
                    ignore_if_exists,
                });
            }
            Step::Delete {
                path,
                recursive,
                ignore_if_not_exists,
            } => {
                let path = map_renamed(&path, &renames);
                let meta = virtual_meta(&path, &overlay, &open, agent, &renames)?;
                let Some(is_dir) = meta else {
                    if ignore_if_not_exists {
                        continue;
                    }
                    return Err(format!("Файл для удаления не найден: {}", path.display()));
                };
                if is_dir && !recursive {
                    return Err(format!(
                        "Сервер запросил удаление папки без рекурсии: {}",
                        path.display()
                    ));
                }
                if path.canonicalize().is_ok() {
                    validate_existing_disk(&canonical, root, &path, true)?;
                } else {
                    validate_new_path(&canonical, root, &path)?;
                }
                create_index.remove(&path);
                created.remove(&path);
                overlay.insert(path.clone(), None);
                remove_open_under(&mut open, &path);
                ops.push(FileOp::Delete {
                    path,
                    recursive,
                    ignore_if_not_exists,
                });
            }
            Step::Document(doc) => {
                let raw = target_path(map, &doc.uri).ok_or("Неподдерживаемый URI правки")?;
                let path = map_renamed(&raw, &renames);
                if !seen_docs.insert(path.clone()) {
                    return Err("Повторная правка документа в одном запросе".into());
                }
                let is_created = created.contains(&path);
                if fs::symlink_metadata(&path).is_ok() {
                    validate_existing_disk(&canonical, root, &path, false)?;
                } else {
                    validate_new_path(&canonical, root, &path)?;
                }
                let before = if is_created {
                    overlay
                        .get(&path)
                        .and_then(|entry| entry.clone())
                        .unwrap_or_default()
                } else if let Some(snapshot) = open.remove(&path) {
                    if doc.version.is_some_and(|v| v as i64 != snapshot.version) {
                        return Err(format!("Устаревшая версия: {}", path.display()));
                    }
                    snapshot.text
                } else if let Some(entry) = overlay.get(&path) {
                    let text = entry
                        .clone()
                        .ok_or_else(|| format!("Файл удалён: {}", path.display()))?;
                    // gopls uses version zero for documents outside the open
                    // overlay; newly created files have no version yet.
                    if doc.version.is_some_and(|v| v != 0)
                        && !is_created
                        && !created.contains(&path)
                    {
                        return Err("Сервер ожидает другую версию закрытого файла".into());
                    }
                    text
                } else {
                    if doc.version.is_some_and(|v| v != 0) {
                        return Err("Сервер ожидает другую версию закрытого файла".into());
                    }
                    virtual_read(&path, &overlay, &open, agent, &renames)?
                };
                let after = apply(&before, doc.edits)?;
                overlay.insert(path.clone(), Some(after.clone()));
                if created.contains(&path) {
                    if let Some(index) = create_index.get(&path).copied()
                        && let Some(FileOp::Create { content, .. }) = ops.get_mut(index)
                    {
                        *content = after;
                    }
                } else if before != after {
                    changes.push(Change {
                        path,
                        before,
                        after,
                    });
                }
            }
        }
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Prepared { changes, ops })
}

/// Validate text-edit documents against open snapshots; never writes files.
pub(super) fn prepare(
    root: &Path,
    map: &Option<WslPathMap>,
    docs: Vec<Document>,
    open: HashMap<PathBuf, Snapshot>,
) -> Result<Vec<Change>, String> {
    let steps: Vec<_> = docs.into_iter().map(Step::Document).collect();
    prepare_steps(root, map, steps, open, None).map(|prepared| prepared.changes)
}

/// Validate a full `WorkspaceEdit` (text edits + create/rename/delete).
pub(super) fn prepare_workspace(
    root: &Path,
    map: &Option<WslPathMap>,
    edit: WorkspaceEdit,
    open: HashMap<PathBuf, Snapshot>,
    agent: Option<&Agent>,
) -> Result<Prepared, String> {
    let steps = parse_steps(edit, map)?;
    prepare_steps(root, map, steps, open, agent)
}

fn backup_path(path: &Path, counter: &mut u64) -> PathBuf {
    let parent = path.parent().unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    *counter += 1;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    parent.join(format!(
        ".corvus-undo-{name}-{}-{stamp}-{counter}",
        std::process::id()
    ))
}

struct Backend<'a> {
    root: &'a Path,
    canonical: PathBuf,
    agent: Option<&'a Agent>,
}

impl Backend<'_> {
    fn stat(&self, path: &Path) -> Result<Option<bool>, String> {
        match disk_meta(path, self.agent)? {
            Some(is_dir) => Ok(Some(is_dir)),
            None => Ok(None),
        }
    }
    fn create_new(&self, path: &Path, content: &str) -> Result<(), String> {
        if let Some(agent) = self.agent {
            let rel = agent
                .rel(path)
                .ok_or_else(|| format!("Путь вне проекта WSL: {}", path.display()))?;
            match agent.save(path, None, content) {
                Some(Ok(true)) => Ok(()),
                Some(Ok(false)) => Err(format!("Файл уже существует: {}", path.display())),
                Some(Err(err)) => Err(format!("{}: {err}", path.display())),
                None => {
                    let _ = rel;
                    Err("Агент WSL недоступен".into())
                }
            }
        } else {
            super::files::restore_new(path, content)
                .map_err(|err| format!("{}: {err}", path.display()))
        }
    }
    fn rename_new(&self, from: &Path, to: &Path) -> Result<(), String> {
        if let Some(agent) = self.agent {
            let source = agent
                .rel(from)
                .ok_or_else(|| format!("Путь вне проекта WSL: {}", from.display()))?;
            let target = agent
                .rel(to)
                .ok_or_else(|| format!("Путь вне проекта WSL: {}", to.display()))?;
            agent
                .operation(serde_json::json!({
                    "op": "rename",
                    "source": source,
                    "path": target
                }))
                .map(|_| ())
                .map_err(|err| format!("{} → {}: {err}", from.display(), to.display()))
        } else {
            super::files::rename_new(from, to)
                .map_err(|err| format!("{} → {}: {err}", from.display(), to.display()))
        }
    }
    fn remove(&self, path: &Path, is_dir: bool) -> Result<(), String> {
        if let Some(agent) = self.agent {
            let rel = agent
                .rel(path)
                .ok_or_else(|| format!("Путь вне проекта WSL: {}", path.display()))?;
            agent
                .operation(serde_json::json!({
                    "op": "delete",
                    "path": rel,
                    "dir": is_dir
                }))
                .map(|_| ())
                .map_err(|err| format!("{}: {err}", path.display()))
        } else if is_dir {
            fs::remove_dir_all(path).map_err(|err| format!("{}: {err}", path.display()))
        } else {
            fs::remove_file(path).map_err(|err| format!("{}: {err}", path.display()))
        }
    }
    fn validate(&self, path: &Path, existing: bool, allow_dir: bool) -> Result<(), String> {
        if super::opencode::sensitive(path) {
            return Err(format!(
                "Защищённый файл нельзя изменять: {}",
                path.display()
            ));
        }
        if !lexical_inside(self.root, path) {
            return Err(format!("Недопустимый путь правки: {}", path.display()));
        }
        let parent = path
            .parent()
            .ok_or_else(|| format!("Нет родительской папки: {}", path.display()))?;
        let parent_canonical = parent
            .canonicalize()
            .map_err(|err| format!("{}: {err}", parent.display()))?;
        if !parent_canonical.starts_with(&self.canonical) {
            return Err(format!("Путь вне проекта: {}", path.display()));
        }
        if existing {
            let target = path
                .canonicalize()
                .map_err(|err| format!("{}: {err}", path.display()))?;
            if !target.starts_with(&self.canonical) || target == self.canonical {
                return Err(format!("Путь вне проекта: {}", path.display()));
            }
            let meta = fs::metadata(&target).map_err(|err| err.to_string())?;
            if !meta.is_file() && !(allow_dir && meta.is_dir()) {
                return Err(format!("Недопустимый путь правки: {}", path.display()));
            }
        }
        Ok(())
    }
}

enum Undo {
    Created {
        path: PathBuf,
        backup: Option<(PathBuf, bool)>,
    },
    Renamed {
        from: PathBuf,
        to: PathBuf,
        backup: Option<(PathBuf, bool)>,
    },
    Deleted {
        path: PathBuf,
        backup: PathBuf,
    },
}

fn rollback(backend: &Backend<'_>, undo: Vec<Undo>) -> Result<(), String> {
    let mut errors = Vec::new();
    for item in undo.into_iter().rev() {
        let result = match item {
            Undo::Created { path, backup } => {
                let is_dir = backend.stat(&path).ok().flatten().unwrap_or(false);
                let remove = backend.remove(&path, is_dir);
                if let Some((backup, _)) = backup {
                    remove.and_then(|_| backend.rename_new(&backup, &path))
                } else {
                    remove
                }
            }
            Undo::Renamed { from, to, backup } => {
                let result = backend.rename_new(&to, &from);
                if let Some((backup, _)) = backup {
                    result.and_then(|_| backend.rename_new(&backup, &to))
                } else {
                    result
                }
            }
            Undo::Deleted { path, backup } => backend.rename_new(&backup, &path),
        };
        if let Err(err) = result {
            errors.push(err);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// Apply file operations atomically as far as possible: on failure every
/// previous create/rename/delete is reverted.
pub(super) fn apply_ops(
    root: &Path,
    _map: &Option<WslPathMap>,
    agent: Option<&Agent>,
    ops: &[FileOp],
) -> Result<(), String> {
    let canonical = root.canonicalize().map_err(|err| err.to_string())?;
    let backend = Backend {
        root,
        canonical,
        agent,
    };
    let mut undo: Vec<Undo> = Vec::new();
    let mut cleanup: Vec<(PathBuf, bool)> = Vec::new();
    let mut counter = 0u64;

    for op in ops {
        let result = (|| -> Result<(), String> {
            match op {
                FileOp::Create {
                    path,
                    content,
                    overwrite,
                    ignore_if_exists,
                } => {
                    let meta = backend.stat(path)?;
                    backend.validate(path, meta.is_some(), false)?;
                    let backup = if let Some(is_dir) = meta {
                        if *ignore_if_exists {
                            return Ok(());
                        }
                        if !*overwrite {
                            return Err(format!("Файл уже существует: {}", path.display()));
                        }
                        if is_dir {
                            return Err(format!(
                                "Нельзя перезаписать папку файлом: {}",
                                path.display()
                            ));
                        }
                        let backup = backup_path(path, &mut counter);
                        backend.rename_new(path, &backup)?;
                        Some((backup, false))
                    } else {
                        None
                    };
                    if let Err(err) = backend.create_new(path, content) {
                        if let Some((backup, _)) = &backup {
                            let _ = backend.rename_new(backup, path);
                        }
                        return Err(err);
                    }
                    if let Some((backup, _)) = backup {
                        cleanup.push((backup.clone(), false));
                        undo.push(Undo::Created {
                            path: path.clone(),
                            backup: Some((backup, false)),
                        });
                    } else {
                        undo.push(Undo::Created {
                            path: path.clone(),
                            backup: None,
                        });
                    }
                }
                FileOp::Rename {
                    from,
                    to,
                    overwrite,
                    ignore_if_exists,
                } => {
                    let from_meta = backend
                        .stat(from)?
                        .ok_or_else(|| format!("Источник не найден: {}", from.display()))?;
                    backend.validate(from, true, true)?;
                    let to_meta = backend.stat(to)?;
                    backend.validate(to, to_meta.is_some(), true)?;
                    let backup = if let Some(to_is_dir) = to_meta {
                        if *ignore_if_exists {
                            return Ok(());
                        }
                        if !*overwrite {
                            return Err(format!(
                                "Цель переименования уже существует: {}",
                                to.display()
                            ));
                        }
                        if to_is_dir != from_meta {
                            return Err(format!(
                                "Нельзя заменить папку файлом или наоборот: {}",
                                to.display()
                            ));
                        }
                        let backup = backup_path(to, &mut counter);
                        backend.rename_new(to, &backup)?;
                        Some((backup, to_is_dir))
                    } else {
                        None
                    };
                    if let Err(err) = backend.rename_new(from, to) {
                        if let Some((backup, _)) = &backup {
                            let _ = backend.rename_new(backup, to);
                        }
                        return Err(err);
                    }
                    if let Some((backup, is_dir)) = backup {
                        cleanup.push((backup.clone(), is_dir));
                        undo.push(Undo::Renamed {
                            from: from.clone(),
                            to: to.clone(),
                            backup: Some((backup, is_dir)),
                        });
                    } else {
                        undo.push(Undo::Renamed {
                            from: from.clone(),
                            to: to.clone(),
                            backup: None,
                        });
                    }
                }
                FileOp::Delete {
                    path,
                    recursive,
                    ignore_if_not_exists,
                } => {
                    let Some(is_dir) = backend.stat(path)? else {
                        if *ignore_if_not_exists {
                            return Ok(());
                        }
                        return Err(format!("Файл не найден: {}", path.display()));
                    };
                    if is_dir && !*recursive {
                        return Err(format!(
                            "Удаление папки без рекурсии запрещено: {}",
                            path.display()
                        ));
                    }
                    backend.validate(path, true, true)?;
                    let backup = backup_path(path, &mut counter);
                    backend.rename_new(path, &backup)?;
                    cleanup.push((backup.clone(), is_dir));
                    undo.push(Undo::Deleted {
                        path: path.clone(),
                        backup,
                    });
                }
            }
            Ok(())
        })();
        if let Err(err) = result {
            let rollback_err = rollback(&backend, undo);
            return Err(match rollback_err {
                Ok(()) => err,
                Err(rollback) => format!("{err}; откат неполный: {rollback}"),
            });
        }
    }

    // Committed: delete temporary backups. Cleanup errors must not undo a
    // successful edit, so they are ignored.
    for (path, is_dir) in cleanup {
        let _ = backend.remove(&path, is_dir);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use corvus_core::lsp::LspClient;
    use lsp_types::Range;
    use serde_json::json;

    fn edit(row: u32, start: u32, end: u32, new: &str) -> TextEdit {
        TextEdit::new(
            Range::new(Position::new(row, start), Position::new(row, end)),
            new.into(),
        )
    }

    fn workspace(value: serde_json::Value) -> WorkspaceEdit {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn applies_unordered_utf16_ranges_and_keeps_crlf() {
        assert_eq!(
            apply(
                "😺é cat\r\ncat",
                vec![
                    edit(1, 0, 3, "dog"),
                    edit(0, 4, 7, "dog"),
                    edit(0, 2, 3, "я")
                ]
            )
            .unwrap(),
            "😺я dog\r\ndog"
        );
        assert_eq!(
            apply("a", vec![edit(0, 0, 0, "1"), edit(0, 0, 0, "2")]).unwrap(),
            "12a"
        );
    }

    #[test]
    fn rejects_invalid_boundaries_and_overlaps() {
        for edits in [
            vec![edit(0, 1, 2, "")],
            vec![edit(0, 0, 3, ""), edit(0, 2, 4, "")],
            vec![edit(1, 0, 0, "")],
            vec![edit(0, 3, 2, "")],
        ] {
            assert!(apply("😺ab", edits).is_err());
        }
    }

    #[test]
    fn versioned_edits_use_open_text_and_never_write_files() {
        let root = super::super::tests::temp_dir("edits");
        let path = root.join("a.go");
        fs::write(&path, "disk").unwrap();
        let uri = url::Url::from_file_path(&path).unwrap().to_string();
        let open = || {
            HashMap::from([(
                path.clone(),
                Snapshot {
                    version: 3,
                    text: "unsaved".into(),
                },
            )])
        };
        let docs = |version| {
            documents(serde_json::from_value(json!({"documentChanges":[{"textDocument":{"uri":uri,"version":version},"edits":[edit(0,0,7,"new")]}]})).unwrap()).unwrap()
        };
        assert!(prepare(&root, &None, docs(2), open()).is_err());
        let changes = prepare(&root, &None, docs(3), open()).unwrap();
        assert_eq!(changes[0].before, "unsaved");
        assert_eq!(changes[0].after, "new");
        let changes = documents(
            serde_json::from_value(json!({"changes":{(uri):[edit(0,0,4,"plain")]}})).unwrap(),
        )
        .unwrap();
        assert_eq!(
            prepare(&root, &None, changes, HashMap::new()).unwrap()[0].after,
            "plain"
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "disk");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn maps_linux_server_uri_to_the_original_wsl_share() {
        let map = WslPathMap::from_unc(Path::new(r"\\wsl.localhost\Ubuntu\home\user")).unwrap();
        let uri = "file:///home/user/my%20file.go".parse().unwrap();
        assert_eq!(
            target_path(&Some(map), &uri).unwrap(),
            PathBuf::from(r"\\wsl.localhost\Ubuntu\home\user\my file.go")
        );
    }

    #[test]
    fn creates_renames_and_deletes_files_with_rollback() {
        let root = super::super::tests::temp_dir("ops");
        let old = root.join("old.go");
        let new = root.join("new.go");
        let fresh = root.join("fresh.go");
        fs::write(&old, "package old\n").unwrap();
        let old_uri = url::Url::from_file_path(&old).unwrap().to_string();
        let new_uri = url::Url::from_file_path(&new).unwrap().to_string();
        let fresh_uri = url::Url::from_file_path(&fresh).unwrap().to_string();

        let create_edit = workspace(json!({
            "documentChanges": [
                {"kind": "create", "uri": fresh_uri},
                {"textDocument": {"uri": fresh_uri, "version": null},
                 "edits": [{"range": {"start": {"line": 0, "character": 0},
                                      "end": {"line": 0, "character": 0}},
                            "newText": "package fresh\n"}]}
            ]
        }));
        let prepared = prepare_workspace(&root, &None, create_edit, HashMap::new(), None).unwrap();
        assert!(prepared.changes.is_empty());
        assert_eq!(prepared.ops.len(), 1);
        assert!(matches!(
            &prepared.ops[0],
            FileOp::Create { path, content, .. } if path == &fresh && content == "package fresh\n"
        ));
        apply_ops(&root, &None, None, &prepared.ops).unwrap();
        assert_eq!(fs::read_to_string(&fresh).unwrap(), "package fresh\n");

        let rename_edit = workspace(json!({
            "documentChanges": [
                {"kind": "rename", "oldUri": old_uri, "newUri": new_uri},
                {"textDocument": {"uri": new_uri, "version": 2},
                 "edits": [{"range": {"start": {"line": 0, "character": 8},
                                      "end": {"line": 0, "character": 11}},
                            "newText": "new"}]}
            ]
        }));
        let prepared = prepare_workspace(
            &root,
            &None,
            rename_edit,
            HashMap::from([(
                old.clone(),
                Snapshot {
                    version: 2,
                    text: "package old\n".into(),
                },
            )]),
            None,
        )
        .unwrap();
        assert_eq!(prepared.ops.len(), 1);
        assert_eq!(prepared.changes.len(), 1);
        assert_eq!(prepared.changes[0].path, new);
        assert_eq!(prepared.changes[0].before, "package old\n");
        assert_eq!(prepared.changes[0].after, "package new\n");
        apply_ops(&root, &None, None, &prepared.ops).unwrap();
        assert!(!old.exists());
        assert_eq!(fs::read_to_string(&new).unwrap(), "package old\n");

        let delete_edit = workspace(json!({
            "documentChanges": [{"kind": "delete", "uri": new_uri}]
        }));
        let prepared = prepare_workspace(&root, &None, delete_edit, HashMap::new(), None).unwrap();
        apply_ops(&root, &None, None, &prepared.ops).unwrap();
        assert!(!new.exists());
        assert!(fresh.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_operations_reject_escape_sensitive_and_bad_options() {
        let root = super::super::tests::temp_dir("op-guard");
        let outside = super::super::tests::temp_dir("op-outside");
        let inside = root.join("main.go");
        fs::write(&inside, "package main\n").unwrap();
        let outside_file = outside.join("x.go");
        fs::write(&outside_file, "x").unwrap();
        let uri = |path: &Path| url::Url::from_file_path(path).unwrap().to_string();

        let sensitive = workspace(json!({
            "documentChanges": [{"kind": "create", "uri": uri(&root.join(".env"))}]
        }));
        assert!(prepare_workspace(&root, &None, sensitive, HashMap::new(), None).is_err());

        let escape = workspace(json!({
            "documentChanges": [{"kind": "delete", "uri": uri(&outside_file)}]
        }));
        assert!(prepare_workspace(&root, &None, escape, HashMap::new(), None).is_err());

        let existing = workspace(json!({
            "documentChanges": [{"kind": "create", "uri": uri(&inside)}]
        }));
        assert!(prepare_workspace(&root, &None, existing.clone(), HashMap::new(), None).is_err());
        let ignored = workspace(json!({
            "documentChanges": [{"kind": "create", "uri": uri(&inside),
                "options": {"ignoreIfExists": true}}]
        }));
        assert!(prepare_workspace(&root, &None, ignored, HashMap::new(), None).is_ok());

        // Deleting a non-empty directory requires recursive.
        let folder = root.join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a.go"), "a").unwrap();
        let delete_dir = workspace(json!({
            "documentChanges": [{"kind": "delete", "uri": uri(&folder)}]
        }));
        assert!(prepare_workspace(&root, &None, delete_dir, HashMap::new(), None).is_err());
        let skip = workspace(json!({
            "documentChanges": [{"kind": "delete", "uri": uri(&root.join("missing.go")),
                "options": {"ignoreIfNotExists": true}}]
        }));
        assert!(prepare_workspace(&root, &None, skip, HashMap::new(), None).is_ok());

        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape_for_file_operations() {
        let root = super::super::tests::temp_dir("symlink-root");
        let outside = super::super::tests::temp_dir("symlink-outside");
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let target = root.join("link").join("new.go");
        let uri = url::Url::from_file_path(&target).unwrap().to_string();
        let edit = workspace(json!({
            "documentChanges": [{"kind": "create", "uri": uri}]
        }));
        assert!(prepare_workspace(&root, &None, edit, HashMap::new(), None).is_err());
        fs::remove_dir_all(root).ok();
        fs::remove_dir_all(outside).ok();
    }

    #[test]
    fn apply_ops_rolls_back_on_later_failure() {
        let root = super::super::tests::temp_dir("rollback");
        let a = root.join("a.go");
        let b = root.join("b.go");
        fs::write(&a, "package a\n").unwrap();
        let ops = vec![
            FileOp::Create {
                path: root.join("created.go"),
                content: "x".into(),
                overwrite: false,
                ignore_if_exists: false,
            },
            FileOp::Rename {
                from: a.clone(),
                to: b.clone(),
                overwrite: false,
                ignore_if_exists: false,
            },
            FileOp::Delete {
                path: root.join("missing.go"),
                recursive: false,
                ignore_if_not_exists: false,
            },
        ];
        assert!(apply_ops(&root, &None, None, &ops).is_err());
        assert!(a.exists());
        assert!(!b.exists());
        assert!(!root.join("created.go").exists());

        let delete_then_fail = vec![
            FileOp::Delete {
                path: a.clone(),
                recursive: false,
                ignore_if_not_exists: false,
            },
            FileOp::Rename {
                from: root.join("missing.go"),
                to: b.clone(),
                overwrite: false,
                ignore_if_exists: false,
            },
        ];
        assert!(apply_ops(&root, &None, None, &delete_then_fail).is_err());
        assert_eq!(fs::read_to_string(&a).unwrap(), "package a\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn merges_text_edits_and_keeps_operations_separate() {
        let uri: Uri = "file:///tmp/a.go".parse().unwrap();
        let first = workspace(json!({
            "changes": {(uri.as_str()): [{"range": {"start": {"line": 0, "character": 0},
                "end": {"line": 0, "character": 0}}, "newText": "a"}]}
        }));
        let second = workspace(json!({
            "documentChanges": [{"textDocument": {"uri": uri.as_str(), "version": 1},
                "edits": [{"range": {"start": {"line": 1, "character": 0},
                    "end": {"line": 1, "character": 0}}, "newText": "b"}]}]
        }));
        let merged = merge_text_edits(&[first.clone(), second]).unwrap();
        assert_eq!(merged.changes.as_ref().unwrap()[&uri].len(), 2);
        let with_op = workspace(json!({
            "documentChanges": [{"kind": "create", "uri": "file:///tmp/new.go"}]
        }));
        assert!(merge_text_edits(&[first, with_op]).is_none());
    }

    #[test]
    fn applies_multi_file_workspace_edit_with_utf16_and_multiline_edits() {
        let root = super::super::tests::temp_dir("multi-text");
        let first = root.join("a.go");
        let second = root.join("b.go");
        fs::write(&first, "package a\n// 😺 cat\n").unwrap();
        fs::write(&second, "package b\n\nfunc old() {}\n").unwrap();
        let first_uri = url::Url::from_file_path(&first).unwrap().to_string();
        let second_uri = url::Url::from_file_path(&second).unwrap().to_string();
        let edit = workspace(json!({
            "changes": {
                (first_uri): [
                    {"range": {"start": {"line": 0, "character": 8},
                               "end": {"line": 0, "character": 9}},
                     "newText": "α"},
                    {"range": {"start": {"line": 1, "character": 3},
                               "end": {"line": 1, "character": 5}},
                     "newText": "dog"}
                ],
                (second_uri): [{
                    "range": {"start": {"line": 2, "character": 0},
                              "end": {"line": 2, "character": 13}},
                    "newText": "func new() {}\nfunc again() {}"
                }]
            }
        }));

        let prepared = prepare_workspace(&root, &None, edit, HashMap::new(), None).unwrap();
        assert!(prepared.ops.is_empty());
        assert_eq!(prepared.changes.len(), 2);
        assert_eq!(prepared.changes[0].path, first);
        assert_eq!(prepared.changes[0].before, "package a\n// 😺 cat\n");
        assert_eq!(prepared.changes[0].after, "package α\n// dog cat\n");
        assert_eq!(prepared.changes[1].path, second);
        assert_eq!(prepared.changes[1].before, "package b\n\nfunc old() {}\n");
        assert_eq!(
            prepared.changes[1].after,
            "package b\n\nfunc new() {}\nfunc again() {}\n"
        );
        // Text edits are prepared for the open buffers, never written to disk.
        assert_eq!(
            fs::read_to_string(&first).unwrap(),
            "package a\n// 😺 cat\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn multi_file_edit_prefers_unsaved_buffers_and_rejects_stale_versions() {
        let root = super::super::tests::temp_dir("multi-open");
        let a = root.join("a.go");
        let b = root.join("b.go");
        fs::write(&a, "disk a").unwrap();
        fs::write(&b, "disk b").unwrap();
        let a_uri = url::Url::from_file_path(&a).unwrap().to_string();
        let b_uri = url::Url::from_file_path(&b).unwrap().to_string();
        let edit = |a_version: serde_json::Value, b_version: serde_json::Value| {
            workspace(json!({
                "documentChanges": [
                    {"textDocument": {"uri": a_uri, "version": a_version},
                     "edits": [{"range": {"start": {"line": 0, "character": 0},
                                          "end": {"line": 0, "character": 9}},
                                "newText": "open a"}]},
                    {"textDocument": {"uri": b_uri, "version": b_version},
                     "edits": [{"range": {"start": {"line": 0, "character": 6},
                                          "end": {"line": 0, "character": 6}},
                                "newText": "!"}]}
                ]
            }))
        };
        let snapshots = || {
            HashMap::from([(
                a.clone(),
                Snapshot {
                    version: 4,
                    text: "unsaved a".into(),
                },
            )])
        };

        let prepared =
            prepare_workspace(&root, &None, edit(json!(4), json!(null)), snapshots(), None)
                .unwrap();
        assert_eq!(prepared.changes.len(), 2);
        assert_eq!(prepared.changes[0].path, a);
        assert_eq!(prepared.changes[0].before, "unsaved a");
        assert_eq!(prepared.changes[0].after, "open a");
        assert_eq!(prepared.changes[1].path, b);
        assert_eq!(prepared.changes[1].before, "disk b");
        assert_eq!(prepared.changes[1].after, "disk b!");
        assert_eq!(fs::read_to_string(&a).unwrap(), "disk a");
        assert_eq!(fs::read_to_string(&b).unwrap(), "disk b");

        // A stale open-buffer version rejects the whole multi-file edit.
        let err = prepare_workspace(&root, &None, edit(json!(3), json!(null)), snapshots(), None)
            .err()
            .expect("stale open version must fail");
        assert!(err.contains("Устаревшая версия"), "{err}");
        // A non-zero version for a file that is not open is also a conflict.
        let err = prepare_workspace(&root, &None, edit(json!(4), json!(2)), snapshots(), None)
            .err()
            .expect("closed file version must fail");
        assert!(err.contains("закрытого файла"), "{err}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rollback_restores_overwritten_target_and_removes_created_file() {
        let root = super::super::tests::temp_dir("rollback-overwrite");
        let source = root.join("source.go");
        let target = root.join("target.go");
        let created = root.join("created.go");
        fs::write(&source, "source\n").unwrap();
        fs::write(&target, "original\n").unwrap();
        let ops = vec![
            FileOp::Create {
                path: created.clone(),
                content: "fresh\n".into(),
                overwrite: false,
                ignore_if_exists: false,
            },
            FileOp::Rename {
                from: source.clone(),
                to: target.clone(),
                overwrite: true,
                ignore_if_exists: false,
            },
            FileOp::Delete {
                path: root.join("missing.go"),
                recursive: false,
                ignore_if_not_exists: false,
            },
        ];
        assert!(apply_ops(&root, &None, None, &ops).is_err());
        assert_eq!(fs::read_to_string(&source).unwrap(), "source\n");
        assert_eq!(fs::read_to_string(&target).unwrap(), "original\n");
        assert!(!created.exists());
        let leftovers: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".corvus-undo-")
            })
            .collect();
        assert!(leftovers.is_empty(), "backup file was not cleaned up");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "requires local Go and gopls"]
    fn real_gopls_imports() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("main.go");
        let text = "package main\nfunc main(){fmt.Println(1)}\n";
        fs::write(&path, text).unwrap();
        fs::write(
            root.join("go.mod"),
            "module example.com/corvus\n\ngo 1.22\n",
        )
        .unwrap();
        let uri = url::Url::from_file_path(&path).unwrap().to_string();
        let client = LspClient::spawn("gopls", &[], root).unwrap();
        client.initialize(root).unwrap();
        client.did_open(&uri, "go", text).unwrap();
        let params = serde_json::json!({"textDocument":{"uri":uri},"range":{"start":{"line":0,"character":0},"end":{"line":2,"character":0}},"context":{"only":["source.organizeImports"],"diagnostics":[]}});
        let reply = client
            .request_value("textDocument/codeAction", params)
            .unwrap();
        let action = &reply[0];
        assert_eq!(action["kind"], "source.organizeImports", "{reply}");
        assert!(action["command"].is_null(), "{reply}");
        let mut docs = documents(serde_json::from_value(action["edit"].clone()).unwrap()).unwrap();
        let result = apply(text, docs.pop().unwrap().edits).unwrap();
        assert!(result.contains("import \"fmt\""), "{result}");
    }
    #[test]
    #[ignore = "requires local Go and gopls"]
    fn real_gopls_rename_references_and_format() {
        let root = super::super::tests::temp_dir("gopls");
        let main = root.join("main.go");
        let other = root.join("greet.go");
        let text = "package main\nfunc main(){ Greet() }\n";
        fs::write(&main, text).unwrap();
        fs::write(&other, "package main\nfunc Greet() {}\n").unwrap();
        fs::write(
            root.join("go.mod"),
            "module example.com/corvus\n\ngo 1.22\n",
        )
        .unwrap();
        let uri = url::Url::from_file_path(&main).unwrap().to_string();
        let client = LspClient::spawn("gopls", &[], &root).unwrap();
        client.initialize(&root).unwrap();
        client.did_open(&uri, "go", text).unwrap();
        let refs = client.references(&uri, 1, 14).unwrap();
        assert_eq!(refs.as_array().unwrap().len(), 2, "{refs}");
        let response = client.rename(&uri, 1, 14, "Welcome").unwrap();
        let docs = documents(serde_json::from_value(response.clone()).unwrap()).unwrap();
        let snapshots = HashMap::from([(
            main.clone(),
            Snapshot {
                version: 1,
                text: text.into(),
            },
        )]);
        let changes =
            prepare(&root, &None, docs, snapshots).unwrap_or_else(|e| panic!("{e}: {response}"));
        assert_eq!(changes.len(), 2);
        assert!(changes.iter().all(|c| c.after.contains("Welcome")));
        let edits = serde_json::from_value(client.formatting(&uri, 4, false).unwrap()).unwrap();
        assert!(apply(text, edits).unwrap().contains("main() { Greet() }"));
        assert_eq!(fs::read_to_string(main).unwrap(), text);
        client.did_close(&uri).unwrap();
        drop(client);
        fs::remove_dir_all(root).unwrap();
    }
}
