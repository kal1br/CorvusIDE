use super::*;
use crate::providers::LspProviders;
use commands::{Choice, Prompt};
use gpui_kit::component::input::CodeActionProvider;
use lsp_types::CodeAction;
use serde_json::json;
use std::{cell::RefCell, io::Write, process::Stdio};

pub(super) struct Actions {
    provider: Rc<LspProviders>,
    path: PathBuf,
    snapshot: RefCell<Option<Rope>>,
}
impl Actions {
    pub(super) fn new(provider: Rc<LspProviders>, path: PathBuf) -> Self {
        Self {
            provider,
            path,
            snapshot: Default::default(),
        }
    }
}
impl CodeActionProvider for Actions {
    fn id(&self) -> SharedString {
        "corvus-lsp".into()
    }
    fn code_actions(
        &self,
        e: Entity<EditorState>,
        range: std::ops::Range<usize>,
        _: &mut Window,
        c: &mut App,
    ) -> Task<Result<Vec<CodeAction>>> {
        let text = e.read(c).text().clone();
        let provider = self.provider.clone();
        let uri = provider.uri.clone();
        let client = provider.client.clone();
        let start = LspProviders::position(&text, range.start);
        let end = LspProviders::position(&text, range.end);
        let diagnostics = client
            .diagnostics(&uri)
            .into_iter()
            .filter(|v| {
                serde_json::from_value::<lsp_types::Range>(v["range"].clone())
                    .is_ok_and(|r| r.start <= end && r.end >= start)
            })
            .collect::<Vec<_>>();
        self.snapshot.replace(Some(text));
        let map = provider.path_map.clone();
        let path = self.path.clone();
        c.background_spawn(async move {
            let params = json!({
                "textDocument":{"uri":uri},
                "range":{"start":start,"end":end},
                "context":{"diagnostics":diagnostics}
            });
            let reply =
                smol::unblock(move || client.request_value("textDocument/codeAction", params))
                    .await?;
            let items = reply
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| serde_json::from_value::<CodeAction>(v.clone()).ok())
                .filter(|action| action.disabled.is_none() && action.command.is_none())
                .filter(|action| {
                    action
                        .edit
                        .clone()
                        .and_then(|edit| edits::documents(edit).ok())
                        .is_some_and(|docs| {
                            docs.len() == 1
                                && target_path(&map, &docs[0].uri).as_ref() == Some(&path)
                        })
                })
                .collect();
            Ok(items)
        })
    }
    fn perform_code_action(
        &self,
        e: Entity<EditorState>,
        a: CodeAction,
        _: bool,
        w: &mut Window,
        c: &mut App,
    ) -> Task<Result<()>> {
        let Some(old) = self.snapshot.borrow_mut().take() else {
            return Task::ready(Ok(()));
        };
        if let Some(edit) = a.edit
            && let Ok(mut docs) = edits::documents(edit)
            && docs.len() == 1
            && let Some(doc) = docs.pop()
            && target_path(&self.provider.path_map, &doc.uri).as_ref() == Some(&self.path)
            && let Ok(new) = edits::apply(&old.to_string(), doc.edits)
        {
            // GPUI calls perform_code_action with the editor already borrowed.
            w.defer(c, move |w, c| {
                e.update(c, |s, c| {
                    if s.text() != &old {
                        return;
                    }
                    let pos = s.cursor_position();
                    s.replace_all(new, w, c);
                    s.set_cursor_position(pos, w, c)
                })
            });
        }
        Task::ready(Ok(()))
    }
}
#[derive(Default)]
pub(super) struct State {
    pub(super) branch: String,
    pub(super) labels: Rc<HashMap<PathBuf, String>>,
    history: std::collections::VecDeque<(PathBuf, String)>,
    files: Vec<(String, String)>,
    repo_root: bool,
    request: u64,
    pub(super) selection: u64,
    pub(super) preview: Option<Preview>,
    pub(super) snapshot: Option<super::snapshot::Snapshot>,
    pending: Vec<Arc<Proposal>>,
    pub(super) before: HashMap<PathBuf, String>,
    scan: u64,
    pub(super) reported: HashMap<PathBuf, (String, String)>,
}
impl State {
    pub(super) fn remember(&mut self, path: &Path, text: &str) {
        if text.len() > 512 * 1024 || opencode::sensitive(path) {
            return;
        }
        self.history.push_front((path.into(), text.into()));
        self.history.truncate(32)
    }
}
#[derive(Clone, Copy, PartialEq, Default)]
enum Kind {
    #[default]
    Edit,
    Created,
    Deleted,
}
struct Proposal {
    kind: Kind,
    path: PathBuf,
    before: String,
    after: String,
    agent: bool,
}
pub(super) struct Preview {
    title: String,
    patch: String,
    staged: Option<bool>,
    proposal: Option<Arc<Proposal>>,
    ranges: Vec<Fragment>,
}

pub(super) fn git(root: &Path, args: &[&str], patch: Option<&str>) -> Result<String, String> {
    let mut cmd = agent::command(root, "git")?;
    cmd.args(["--literal-pathspecs", "-c", "color.ui=false"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(if patch.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    if let Some(patch) = patch {
        let _ = child.stdin.take().unwrap().write_all(patch.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr)
            .trim()
            .chars()
            .take(500)
            .collect());
    }
    String::from_utf8(out.stdout).map_err(|_| "Git вернул данные не в UTF-8".into())
}
fn files(output: &str) -> Vec<(String, String)> {
    output
        .split_terminator('\0')
        .filter_map(|row| {
            let path = row.get(3..)?;
            if row.as_bytes().get(2) != Some(&b' ')
                || !Path::new(path)
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                return None;
            }
            Some((row.get(..2)?.to_string(), path.to_owned()))
        })
        .collect()
}
type Fragment = (std::ops::Range<usize>, std::ops::Range<usize>);
fn reviewed_diff(old: &str, new: &str) -> (String, Vec<Fragment>) {
    let offsets = |s: &str| {
        std::iter::once(0)
            .chain(s.match_indices('\n').map(|(i, _)| i + 1))
            .chain(std::iter::once(s.len()))
            .collect::<Vec<_>>()
    };
    let (a, b) = (offsets(old), offsets(new));
    let text = similar::TextDiff::configure()
        .timeout(Duration::from_millis(150))
        .diff_lines(old, new);
    let mut patch = String::new();
    let mut ranges = vec![];
    for h in text.unified_diff().iter_hunks() {
        let ops = h.ops();
        if let (Some(first), Some(last)) = (ops.first(), ops.last()) {
            ranges.push((
                a[first.old_range().start]..a[last.old_range().end],
                b[first.new_range().start]..b[last.new_range().end],
            ));
            patch.push_str(&h.to_string());
        }
    }
    (patch, ranges)
}
fn diff(old: &str, new: &str) -> String {
    similar::TextDiff::configure()
        .timeout(Duration::from_millis(150))
        .diff_lines(old, new)
        .unified_diff()
        .header("до", "после")
        .to_string()
}
fn hunk(patch: &str, n: usize) -> Option<String> {
    let parts = patch
        .match_indices("\n@@ ")
        .map(|(i, _)| i + 1)
        .collect::<Vec<_>>();
    let start = *parts.get(n)?;
    let end = parts.get(n + 1).copied().unwrap_or(patch.len());
    Some(format!("{}{}", &patch[..parts[0]], &patch[start..end]))
}
fn scan(
    root: &Path,
    paths: &[String],
    open: HashMap<PathBuf, String>,
    find: &str,
    replace: &str,
) -> Result<Vec<Arc<Proposal>>, String> {
    let base = root.canonicalize().map_err(|e| e.to_string())?;
    let mut total = 0;
    let mut rows = vec![];
    for path in paths {
        let path = root.join(path);
        if opencode::sensitive(&path)
            || !path.canonicalize().is_ok_and(|p| p.starts_with(&base))
            || !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 1024 * 1024)
        {
            continue;
        }
        let Some(before) = open
            .get(&path)
            .cloned()
            .or_else(|| fs::read_to_string(&path).ok())
        else {
            continue;
        };
        if before.contains('\0') || !before.contains(find) {
            continue;
        }
        let size = before
            .len()
            .saturating_add(before.matches(find).count().saturating_mul(replace.len()));
        total += size;
        if total > 16 * 1024 * 1024 || rows.len() >= 200 {
            return Err("Слишком много замен. Уточните запрос".into());
        }
        let after = before.replace(find, replace);
        if before != after {
            rows.push(Arc::new(Proposal {
                kind: Kind::Edit,
                path,
                before,
                after,
                agent: false,
            }))
        }
    }
    Ok(rows)
}
impl IdeApp {
    pub(super) fn local_history(&mut self, w: &mut Window, c: &mut Context<Self>) {
        let Some(b) = self.buffers.iter().find(|b| Some(b.id) == self.active) else {
            return;
        };
        let rows = self
            .changes
            .history
            .iter()
            .enumerate()
            .filter(|(_, (path, _))| *path == b.path)
            .map(|(i, (_, text))| {
                (
                    format!(
                        "Версия {}  ·  {} строк  ·  {}",
                        i + 1,
                        text.lines().count(),
                        text.trim().chars().take(50).collect::<String>()
                    ),
                    Choice::Revision(b.id, Arc::new(text.clone())),
                )
            })
            .collect();
        self.picker(Some(rows), w, c)
    }
    pub(super) fn restore_version(&mut self, id: u64, text: Arc<String>, c: &mut Context<Self>) {
        if let Some(b) = self.buffers.iter().find(|b| b.id == id) {
            self.offer(
                b.path.clone(),
                b.editor.read(c).text().to_string(),
                (*text).clone(),
                c,
            )
        }
    }
    pub(super) fn show_changes(&mut self, c: &mut Context<Self>) {
        self.sidebar_view = SidebarView::Changes;
        self.sidebar_visible = true;
        self.git_refresh(c)
    }
    pub(super) fn git_refresh(&mut self, c: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.changes.request += 1;
        let token = (self.project_generation, self.changes.request);
        c.spawn(async move |view, c| {
            let (branch, rows, repo_root) = smol::unblock(move || {
                let branch = git(&root, &["branch", "--show-current"], None).unwrap_or_default();
                let prefix = git(&root, &["rev-parse", "--show-prefix"], None).unwrap_or_default();
                let prefix = prefix.trim_end_matches(['\n', '\r']);
                let rows = git(
                    &root,
                    &[
                        "status",
                        "--short",
                        "-z",
                        "--no-renames",
                        "-uall",
                        "--",
                        ".",
                    ],
                    None,
                )
                .map(|s| {
                    files(&s)
                        .into_iter()
                        .filter_map(|(status, path)| {
                            Some((status, path.strip_prefix(prefix)?.to_owned()))
                        })
                        .collect::<Vec<_>>()
                });
                (branch.trim().to_owned(), rows, prefix.is_empty())
            })
            .await;
            let _ = view.update(c, |a, c| {
                if token == (a.project_generation, a.changes.request) {
                    a.changes.repo_root = repo_root && rows.is_ok();
                    a.changes.branch = if rows.is_err() {
                        "Git недоступен".into()
                    } else if branch.is_empty() {
                        "HEAD".into()
                    } else {
                        branch
                    };
                    a.changes.files = rows.unwrap_or_default();
                    if let Some(root) = &a.root {
                        a.changes.labels = Rc::new(
                            a.changes
                                .files
                                .iter()
                                .map(|(s, p)| (root.join(p), s.trim().into()))
                                .collect(),
                        );
                    }
                    c.notify()
                }
            });
        })
        .detach();
        c.notify()
    }
    pub(super) fn git_mutate(&mut self, args: Vec<String>, c: &mut Context<Self>) {
        self.run_git(args, None, c)
    }
    fn run_git(&mut self, args: Vec<String>, patch: Option<String>, c: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        if args[0] == "commit" && !self.changes.repo_root {
            self.status = "Для коммита откройте корень Git-репозитория".into();
            c.notify();
            return;
        }
        if args[0] == "switch" && self.buffers.iter().any(|b| b.dirty) {
            self.status = "Перед сменой ветки сохраните изменения".into();
            c.notify();
            return;
        }
        let generation = self.project_generation;
        c.spawn(async move |view, c| {
            let reply = smol::unblock(move || {
                git(
                    &root,
                    &args.iter().map(String::as_str).collect::<Vec<_>>(),
                    patch.as_deref(),
                )
            })
            .await;
            let _ = view.update(c, |a, c| {
                if generation == a.project_generation {
                    a.status = match reply {
                        Ok(t) => t.lines().next().unwrap_or("Git · Готово").to_string(),
                        Err(s) => format!("Git · {s}"),
                    };
                    a.changes.preview = None;
                    a.refresh_files(c);
                    for id in a.buffers.iter().map(|b| b.id).collect::<Vec<_>>() {
                        a.mark_changes(id, true, c)
                    }
                    a.git_refresh(c)
                }
            });
        })
        .detach()
    }
    pub(super) fn branches(&mut self, w: &mut Window, c: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let view = c.weak_entity();
        let generation = self.project_generation;
        w.spawn(c, async move |c| {
            let names =
                smol::unblock(move || git(&root, &["branch", "--format=%(refname:short)"], None))
                    .await;
            let _ = c.update(|w, c| {
                let _ = view.update(c, |a, c| {
                    if generation == a.project_generation {
                        match names {
                            Ok(names) => a.picker(
                                Some(
                                    names
                                        .lines()
                                        .map(|s| (s.into(), Choice::Branch(s.into())))
                                        .collect(),
                                ),
                                w,
                                c,
                            ),
                            Err(e) => {
                                a.status = e;
                                c.notify()
                            }
                        }
                    }
                });
            });
        })
        .detach()
    }
    pub(super) fn blame(&mut self, c: &mut Context<Self>) {
        let Some(root) = &self.root else { return };
        let Some(b) = self.buffers.iter().find(|b| Some(b.id) == self.active) else {
            return;
        };
        let Ok(path) = b.path.strip_prefix(root) else {
            return;
        };
        let line = b.editor.read(c).cursor_position().line + 1;
        self.run_git(
            vec![
                "blame".into(),
                "-L".into(),
                format!("{line},{line}"),
                "--".into(),
                path.to_string_lossy().replace('\\', "/"),
            ],
            None,
            c,
        )
    }
    fn show_diff(&mut self, path: String, staged: bool, new: bool, c: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.changes.selection += 1;
        let token = (self.project_generation, self.changes.selection);
        c.spawn(async move |view, c| {
            let (path, patch) = smol::unblock(move || {
                let patch = if new {
                    let p = root.join(&path);
                    if fs::symlink_metadata(&p).is_ok_and(|m| m.is_file() && m.len() < 1024 * 1024)
                    {
                        fs::read_to_string(p)
                            .map(|s| diff("", &s))
                            .map_err(|e| e.to_string())
                    } else {
                        Err("Предпросмотр недоступен".into())
                    }
                } else {
                    let mut args = vec![
                        "diff",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--relative",
                        "--no-renames",
                    ];
                    if staged {
                        args.push("--cached")
                    }
                    args.extend(["--", &path]);
                    git(&root, &args, None)
                };
                (path, patch)
            })
            .await;
            let _ = view.update(c, |a, c| {
                if token == (a.project_generation, a.changes.selection) {
                    match patch {
                        Ok(patch) => {
                            a.changes.preview = Some(Preview {
                                title: path,
                                patch,
                                staged: (!new).then_some(staged),
                                proposal: None,
                                ranges: vec![],
                            })
                        }
                        Err(e) => a.status = e,
                    }
                    c.notify()
                }
            });
        })
        .detach()
    }
    pub(super) fn replace_project_text(
        &mut self,
        find: String,
        replace: String,
        c: &mut Context<Self>,
    ) {
        let (Some(root), Some(index)) = (self.root.clone(), self.index.clone()) else {
            self.status = "Дождитесь индексации файлов".into();
            c.notify();
            return;
        };
        let open = self
            .buffers
            .iter()
            .map(|b| (b.path.clone(), b.editor.read(c).text().to_string()))
            .collect();
        self.changes.scan += 1;
        let token = (self.project_generation, self.changes.scan);
        self.status = "Подготовка замен…".into();
        c.notify();
        c.spawn(async move |v, c| {
            let result = smol::unblock(move || scan(&root, &index, open, &find, &replace)).await;
            let _ = v.update(c, |a, c| {
                if token == (a.project_generation, a.changes.scan) {
                    match result {
                        Ok(rows) => {
                            a.status = format!("Замена · файлов: {}", rows.len());
                            a.changes.pending.retain(|p| p.agent);
                            a.changes.pending.extend(rows);
                            a.changes.preview = None;
                            a.show_changes(c)
                        }
                        Err(e) => a.status = e,
                    }
                    c.notify()
                }
            });
        })
        .detach()
    }
    pub(super) fn review_buffers(buffers: &[Buffer]) -> HashMap<PathBuf, String> {
        buffers
            .iter()
            .filter(|b| {
                !b.dirty && !opencode::sensitive(&b.path) && b.saved_text.len() < 1024 * 1024
            })
            .map(|b| (b.path.clone(), b.saved_text.clone()))
            .collect()
    }
    pub(super) fn agent_reviews(&self) -> usize {
        self.changes.pending.iter().filter(|p| p.agent).count()
    }
    pub(super) fn review_agent(&mut self, c: &mut Context<Self>) {
        if let Some(item) = self.changes.pending.iter().find(|p| p.agent).cloned() {
            self.show_changes(c);
            self.review(item, c)
        }
    }
    pub(super) fn finish_review(&mut self, c: &mut Context<Self>) {
        let snapshot = self.changes.snapshot.take();
        let before = std::mem::take(&mut self.changes.before);
        let mut reported = std::mem::take(&mut self.changes.reported);
        let Some(root) = self.root.clone() else {
            return;
        };
        reported
            .retain(|p, _| !self.buffers.iter().any(|b| b.path == *p) && !before.contains_key(p));
        let generation = self.project_generation;
        c.spawn(async move |v, c| {
            let rows = smol::unblock(move || {
                let mut covered = HashSet::new();
                let mut all = vec![];
                if let Some(snapshot) = snapshot {
                    for (path, old, new) in snapshot.finish(&root) {
                        let kind = if old.is_none() {
                            Kind::Created
                        } else if new.is_none() {
                            Kind::Deleted
                        } else {
                            Kind::Edit
                        };
                        covered.insert(path.clone());
                        all.push(Arc::new(Proposal {
                            path,
                            before: old.unwrap_or_default(),
                            after: new.unwrap_or_default(),
                            agent: true,
                            kind,
                        }));
                    }
                }
                let base = root.canonicalize().ok();
                let extra = reported.into_iter().filter_map(|(path, (before, after))| {
                    if !fs::symlink_metadata(&path)
                        .ok()
                        .is_some_and(|m| m.is_file() && m.len() <= 1024 * 1024)
                        || !path.canonicalize().ok()?.starts_with(base.as_ref()?)
                        || fs::read_to_string(&path).ok()? != after
                        || before == after
                    {
                        return None;
                    }
                    Some(Arc::new(Proposal {
                        kind: Kind::Edit,
                        path,
                        before,
                        after,
                        agent: true,
                    }))
                });
                all.extend(
                    before
                        .into_iter()
                        .filter_map(|(path, before)| {
                            if !fs::symlink_metadata(&path)
                                .ok()
                                .is_some_and(|m| m.is_file() && m.len() <= 1024 * 1024)
                            {
                                return None;
                            }
                            let after = fs::read_to_string(&path).ok()?;
                            (after != before).then(|| {
                                Arc::new(Proposal {
                                    kind: Kind::Edit,
                                    before,
                                    after,
                                    path,
                                    agent: true,
                                })
                            })
                        })
                        .chain(extra)
                        .filter(|p| !covered.contains(&p.path)),
                );
                all
            })
            .await;
            let _ =
                v.update(c, |a, c| {
                    if generation == a.project_generation {
                        if !rows.is_empty() {
                            for row in rows {
                                if let Some(prev) = a.changes.pending.iter_mut().find(|p| {
                                    p.agent && p.path == row.path && p.after == row.before
                                }) {
                                    let kind = if row.kind == Kind::Deleted {
                                        Kind::Deleted
                                    } else if prev.kind == Kind::Created {
                                        Kind::Created
                                    } else {
                                        Kind::Edit
                                    };
                                    *prev = Arc::new(Proposal {
                                        path: row.path.clone(),
                                        kind,
                                        before: prev.before.clone(),
                                        after: row.after.clone(),
                                        agent: true,
                                    });
                                } else {
                                    a.changes.pending.push(row)
                                }
                            }
                            a.changes.pending.retain(|p| {
                                !p.agent || p.before != p.after || p.kind != Kind::Edit
                            });
                            a.git_refresh(c)
                        }
                        a.oc_review_done(c);
                        c.notify()
                    }
                });
        })
        .detach()
    }
    pub(super) fn offer(
        &mut self,
        path: PathBuf,
        before: String,
        after: String,
        c: &mut Context<Self>,
    ) {
        let p = Arc::new(Proposal {
            kind: Kind::Edit,
            path,
            before,
            after,
            agent: false,
        });
        self.changes.pending.push(p.clone());
        self.show_changes(c);
        self.review(p, c);
        self.status = "Проверьте предложенные изменения".into()
    }
    fn review(&mut self, p: Arc<Proposal>, c: &mut Context<Self>) {
        self.changes.selection += 1;
        let (patch, ranges) = reviewed_diff(&p.before, &p.after);
        self.changes.preview = Some(Preview {
            title: p
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            patch,
            ranges: if p.kind == Kind::Edit { ranges } else { vec![] },
            staged: None,
            proposal: Some(p),
        });
        c.notify()
    }
    fn decide(
        &mut self,
        p: Arc<Proposal>,
        accept: bool,
        fragment: Option<Fragment>,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        if !self
            .changes
            .pending
            .iter()
            .any(|item| Arc::ptr_eq(&p, item))
        {
            self.changes.preview = None;
            self.status = "Сравнение изменилось. Откройте свежую версию".into();
            c.notify();
            return;
        }
        if p.agent && !accept && p.kind != Kind::Edit {
            if let Some(b) = self.buffers.iter().find(|b| b.path == p.path)
                && b.dirty
            {
                self.status = "Есть несохранённые изменения".into();
                c.notify();
                return;
            }
            if p.kind == Kind::Created {
                if fs::read_to_string(&p.path).as_deref().ok() != Some(&p.after) {
                    self.status = "Файл изменился на диске".into();
                    c.notify();
                    return;
                }
                let Some(parent) = p.path.parent() else {
                    return;
                };
                let backup = parent.join(format!(
                    ".corvus-undo-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos()
                ));
                if let Err(e) = super::files::rename_new(&p.path, &backup) {
                    self.status = e.to_string();
                    c.notify();
                    return;
                }
                if let Some(id) = self.buffers.iter().find(|b| b.path == p.path).map(|b| b.id) {
                    self.remove_buffer(id, w, c)
                }
                self.status = format!("Резервная копия · {}", backup.display());
            } else {
                if !matches!(fs::symlink_metadata(&p.path),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
                {
                    self.status = "Путь уже занят или недоступен".into();
                    c.notify();
                    return;
                }
                if let Some(b) = self.buffers.iter().find(|b| b.path == p.path) {
                    if b.editor.read(c).text() != p.before.as_str() {
                        self.status = "Содержимое вкладки изменилось".into();
                        c.notify();
                        return;
                    }
                }
                if let Err(e) = super::files::restore_new(&p.path, &p.before) {
                    self.status = e.to_string();
                    c.notify();
                    return;
                }
                self.status = "Удалённый файл восстановлен".into()
            }
            self.changes.pending.retain(|item| !Arc::ptr_eq(&p, item));
            self.changes.preview = None;
            self.refresh_files(c);
            self.git_refresh(c);
            return;
        }
        if let Some((before, after)) = fragment {
            let mut item = Proposal {
                kind: p.kind,
                path: p.path.clone(),
                before: p.before.clone(),
                after: p.after.clone(),
                agent: p.agent,
            };
            if accept {
                item.before.replace_range(before, &p.after[after])
            } else {
                item.after.replace_range(after, &p.before[before])
            }
            if p.agent != accept {
                let (old, new) = if p.agent {
                    (&p.after, &item.after)
                } else {
                    (&p.before, &item.before)
                };
                if !self.apply_review(&p.path, old, new, w, c) {
                    return;
                }
            }
            self.changes.pending.retain(|item| !Arc::ptr_eq(&p, item));
            self.changes.preview = None;
            if item.before != item.after {
                let item = Arc::new(item);
                self.changes.pending.push(item.clone());
                self.review(item, c)
            }
            c.notify();
            return;
        }
        if p.agent != accept {
            let (old, new) = if p.agent {
                (&p.after, &p.before)
            } else {
                (&p.before, &p.after)
            };
            if !self.apply_review(&p.path, old, new, w, c) {
                return;
            }
        }
        self.changes.pending.retain(|item| !Arc::ptr_eq(&p, item));
        self.changes.preview = None;
        c.notify()
    }
    fn apply_review(
        &mut self,
        path: &Path,
        old: &str,
        new: &str,
        w: &mut Window,
        c: &mut Context<Self>,
    ) -> bool {
        if let Some(b) = self.buffers.iter().find(|b| b.path == path) {
            if b.editor.read(c).text() != old {
                self.status = "Файл изменился. Правка не применена".into();
                c.notify();
                return false;
            }
        } else if fs::read_to_string(path).as_deref().ok() != Some(old) {
            self.status = "Файл изменился на диске".into();
            c.notify();
            return false;
        }
        self.apply_changes(
            vec![edits::Change {
                path: path.to_path_buf(),
                before: old.to_owned(),
                after: new.to_owned(),
            }],
            w,
            c,
        );
        true
    }
    pub(super) fn changes_panel(&self, c: &mut Context<Self>) -> AnyElement {
        let mut list = v_flex()
            .id("changes")
            .size_full()
            .overflow_y_scroll()
            .text_sm()
            .px_2()
            .gap_1()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("branch")
                            .small()
                            .ghost()
                            .label(format!("⑂  {}", self.changes.branch))
                            .on_click(c.listener(|a, _, w, c| a.branches(w, c))),
                    )
                    .child(
                        Button::new("git-refresh")
                            .small()
                            .ghost()
                            .label("↻")
                            .on_click(c.listener(|a, _, _, c| a.git_refresh(c))),
                    )
                    .child(
                        Button::new("commit")
                            .small()
                            .label("Коммит")
                            .on_click(c.listener(|a, _, w, c| a.ask_text(Prompt::Commit, w, c))),
                    ),
            );
        if !self.changes.pending.is_empty() {
            list = list.child(
                div()
                    .py_2()
                    .text_xs()
                    .text_color(c.theme().muted_foreground)
                    .child(format!("ПРОВЕРКА ПРАВОК    {}", self.changes.pending.len())),
            );
        }
        for (i, p) in self.changes.pending.iter().enumerate() {
            let p = p.clone();
            let name = p
                .path
                .strip_prefix(self.root.as_ref().unwrap())
                .unwrap_or(&p.path);
            list = list.child(
                div()
                    .id(("review", i))
                    .cursor_pointer()
                    .py_1()
                    .text_color(c.theme().cyan)
                    .truncate()
                    .child(format!(
                        "{}  ·  {}",
                        if p.agent {
                            match p.kind {
                                Kind::Created => "OpenCode +",
                                Kind::Deleted => "OpenCode −",
                                Kind::Edit => "OpenCode",
                            }
                        } else {
                            "Правка"
                        },
                        name.display()
                    ))
                    .on_click(c.listener(move |a, _, _, c| a.review(p.clone(), c))),
            );
        }
        for staged in [true, false] {
            let rows = self
                .changes
                .files
                .iter()
                .filter(|(s, _)| {
                    if staged {
                        !matches!(s.as_bytes()[0], b' ' | b'?')
                    } else {
                        s.as_bytes()[1] != b' '
                    }
                })
                .collect::<Vec<_>>();
            list = list.child(
                div()
                    .mt_2()
                    .text_xs()
                    .text_color(c.theme().muted_foreground)
                    .child(format!(
                        "{}   {}",
                        if staged {
                            "ПОДГОТОВЛЕНО"
                        } else {
                            "ИЗМЕНЕНИЯ"
                        },
                        rows.len()
                    )),
            );
            for (i, (s, path)) in rows.into_iter().take(500).enumerate() {
                let id = i + if staged { 500 } else { 0 };
                let new = s == "??";
                let path = path.clone();
                let file = path.clone();
                list = list.child(
                    h_flex()
                        .gap_1()
                        .flex_shrink_0()
                        .child(
                            div()
                                .text_color(if new {
                                    c.theme().green
                                } else {
                                    c.theme().yellow
                                })
                                .child(s.trim().to_owned()),
                        )
                        .child(
                            div()
                                .id(("diff", id))
                                .flex_1()
                                .truncate()
                                .cursor_pointer()
                                .child(path.clone())
                                .on_click(c.listener(move |a, _, _, c| {
                                    a.show_diff(path.clone(), staged, new, c)
                                })),
                        )
                        .child(
                            Button::new(("stage", id))
                                .small()
                                .ghost()
                                .label(if staged { "−" } else { "+" })
                                .on_click(c.listener(move |a, _, _, c| {
                                    a.git_mutate(
                                        vec![
                                            if staged { "reset" } else { "add" }.into(),
                                            "--".into(),
                                            file.clone(),
                                        ],
                                        c,
                                    )
                                })),
                        ),
                );
            }
        }
        list.into_any_element()
    }
    pub(super) fn preview_panel(&self, c: &mut Context<Self>) -> Option<AnyElement> {
        let p = self.changes.preview.as_ref()?;
        let mut header = h_flex()
            .px_2()
            .gap_2()
            .child(div().flex_1().truncate().child(p.title.clone()));
        if let Some(item) = &p.proposal {
            for accept in [true, false] {
                let item = item.clone();
                header = header.child(
                    Button::new(if accept { "accept" } else { "reject" })
                        .small()
                        .label(match (item.agent, accept) {
                            (true, true) => "Оставить",
                            (true, false) => match item.kind {
                                Kind::Created => "Спрятать в резервную копию",
                                Kind::Deleted => "Восстановить файл",
                                Kind::Edit => "Вернуть в редакторе",
                            },
                            (false, true) => "Применить",
                            (false, false) => "Пропустить",
                        })
                        .on_click(c.listener(move |a, _, w, c| {
                            a.decide(item.clone(), accept, None, w, c)
                        })),
                )
            }
        }
        header = header.child(
            Button::new("dismiss-preview")
                .small()
                .ghost()
                .label("×")
                .on_click(c.listener(|a, _, w, c| {
                    a.changes.preview = None;
                    if let Some(e) = a.active_editor() {
                        focus_editor(&e, w, c)
                    }
                    c.notify()
                })),
        );
        let mut body = v_flex()
            .id("diff-lines")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .text_sm()
            .font_family(c.theme().mono_font_family.clone());
        if p.patch.is_empty() {
            body = body.child("Нет текстовых изменений")
        }
        let mut n = 0;
        for (i, line) in p.patch.lines().take(1501).enumerate() {
            if i == 1500 {
                body = body.child("… показаны первые 1500 строк");
                break;
            }
            if line.starts_with("@@ ") {
                let index = n;
                n += 1;
                let mut row = h_flex()
                    .bg(c.theme().accent)
                    .child(div().flex_1().child(line.to_string()));
                if let (Some(item), Some(ranges)) = (&p.proposal, p.ranges.get(index)) {
                    for accept in [true, false] {
                        let item = item.clone();
                        let ranges = ranges.clone();
                        row = row.child(
                            Button::new((
                                if accept {
                                    "accept-fragment"
                                } else {
                                    "discard-fragment"
                                },
                                index,
                            ))
                            .small()
                            .label(if accept {
                                "Принять"
                            } else {
                                "Отклонить"
                            })
                            .on_click(c.listener(
                                move |a, _, w, c| {
                                    a.decide(item.clone(), accept, Some(ranges.clone()), w, c)
                                },
                            )),
                        )
                    }
                }
                if let Some(staged) = p.staged
                    && !p.patch.contains("new file mode ")
                    && !p.patch.contains("deleted file mode ")
                {
                    row = row.child(
                        Button::new(("hunk", index))
                            .small()
                            .label(if staged {
                                "Убрать фрагмент"
                            } else {
                                "Подготовить фрагмент"
                            })
                            .on_click(c.listener(move |a, _, _, c| {
                                if let Some(patch) = a
                                    .changes
                                    .preview
                                    .as_ref()
                                    .and_then(|p| hunk(&p.patch, index))
                                {
                                    let mut args = vec!["apply".into(), "--cached".into()];
                                    if staged {
                                        args.push("--reverse".into())
                                    }
                                    a.run_git(args, Some(patch), c)
                                }
                            })),
                    )
                }
                body = body.child(row);
                continue;
            }
            if n == 0 {
                body = body.child(
                    div()
                        .text_color(c.theme().muted_foreground)
                        .child(line.to_string()),
                );
                continue;
            }
            let mut row = h_flex().items_stretch().flex_shrink_0();
            for (hide, mark, color) in [('+', '-', c.theme().red), ('-', '+', c.theme().green)] {
                let mut cell = div()
                    .flex_1()
                    .min_w(px(0.))
                    .px_2()
                    .border_r_1()
                    .border_color(c.theme().border);
                if line.starts_with(mark) {
                    cell = cell.bg(color.opacity(0.13)).text_color(color)
                }
                row = row.child(cell.child(if line.starts_with(hide) {
                    String::new()
                } else {
                    line.chars()
                        .take(500)
                        .collect::<String>()
                        .replace('\t', "    ")
                }));
            }
            body = body.child(row)
        }
        Some(
            v_flex()
                .flex_1()
                .min_h(px(0.))
                .child(header)
                .child(body)
                .into_any_element(),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn fragments() {
        let (a, b) = (
            "а\nb\nc\nd\ne\nf\ng\nh\ni\nj",
            "A\nb\nc\nd\ne\nf\ng\nh\ni\nJ\n",
        );
        let (_, ranges) = reviewed_diff(a, b);
        assert_eq!(ranges.len(), 2);
        let mut s = a.to_string();
        for (old, new) in ranges.into_iter().rev() {
            s.replace_range(old, &b[new])
        }
        assert_eq!(s, b);
        assert_eq!(reviewed_diff("", "x").1[0], (0..0, 0..1));
        assert_eq!(reviewed_diff("x", "").1[0], (0..1, 0..0));
    }
    #[::core::prelude::v1::test]
    fn status() {
        assert_eq!(
            files(" M a b\0?? ю\0 D ../x\0"),
            vec![(" M".into(), "a b".into()), ("??".into(), "ю".into())]
        )
    }
    #[::core::prelude::v1::test]
    fn stage_fragment() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        let p = r.join("a b");
        git(r, &["init"], None).unwrap();
        fs::write(&p, "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n").unwrap();
        git(r, &["add", "--", "a b"], None).unwrap();
        fs::write(&p, "A\nb\nc\nd\ne\nf\ng\nh\ni\nJ\n").unwrap();
        let patch = git(r, &["diff"], None).unwrap();
        let selected = hunk(&patch, 1).unwrap();
        git(r, &["apply", "--cached"], Some(&selected)).unwrap();
        assert_eq!(
            git(r, &["show", ":a b"], None).unwrap(),
            "a\nb\nc\nd\ne\nf\ng\nh\ni\nJ\n"
        );
        git(r, &["apply", "--cached", "--reverse"], Some(&selected)).unwrap();
        assert_eq!(git(r, &["diff"], None).unwrap(), patch)
    }
    #[::core::prelude::v1::test]
    fn replace_uses_unsaved() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        let p = r.join("a");
        fs::write(&p, "disk").unwrap();
        let rows = scan(
            r,
            &["a".into()],
            HashMap::from([(p.clone(), "hé".into())]),
            "é",
            "i",
        )
        .unwrap();
        assert_eq!(rows[0].after, "hi");
        assert_eq!(fs::read_to_string(p).unwrap(), "disk")
    }
}
