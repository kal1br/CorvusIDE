//! Project roots: local folders, WSL distributions and the lazily built file
//! tree shown in the sidebar.
//!
//! The tree is built one level at a time. Children of a collapsed directory are
//! not read; a single placeholder child is used only so the row still renders as
//! a folder. Expanding a directory emits [`gpui_kit::component::tree::TreeEvent`]
//! and the view rebuilds the visible part of the tree.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use corvus_core::project::{Language, is_dotenv_name};
use gpui_kit::component::tree::TreeItem;

/// Upper bound for one rebuild. Protects the UI from pathological directories.
const MAX_ENTRIES: usize = 5_000;

/// Directories that are never useful in the sidebar.
const IGNORED_DIRS: &[&str] = &["target", "node_modules", "vendor", "dist", "__pycache__"];

/// A WSL distribution discovered through `wsl.exe`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WslDistro {
    pub name: String,
    /// `\\wsl.localhost\<distro>\home\<user>` when it can be resolved.
    pub home: Option<PathBuf>,
}

/// `true` for paths that live inside a WSL distribution.
///
/// On Windows these arrive either from the `\\wsl.localhost\<distro>\...` UNC
/// prefix (Windows 10 1903+) or the legacy `\\wsl$\<distro>\...` one.
pub fn is_wsl_unc(path: &Path) -> bool {
    let value = path.to_string_lossy().to_ascii_lowercase();
    value.starts_with(r"\\wsl.localhost\")
        || value.starts_with(r"\\wsl$\")
        || value.starts_with("//wsl.localhost/")
        || value.starts_with("//wsl$/")
}

// GPUI tree items contain Rc state. Construct them on the UI thread.
pub struct Entry {
    id: String,
    label: String,
    expanded: bool,
    children: Vec<Entry>,
}

impl Entry {
    fn new(id: String, label: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            expanded: false,
            children: Vec::new(),
        }
    }

    pub fn into_item(self) -> TreeItem {
        self.children.into_iter().fold(
            TreeItem::new(self.id, self.label).expanded(self.expanded),
            |item, child| item.child(child.into_item()),
        )
    }
}

/// Build the visible portion of the file tree for `root`.
///
/// Only expanded directories (`expanded`, plus the root) are read recursively.
pub fn visible_items(root: &Path, expanded: &HashSet<PathBuf>) -> Vec<Entry> {
    let mut budget = MAX_ENTRIES;
    vec![item_for(root, root_label(root), 0, expanded, &mut budget)]
}

pub fn remote_items(
    root: &Path,
    expanded: &HashSet<PathBuf>,
    rows: &serde_json::Value,
) -> Option<Vec<Entry>> {
    fn branch(
        path: &Path,
        label: String,
        expanded: &HashSet<PathBuf>,
        rows: &serde_json::Value,
    ) -> Option<Entry> {
        let mut item = Entry::new(dir_id(path), label);
        item.expanded = true;
        for row in rows.as_array()? {
            let name = row[0].as_str()?;
            if !matches!(
                Path::new(name).components().next(),
                Some(std::path::Component::Normal(_))
            ) || name.contains(['/', '\\'])
            {
                return None;
            }
            let child = path.join(name);
            item.children.push(if !row[1].as_bool()? {
                Entry::new(file_id(&child), name)
            } else if expanded.contains(&child) {
                branch(&child, name.to_owned(), expanded, &row[2])?
            } else {
                let mut b = Entry::new(dir_id(&child), name);
                b.children
                    .push(Entry::new(format!("\0placeholder:{}", child.display()), ""));
                b
            });
        }
        Some(item)
    }
    Some(vec![branch(root, root_label(root), expanded, rows)?])
}

/// Stable tree id for a directory: `d<TAB><path>`.
pub fn dir_id(path: &Path) -> String {
    format!("d\t{}", path.display())
}

/// Stable tree id for a file: `f<TAB><path>`.
pub fn file_id(path: &Path) -> String {
    format!("f\t{}", path.display())
}

/// Split a tree id back into `(is_dir, path)`.
pub fn parse_entry_id(id: &str) -> Option<(bool, PathBuf)> {
    if let Some(path) = id.strip_prefix("d\t") {
        Some((true, PathBuf::from(path)))
    } else {
        id.strip_prefix("f\t")
            .map(|path| (false, PathBuf::from(path)))
    }
}

fn item_for(
    path: &Path,
    label: String,
    depth: usize,
    expanded: &HashSet<PathBuf>,
    budget: &mut usize,
) -> Entry {
    let is_root = depth == 0;
    let is_expanded = is_root || expanded.contains(path);

    let Ok(metadata) = std::fs::metadata(path) else {
        return Entry::new(file_id(path), label);
    };
    let is_dir = metadata.is_dir();
    let mut item = Entry::new(if is_dir { dir_id(path) } else { file_id(path) }, label);
    item.expanded = is_expanded;
    if !is_dir {
        return item;
    }

    if is_expanded {
        for entry in read_sorted(path) {
            if *budget == 0 {
                break;
            }
            let child_path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            // Follow symlinks to files, but never descend into symlinked
            // directories: they can form cycles.
            if file_type.is_symlink() && !child_path.is_file() {
                continue;
            }

            let name = entry.file_name().to_string_lossy().into_owned();
            *budget = budget.saturating_sub(1);
            if file_type.is_dir() {
                item.children
                    .push(item_for(&child_path, name, depth + 1, expanded, budget));
            } else {
                item.children.push(Entry::new(file_id(&child_path), name));
            }
        }
    } else if *budget > 0 && has_visible_children(path) {
        // `Entry` decides whether a row is a folder by looking at its
        // children. A placeholder keeps the arrow for a collapsed directory;
        // it is replaced the moment the directory is expanded.
        item.children.push(Entry::new(
            format!("\u{0}placeholder:{}", path.display()),
            "",
        ));
        *budget = budget.saturating_sub(1);
    }

    item
}

fn read_sorted(path: &Path) -> Vec<std::fs::DirEntry> {
    let Ok(read_dir) = std::fs::read_dir(path) else {
        return Vec::new();
    };

    let mut entries: Vec<_> = read_dir
        .flatten()
        .filter(|entry| !is_ignored(&entry.file_name().to_string_lossy()))
        .collect();

    entries.sort_by(|a, b| {
        let a_is_dir = a.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        let b_is_dir = b.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        // Folders first, then case-insensitive by name.
        b_is_dir.cmp(&a_is_dir).then_with(|| {
            a.file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .cmp(&b.file_name().to_string_lossy().to_ascii_lowercase())
        })
    });

    entries
}

fn has_visible_children(path: &Path) -> bool {
    let Ok(read_dir) = std::fs::read_dir(path) else {
        return false;
    };

    read_dir.flatten().any(|entry| {
        if is_ignored(&entry.file_name().to_string_lossy()) {
            return false;
        }
        match entry.file_type() {
            Ok(file_type) => !file_type.is_symlink() || entry.path().is_file(),
            Err(_) => false,
        }
    })
}

fn is_ignored(name: &str) -> bool {
    // `.env` files configure the project and are worth showing even though
    // they are dotfiles.
    (name.starts_with('.') && !is_dotenv_name(name)) || IGNORED_DIRS.contains(&name)
}

fn root_label(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| root.display().to_string())
}

/// Discover installed WSL distributions.
///
/// Returns an empty list on non-Windows hosts.
pub fn discover_wsl() -> Vec<WslDistro> {
    #[cfg(windows)]
    {
        windows::discover()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Convert a Linux path inside a distribution to its Windows UNC path.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn unc_path(distro: &str, unix_path: &str) -> PathBuf {
    unc_path_with_host("wsl.localhost", distro, unix_path)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn unc_path_with_host(host: &str, distro: &str, unix_path: &str) -> PathBuf {
    let trimmed = unix_path.trim().trim_end_matches('/');
    let suffix = trimmed.replace('/', r"\");
    PathBuf::from(format!(r"\\{host}\{distro}{suffix}"))
}

/// Make a project root absolute and canonical when possible.
///
/// WSL UNC paths are kept verbatim (canonicalizing may fail or add a `\\?\UNC`
/// prefix), and the Windows `\\?\` verbatim prefix is removed because
/// `Url::from_file_path` and language servers do not accept it.
pub fn normalize_root(root: PathBuf) -> PathBuf {
    if is_wsl_unc(&root) {
        return root;
    }

    let absolute = if root.is_absolute() {
        root
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&root))
            .unwrap_or(root)
    };

    match std::fs::canonicalize(&absolute) {
        Ok(path) => strip_verbatim_prefix(path),
        Err(_) => absolute,
    }
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let value = path.to_string_lossy();
    if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = value.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

/// `wsl.exe -l -q` writes UTF-16LE, while commands run inside the distribution
/// write UTF-8. Detect UTF-16 by its NUL bytes.
#[cfg_attr(not(windows), allow(dead_code))]
fn decode_wsl_output(bytes: &[u8]) -> String {
    if bytes.contains(&0) {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// Mapping between a Windows UNC project path and the Linux path seen by a
/// language server running inside WSL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WslPathMap {
    pub distro: String,
    /// `wsl.localhost` (modern) or `wsl$` (legacy).
    pub share: String,
}

impl WslPathMap {
    pub fn from_unc(path: &Path) -> Option<Self> {
        let value = path.to_string_lossy().replace('/', "\\");
        let value = value.strip_prefix(r"\\?\UNC\").unwrap_or(&value);
        let value = value.strip_prefix(r"\\").unwrap_or(value);
        let (share, rest) = strip_prefix_ci(value, "wsl.localhost\\")
            .map(|rest| ("wsl.localhost", rest))
            .or_else(|| strip_prefix_ci(value, "wsl$\\").map(|rest| ("wsl$", rest)))?;
        let distro = rest.split('\\').next().filter(|name| !name.is_empty())?;
        Some(Self {
            distro: distro.to_string(),
            share: share.to_string(),
        })
    }

    /// `\\wsl.localhost\Ubuntu\home\vova\main.go` → `/home/vova/main.go`.
    pub fn unix_path(&self, path: &Path) -> Option<String> {
        let value = path.to_string_lossy().replace('/', "\\");
        let value = value.strip_prefix(r"\\?\UNC\").unwrap_or(&value);
        let value = value.strip_prefix(r"\\").unwrap_or(value);
        let base = format!("{}\\{}", self.share, self.distro);
        let rest = if let Some(rest) = strip_prefix_ci(value, &format!("{base}\\")) {
            rest
        } else if value.eq_ignore_ascii_case(&base) {
            ""
        } else {
            return None;
        };
        Some(format!(
            "/{}",
            rest.trim_start_matches('\\').replace('\\', "/")
        ))
    }

    /// `/home/vova/main.go` → `\\wsl.localhost\Ubuntu\home\vova\main.go`.
    pub fn windows_path(&self, unix_path: &str) -> PathBuf {
        let trimmed = unix_path.trim_end_matches('/');
        PathBuf::from(format!(
            r"\\{}\{}{}",
            self.share,
            self.distro,
            trimmed.replace('/', r"\")
        ))
    }

    /// The URI the language server sees for a Linux path.
    pub fn unix_uri(&self, unix_path: &str) -> String {
        let mut url = url::Url::parse("file:///").expect("static file URL");
        url.set_path(unix_path);
        url.to_string()
    }

    /// Translate a Linux `file://` URI returned by the server into a Windows
    /// UNC URI that the UI and `Url::to_file_path` understand.
    pub fn windows_uri(&self, unix_uri: &str) -> Option<String> {
        let parsed = url::Url::parse(unix_uri).ok()?;
        if parsed.scheme() != "file" {
            return None;
        }
        let path = percent_encoding::percent_decode_str(parsed.path())
            .decode_utf8_lossy()
            .into_owned();
        let mut url = url::Url::parse("file:///").ok()?;
        url.set_host(Some(&self.share)).ok()?;
        url.set_path(&format!("/{}{}", self.distro, path));
        Some(url.to_string())
    }

    /// Inverse of [`Self::windows_uri`]: UNC URI → Windows path.
    pub fn path_from_uri(&self, uri: &str) -> Option<PathBuf> {
        let parsed = url::Url::parse(uri).ok()?;
        if parsed.scheme() != "file" {
            return None;
        }
        if !parsed.host_str()?.eq_ignore_ascii_case(&self.share) {
            return None;
        }
        let path = percent_encoding::percent_decode_str(parsed.path())
            .decode_utf8_lossy()
            .into_owned();
        let prefix = format!("/{}", self.distro);
        let unix = path.strip_prefix(&prefix)?;
        Some(self.windows_path(unix))
    }
}

/// A language server launched inside WSL.
pub struct WslServer {
    pub command: std::process::Command,
    pub label: String,
}

/// Human-readable name of the server used for a language.
pub fn server_name(language: Language) -> &'static str {
    match language {
        Language::Go => "gopls",
        Language::Php => "phpactor",
        _ => "language server",
    }
}

/// Find a language server inside `distro` and prepare a `wsl.exe` command that
/// starts it in `unix_root`.
///
/// Candidate binaries are checked through the UNC share instead of running a
/// shell inside the distribution: `wsl.exe` splits shell scripts on spaces.
pub fn wsl_server(map: &WslPathMap, unix_root: &str, language: Language) -> Option<WslServer> {
    if !cfg!(windows) {
        return None;
    }

    let (name, args): (&str, &[&str]) = match language {
        Language::Go => ("gopls", &[]),
        Language::Php => ("phpactor", &["language-server"]),
        _ => return None,
    };

    if crate::portable::dir(name).is_some() {
        let mut command = wsl_command(map, unix_root, name);
        command.args(args);
        return Some(WslServer {
            command,
            label: format!("{name} (WSL)"),
        });
    }
    let home = unix_home(unix_root);
    let server = candidate_paths(language, home.as_deref())
        .into_iter()
        .find(|candidate| map.windows_path(candidate).is_file())?;

    let mut command = wsl_command(map, unix_root, &server);
    command.args(args);
    Some(WslServer {
        command,
        label: format!("{name} (WSL)"),
    })
}

pub fn wsl_command(map: &WslPathMap, unix_root: &str, server: &str) -> std::process::Command {
    let path = wsl_path(unix_root);
    let mut command = std::process::Command::new("wsl.exe");
    command
        .args([
            "-d",
            &map.distro,
            "--cd",
            unix_root,
            "--exec",
            "/usr/bin/env",
            &format!("PATH={path}"),
        ])
        .args(crate::portable::wsl_args())
        .arg(server);
    command.current_dir("C:\\");
    command
}

pub fn wsl_path(unix_root: &str) -> String {
    let home = unix_home(unix_root);
    let mut path_parts: Vec<String> = Vec::new();
    if let Some(home) = &home {
        path_parts.push(format!("{home}/.config/herd-lite/bin"));
        path_parts.push(format!("{home}/go/bin"));
        path_parts.push(format!("{home}/.local/go/bin"));
        path_parts.push(format!("{home}/.local/bin"));
        path_parts.push(format!("{home}/.config/composer/vendor/bin"));
        path_parts.push(format!("{home}/.composer/vendor/bin"));
    }
    path_parts.extend(
        [
            "/usr/local/go/bin",
            "/usr/local/sbin",
            "/usr/local/bin",
            "/usr/sbin",
            "/usr/bin",
            "/sbin",
            "/bin",
        ]
        .map(str::to_string),
    );
    path_parts.join(":")
}
fn unix_home(unix_path: &str) -> Option<String> {
    let mut parts = unix_path.trim_start_matches('/').split('/');
    match (parts.next(), parts.next()) {
        (Some("home"), Some(user)) if !user.is_empty() => Some(format!("/home/{user}")),
        (Some("root"), _) => Some("/root".to_string()),
        _ => None,
    }
}

fn candidate_paths(language: Language, home: Option<&str>) -> Vec<String> {
    let mut paths = Vec::new();
    if let Some(home) = home {
        match language {
            Language::Go => {
                paths.push(format!("{home}/go/bin/gopls"));
                paths.push(format!("{home}/.local/bin/gopls"));
            }
            Language::Php => {
                paths.push(format!("{home}/.config/composer/vendor/bin/phpactor"));
                paths.push(format!("{home}/.composer/vendor/bin/phpactor"));
                paths.push(format!("{home}/.local/bin/phpactor"));
            }
            _ => {}
        }
    }

    match language {
        Language::Go => paths.extend(
            [
                "/usr/local/go/bin/gopls",
                "/usr/local/bin/gopls",
                "/usr/bin/gopls",
            ]
            .map(str::to_string),
        ),
        Language::Php => {
            paths.extend(["/usr/local/bin/phpactor", "/usr/bin/phpactor"].map(str::to_string))
        }
        _ => {}
    }

    paths
}

fn strip_prefix_ci<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    (value.len() >= prefix.len() && value[..prefix.len()].eq_ignore_ascii_case(prefix))
        .then(|| &value[prefix.len()..])
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::process::Command;

    pub fn discover() -> Vec<WslDistro> {
        let Some(stdout) = run(&["-l", "-q"]) else {
            return Vec::new();
        };

        decode_wsl_output(&stdout)
            .lines()
            .map(|line| {
                line.trim_matches(|ch: char| ch == '\0' || ch == '\u{feff}' || ch.is_whitespace())
            })
            .filter(|name| !name.is_empty() && !name.starts_with("docker-desktop"))
            .map(|name| WslDistro {
                name: name.to_string(),
                home: resolve_home(name),
            })
            .collect()
    }

    fn resolve_home(distro: &str) -> Option<PathBuf> {
        let stdout = run(&["-d", distro, "--", "sh", "-c", r#"printf %s "$HOME""#])?;
        let home = String::from_utf8_lossy(&stdout).trim().to_string();
        if home.is_empty() {
            return None;
        }

        // `wsl.localhost` exists on current Windows; `wsl$` is the fallback for
        // older builds. Prefer the one that actually resolves, but still return
        // the modern path if neither check succeeds: the share may simply not
        // be mounted yet, and the tree will report the error on open.
        let current = unc_path(distro, &home);
        if current.is_dir() {
            return Some(current);
        }
        let legacy = unc_path_with_host("wsl$", distro, &home);
        if legacy.is_dir() {
            return Some(legacy);
        }
        Some(current)
    }

    fn run(args: &[&str]) -> Option<Vec<u8>> {
        let mut command = Command::new("wsl.exe");
        command.args(args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let output = command.output().ok()?;
        output.status.success().then_some(output.stdout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_wsl_paths() {
        assert!(is_wsl_unc(Path::new(r"\\wsl.localhost\Ubuntu\home\vova")));
        assert!(is_wsl_unc(Path::new(r"\\wsl$\Ubuntu\home\vova")));
        assert!(!is_wsl_unc(Path::new(r"C:\Users\vova\project")));
    }

    #[test]
    fn converts_linux_paths_to_unc() {
        assert_eq!(
            unc_path("Ubuntu", "/home/vova/projects"),
            PathBuf::from(r"\\wsl.localhost\Ubuntu\home\vova\projects")
        );
        assert_eq!(
            unc_path("Ubuntu", "/"),
            PathBuf::from(r"\\wsl.localhost\Ubuntu")
        );
    }

    #[test]
    fn maps_wsl_paths_and_uris() {
        let root = Path::new(r"\\wsl.localhost\Ubuntu\home\vova\project");
        let map = WslPathMap::from_unc(root).expect("WSL root");
        assert_eq!(map.distro, "Ubuntu");
        assert_eq!(map.unix_path(root).as_deref(), Some("/home/vova/project"));
        assert_eq!(
            map.unix_path(Path::new(r"\\wsl.localhost\Ubuntu"))
                .as_deref(),
            Some("/")
        );
        assert_eq!(
            map.unix_uri("/home/vova/My Project/main.go"),
            "file:///home/vova/My%20Project/main.go"
        );
        assert_eq!(
            map.windows_uri("file:///home/vova/My%20Project/main.go")
                .as_deref(),
            Some("file://wsl.localhost/Ubuntu/home/vova/My%20Project/main.go")
        );
        assert_eq!(
            map.windows_path("/home/vova/main.go"),
            PathBuf::from(r"\\wsl.localhost\Ubuntu\home\vova\main.go")
        );
        assert_eq!(
            map.path_from_uri("file://wsl.localhost/Ubuntu/home/vova/My%20Project/main.go"),
            Some(PathBuf::from(
                r"\\wsl.localhost\Ubuntu\home\vova\My Project\main.go"
            ))
        );
    }

    #[test]
    fn derives_home_and_server_candidates() {
        assert_eq!(
            unix_home("/home/vova/projects/ide").as_deref(),
            Some("/home/vova")
        );
        assert_eq!(unix_home("/root/ide").as_deref(), Some("/root"));
        assert_eq!(unix_home("/usr/local/ide"), None);

        let go = candidate_paths(Language::Go, Some("/home/vova"));
        assert!(go.contains(&"/home/vova/go/bin/gopls".to_string()));
        assert!(go.contains(&"/usr/local/go/bin/gopls".to_string()));

        let php = candidate_paths(Language::Php, Some("/home/vova"));
        assert!(php.contains(&"/home/vova/.config/composer/vendor/bin/phpactor".to_string()));
    }

    #[test]
    fn parses_legacy_wsl_share() {
        let map = WslPathMap::from_unc(Path::new(r"\\wsl$\Debian\home\vova")).expect("WSL root");
        assert_eq!(map.share, "wsl$");
        assert_eq!(map.distro, "Debian");
        assert_eq!(
            map.unix_path(Path::new(r"\\wsl$\Debian\home\vova"))
                .as_deref(),
            Some("/home/vova")
        );
        assert_eq!(
            map.windows_uri("file:///home/vova/main.go").as_deref(),
            Some("file://wsl$/Debian/home/vova/main.go")
        );
        assert_eq!(
            map.path_from_uri("file://wsl$/Debian/home/vova/main.go"),
            Some(PathBuf::from(r"\\wsl$\Debian\home\vova\main.go"))
        );
    }

    #[test]
    fn strips_windows_verbatim_prefix() {
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"\\?\C:\src\ide")),
            PathBuf::from(r"C:\src\ide")
        );
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"\\?\UNC\wsl.localhost\Ubuntu\home")),
            PathBuf::from(r"\\wsl.localhost\Ubuntu\home")
        );
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from("/home/vova/projects")),
            PathBuf::from("/home/vova/projects")
        );
    }

    #[test]
    fn ignores_hidden_and_generated_directories() {
        assert!(is_ignored(".git"));
        assert!(is_ignored(".gitignore"));
        assert!(is_ignored("node_modules"));
        assert!(!is_ignored("crates"));
        assert!(!is_ignored(".env"));
        assert!(!is_ignored(".env.local"));
    }

    #[test]
    fn decodes_utf16_wsl_output() {
        let utf16: Vec<u8> = "Ubuntu\nDebian\n"
            .encode_utf16()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        assert_eq!(decode_wsl_output(&utf16), "Ubuntu\nDebian\n");
    }

    #[test]
    fn decodes_utf8_command_output() {
        assert_eq!(decode_wsl_output(b"/home/vova\n"), "/home/vova\n");
    }

    #[test]
    fn tree_ids_round_trip() {
        let file = Path::new("/home/vova/main.go");
        assert_eq!(
            parse_entry_id(&file_id(file)),
            Some((false, file.to_path_buf()))
        );
        let dir = Path::new("/home/vova/src");
        assert_eq!(
            parse_entry_id(&dir_id(dir)),
            Some((true, dir.to_path_buf()))
        );
        assert_eq!(parse_entry_id("\u{0}placeholder:/tmp"), None);
    }

    #[test]
    fn collapsed_directories_stay_folders() {
        let root = std::env::temp_dir().join(format!(
            "ide-workspace-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("nested")).unwrap();
        std::fs::write(root.join("nested").join("main.go"), "package main").unwrap();
        std::fs::write(root.join("top.txt"), "hello").unwrap();

        let expanded = HashSet::from([root.clone()]);
        let items = visible_items(&root, &expanded);

        assert_eq!(items.len(), 1);
        let children = &items[0].children;
        let nested = children
            .iter()
            .find(|item| item.label == "nested")
            .expect("nested directory must be listed");
        assert!(
            !nested.children.is_empty(),
            "collapsed folders need a placeholder child so they render as folders"
        );

        std::fs::remove_dir_all(root).ok();
    }
}
