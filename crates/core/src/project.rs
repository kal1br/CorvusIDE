//! Language detection and language-server discovery.

use std::{
    env,
    path::{Path, PathBuf},
};

/// Languages the spike targets. Adding one means: a tree-sitter grammar in the
/// UI crate, a [`ServerSpec`] here, and a `languageId` mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Go,
    Php,
    Other,
}

impl Language {
    pub fn from_extension(ext: &str) -> Self {
        match ext.to_ascii_lowercase().as_str() {
            "go" => Self::Go,
            "php" | "phtml" | "php3" | "php4" | "php5" => Self::Php,
            _ => Self::Other,
        }
    }

    pub fn from_path(path: &Path) -> Self {
        path.extension()
            .and_then(|ext| ext.to_str())
            .map(Self::from_extension)
            .unwrap_or(Self::Other)
    }

    /// LSP `languageId`.
    pub fn language_id(self) -> &'static str {
        match self {
            Self::Go => "go",
            Self::Php => "php",
            Self::Other => "plaintext",
        }
    }

    /// tree-sitter / editor highlighter name.
    pub fn highlighter_name(self) -> &'static str {
        match self {
            Self::Go => "go",
            Self::Php => "php",
            Self::Other => "text",
        }
    }
}

/// How to launch a language server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSpec {
    pub command: String,
    pub args: Vec<String>,
    pub language_id: String,
}

impl ServerSpec {
    fn new(command: impl Into<String>, args: &[&str], language_id: &str) -> Self {
        Self {
            command: command.into(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            language_id: language_id.to_string(),
        }
    }
}

/// Locate an executable on `PATH` (or accept an absolute/relative path).
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.components().count() > 1 {
        return is_executable(candidate).then(|| candidate.to_path_buf());
    }

    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

/// Locate a developer tool (language server, formatter) even when its install
/// directory is not on `PATH`. Covers the common user-level locations used by
/// `go install`, Composer and `cargo install`.
pub fn find_tool(name: &str) -> Option<PathBuf> {
    if let Some(found) = find_in_path(name) {
        return Some(found);
    }

    let home = PathBuf::from(env::var_os("HOME")?);
    let candidates = [
        home.join(".config/composer/vendor/bin").join(name),
        home.join(".composer/vendor/bin").join(name),
        home.join("go/bin").join(name),
        home.join(".local/bin").join(name),
        home.join(".cargo/bin").join(name),
    ];

    candidates
        .into_iter()
        .find(|candidate| is_executable(candidate))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Pick a language server for `language`, if one is installed.
///
/// * Go  → `gopls`
/// * PHP → `phpactor` (MIT) with `intelephense` as a fallback
pub fn server_for(language: Language) -> Option<ServerSpec> {
    let path_of = |path: PathBuf| path.to_string_lossy().to_string();

    match language {
        Language::Go => find_tool("gopls").map(|path| ServerSpec::new(path_of(path), &[], "go")),
        Language::Php => {
            if let Some(path) = find_tool("phpactor") {
                Some(ServerSpec::new(path_of(path), &["language-server"], "php"))
            } else if let Some(path) = find_tool("intelephense") {
                Some(ServerSpec::new(path_of(path), &["--stdio"], "php"))
            } else {
                None
            }
        }
        Language::Other => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_go_and_php() {
        assert_eq!(Language::from_extension("go"), Language::Go);
        assert_eq!(Language::from_extension("PHP"), Language::Php);
        assert_eq!(Language::from_extension("phtml"), Language::Php);
        assert_eq!(Language::from_extension("txt"), Language::Other);
    }

    #[test]
    fn detects_from_path() {
        assert_eq!(Language::from_path(Path::new("main.go")), Language::Go);
        assert_eq!(Language::from_path(Path::new("index.php")), Language::Php);
        assert_eq!(Language::from_path(Path::new("README")), Language::Other);
    }

    #[test]
    fn language_ids_match_lsp() {
        assert_eq!(Language::Go.language_id(), "go");
        assert_eq!(Language::Php.language_id(), "php");
    }

    #[test]
    fn absolute_path_is_checked_directly() {
        // `/bin/sh` exists on any Unix CI box.
        #[cfg(unix)]
        assert!(find_in_path("/bin/sh").is_some());
    }
}
