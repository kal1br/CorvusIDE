//! Language detection and language-server discovery.

use std::{
    env,
    path::{Path, PathBuf},
};

/// Languages the spike targets. Adding one means: a tree-sitter grammar in the
/// UI crate, a [`ServerSpec`] here, and a `languageId` mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    Go,
    Php,
    Html,
    JavaScript,
    Markdown,
    DotEnv,
    Other,
}

/// `.env`, `.env.local`, `.env.production`, ... files use shell-style
/// `KEY=value` assignments but have no meaningful extension.
pub fn is_dotenv_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == ".env" || name.starts_with(".env.")
}

impl Language {
    pub fn from_extension(ext: &str) -> Self {
        match ext.to_ascii_lowercase().as_str() {
            "go" => Self::Go,
            "php" | "phtml" | "php3" | "php4" | "php5" => Self::Php,
            "html" | "htm" | "xhtml" => Self::Html,
            "js" | "mjs" | "cjs" | "jsx" => Self::JavaScript,
            "md" | "markdown" | "mdx" => Self::Markdown,
            "env" => Self::DotEnv,
            _ => Self::Other,
        }
    }

    pub fn from_path(path: &Path) -> Self {
        if let Some(name) = path.file_name().and_then(|name| name.to_str())
            && is_dotenv_name(name)
        {
            return Self::DotEnv;
        }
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
            Self::Html => "html",
            Self::JavaScript => "javascript",
            Self::Markdown => "markdown",
            Self::DotEnv => "dotenv",
            Self::Other => "plaintext",
        }
    }

    /// tree-sitter / editor highlighter name.
    pub fn highlighter_name(self) -> &'static str {
        match self {
            Self::Go => "go",
            Self::Php => "php",
            Self::Html => "html",
            Self::JavaScript => "javascript",
            Self::Markdown => "markdown",
            // `.env` is shell-style; the Bash grammar highlights assignments
            // and comments reasonably well.
            Self::DotEnv => "bash",
            Self::Other => "text",
        }
    }

    /// Whether a language server can be started for this language.
    pub fn has_language_server(self) -> bool {
        matches!(self, Self::Go | Self::Php)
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
        return is_executable(candidate).then_some(candidate.to_path_buf());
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
        Language::Php => find_tool("phpactor")
            .map(|path| ServerSpec::new(path_of(path), &["language-server"], "php"))
            .or_else(|| {
                find_tool("intelephense")
                    .map(|path| ServerSpec::new(path_of(path), &["--stdio"], "php"))
            }),
        Language::Other
        | Language::Html
        | Language::JavaScript
        | Language::Markdown
        | Language::DotEnv => None,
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
    fn detects_web_and_markup_languages() {
        assert_eq!(Language::from_extension("html"), Language::Html);
        assert_eq!(Language::from_extension("HTM"), Language::Html);
        assert_eq!(Language::from_extension("js"), Language::JavaScript);
        assert_eq!(Language::from_extension("mjs"), Language::JavaScript);
        assert_eq!(Language::from_extension("jsx"), Language::JavaScript);
        assert_eq!(Language::from_extension("md"), Language::Markdown);
        assert_eq!(Language::from_extension("markdown"), Language::Markdown);
        assert_eq!(Language::from_extension("env"), Language::DotEnv);
    }

    #[test]
    fn detects_dotenv_files_by_name() {
        assert_eq!(Language::from_path(Path::new(".env")), Language::DotEnv);
        assert_eq!(
            Language::from_path(Path::new(".env.local")),
            Language::DotEnv
        );
        assert_eq!(
            Language::from_path(Path::new("/srv/app/.env.production")),
            Language::DotEnv
        );
        assert!(is_dotenv_name(".env"));
        assert!(is_dotenv_name(".env.example"));
        assert!(!is_dotenv_name(".gitignore"));
        assert!(!is_dotenv_name("env"));
    }

    #[test]
    fn detects_from_path() {
        assert_eq!(Language::from_path(Path::new("main.go")), Language::Go);
        assert_eq!(Language::from_path(Path::new("index.php")), Language::Php);
        assert_eq!(Language::from_path(Path::new("README")), Language::Other);
        assert_eq!(Language::from_path(Path::new("index.html")), Language::Html);
        assert_eq!(
            Language::from_path(Path::new("app.js")),
            Language::JavaScript
        );
        assert_eq!(
            Language::from_path(Path::new("NOTES.md")),
            Language::Markdown
        );
    }

    #[test]
    fn language_ids_match_lsp() {
        assert_eq!(Language::Go.language_id(), "go");
        assert_eq!(Language::Php.language_id(), "php");
        assert_eq!(Language::Html.language_id(), "html");
        assert_eq!(Language::JavaScript.language_id(), "javascript");
        assert_eq!(Language::Markdown.language_id(), "markdown");
        assert_eq!(Language::DotEnv.language_id(), "dotenv");
        assert!(Language::Go.has_language_server());
        assert!(Language::Php.has_language_server());
        assert!(!Language::Html.has_language_server());
        assert!(!Language::Other.has_language_server());
    }

    #[test]
    fn absolute_path_is_checked_directly() {
        // `/bin/sh` exists on any Unix CI box.
        #[cfg(unix)]
        assert!(find_in_path("/bin/sh").is_some());
    }
}
