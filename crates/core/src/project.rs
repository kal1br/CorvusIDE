//! Language detection and language-server discovery.

use std::{
    env,
    path::{Path, PathBuf},
};

/// Syntax detection is independent of language server availability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    Go,
    Php,
    Html,
    JavaScript,
    TypeScript,
    Tsx,
    Css,
    Vue,
    Markdown,
    DotEnv,
    Rust,
    Python,
    Ruby,
    Java,
    Kotlin,
    Scala,
    C,
    Cpp,
    CSharp,
    Swift,
    Zig,
    Lua,
    Elixir,
    Bash,
    PowerShell,
    Sql,
    GraphQL,
    Proto,
    Json,
    Toml,
    Yaml,
    Ini,
    Xml,
    Make,
    CMake,
    Dockerfile,
    GoMod,
    Diff,
    Astro,
    Svelte,
    Erb,
    Ejs,
    GoSum,
    GitIgnore,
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
        if matches!(ext, "C" | "H") {
            return Self::Cpp;
        }
        match ext.to_ascii_lowercase().as_str() {
            "rs" => Self::Rust,
            "py" | "pyw" | "pyi" => Self::Python,
            "rb" | "rake" | "gemspec" | "ru" => Self::Ruby,
            "java" => Self::Java,
            "kt" | "kts" | "ktm" => Self::Kotlin,
            "scala" | "sc" => Self::Scala,
            "c" | "h" => Self::C,
            "cc" | "cpp" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ipp" | "tpp" | "inl" => {
                Self::Cpp
            }
            "cs" | "csx" => Self::CSharp,
            "swift" => Self::Swift,
            "zig" | "zon" => Self::Zig,
            "lua" => Self::Lua,
            "ex" | "exs" => Self::Elixir,
            "sh" | "bash" | "zsh" | "ksh" | "bashrc" | "zshrc" => Self::Bash,
            "ps1" | "psm1" | "psd1" => Self::PowerShell,
            "sql" | "ddl" | "dml" | "pgsql" => Self::Sql,
            "graphql" | "gql" | "graphqls" => Self::GraphQL,
            "proto" => Self::Proto,
            "json" | "jsonc" | "jsonl" | "ndjson" | "geojson" | "webmanifest" | "ipynb"
            | "code-workspace" => Self::Json,
            "toml" => Self::Toml,
            "yaml" | "yml" => Self::Yaml,
            "ini" | "cfg" | "properties" => Self::Ini,
            "xml" | "xsd" | "xsl" | "xslt" | "svg" | "rss" | "atom" | "plist" | "csproj"
            | "fsproj" | "vbproj" | "props" | "targets" | "pom" => Self::Xml,
            "mk" | "mak" | "makefile" => Self::Make,
            "cmake" => Self::CMake,
            "dockerfile" | "containerfile" => Self::Dockerfile,
            "diff" | "patch" => Self::Diff,
            "astro" => Self::Astro,
            "svelte" => Self::Svelte,
            "erb" => Self::Erb,
            "ejs" => Self::Ejs,

            "go" => Self::Go,
            "php" | "phtml" | "php3" | "php4" | "php5" => Self::Php,
            "html" | "htm" | "xhtml" => Self::Html,
            "ts" | "mts" | "cts" => Self::TypeScript,
            "tsx" => Self::Tsx,
            "css" | "scss" => Self::Css,
            "vue" => Self::Vue,
            "js" | "mjs" | "cjs" | "jsx" => Self::JavaScript,
            "md" | "markdown" | "mdx" => Self::Markdown,
            "env" => Self::DotEnv,
            _ => Self::Other,
        }
    }

    pub fn from_path(path: &Path) -> Self {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if is_dotenv_name(name) {
            return Self::DotEnv;
        }
        match name.to_ascii_lowercase().as_str() {
            "cargo.lock" | "poetry.lock" | "pdm.lock" | "uv.lock" | "gopkg.lock" => Self::Toml,
            "composer.lock" | "pipfile.lock" | "deno.lock" | "flake.lock" | "bun.lock"
            | "symfony.lock" | "package.resolved" | ".babelrc" | ".eslintrc.json" | ".swcrc"
            | ".bowerrc" | ".jshintrc" | ".nycrc" => Self::Json,
            "yarn.lock" | "pubspec.lock" | "podfile.lock" | "pnpm-lock.yaml" | ".clang-format"
            | ".clang-tidy" | ".yamllint" => Self::Yaml,
            "pipfile" | "cargo.toml.orig" => Self::Toml,
            "go.sum" | "go.work.sum" => Self::GoSum,
            ".gitignore" | ".dockerignore" | ".npmignore" | ".prettierignore" | ".eslintignore"
            | ".ignore" | ".rgignore" => Self::GitIgnore,
            "go.mod" => Self::GoMod,
            "makefile" | "gnumakefile" | "bsdmakefile" => Self::Make,
            "cmakelists.txt" => Self::CMake,
            "dockerfile" | "containerfile" => Self::Dockerfile,
            "gemfile" | "rakefile" | "vagrantfile" | "podfile" | "brewfile" | "guardfile" => {
                Self::Ruby
            }
            ".profile" | ".bashrc" | ".bash_profile" | ".bash_aliases" | ".zshrc" | ".zprofile"
            | ".zshenv" | "gradlew" | "mvnw" => Self::Bash,
            ".editorconfig"
            | ".gitconfig"
            | ".gitmodules"
            | ".npmrc"
            | ".pypirc"
            | ".flake8"
            | ".coveragerc"
            | "php.ini-development"
            | "php.ini-production" => Self::Ini,
            "phpunit.xml.dist" | "phpcs.xml.dist" | ".phpcs.xml.dist" => Self::Xml,
            n if n.starts_with("dockerfile.") || n.starts_with("containerfile.") => {
                Self::Dockerfile
            }
            n if n.starts_with("makefile.") => Self::Make,
            _ => path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(Self::from_extension)
                .unwrap_or(Self::Other),
        }
    }

    /// Probe only ambiguous text files. A process lock containing a PID is plain text.
    pub fn from_source(path: &Path, text: &str) -> Self {
        let language = Self::from_path(path);
        if language != Self::Other {
            return language;
        }
        let prefix = text[..text.floor_char_boundary(4096)]
            .trim_start_matches('\u{feff}')
            .trim_start();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if name.ends_with(".lock")
            || matches!(
                name.as_str(),
                ".prettierrc" | ".eslintrc" | ".stylelintrc" | ".conf"
            )
            || name.ends_with(".conf")
        {
            let Some(line) = prefix
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("//"))
            else {
                return Self::Other;
            };
            if line.starts_with('{') {
                return Self::Json;
            }
            let assignment = if name.ends_with(".conf") {
                Self::Ini
            } else {
                Self::Toml
            };
            if let Some(rest) = line.strip_prefix('[') {
                // JSON arrays begin with values. TOML tables begin with a key.
                let key = rest.trim_start_matches('[').trim_start();
                if line.contains(']')
                    && key.starts_with(|c: char| c.is_alphabetic() || c == '_')
                    && !matches!(
                        key.split([',', ']']).next().map(str::trim),
                        Some("true" | "false" | "null")
                    )
                {
                    return assignment;
                }
                return Self::Json;
            }
            if line == "---" || line.starts_with("- ") {
                return Self::Yaml;
            }
            match line.find(['=', ':']).map(|pos| &line[pos..]) {
                Some(s) if s.starts_with('=') => return assignment,
                Some(s) if s == ":" || s.starts_with(": ") => return Self::Yaml,
                _ => {}
            }
        }
        if let Some(shebang) = prefix.lines().next().and_then(|l| l.strip_prefix("#!")) {
            let mut words = shebang.split_whitespace();
            let exe = words
                .next()
                .unwrap_or_default()
                .rsplit('/')
                .next()
                .unwrap_or_default();
            let exe = if exe == "env" {
                words
                    .find(|s| !s.starts_with('-') && !s.contains('='))
                    .unwrap_or_default()
            } else {
                exe
            };
            return match exe {
                "sh" | "bash" | "zsh" | "ksh" | "dash" => Self::Bash,
                "ruby" => Self::Ruby,
                "pwsh" => Self::PowerShell,
                "node" | "nodejs" => Self::JavaScript,
                "php" => Self::Php,
                s if s.starts_with("python") => Self::Python,
                _ => Self::Other,
            };
        }
        Self::Other
    }

    /// LSP `languageId`.
    pub fn language_id(self) -> &'static str {
        match self {
            Self::Go => "go",
            Self::Php => "php",
            Self::Html => "html",
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
            Self::Tsx => "typescriptreact",
            Self::Css => "css",
            Self::Vue => "vue",
            Self::Markdown => "markdown",
            Self::DotEnv => "dotenv",
            Self::Rust => "rust",
            Self::Python => "python",
            Self::Ruby => "ruby",
            Self::Java => "java",
            Self::Kotlin => "kotlin",
            Self::Scala => "scala",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::CSharp => "csharp",
            Self::Swift => "swift",
            Self::Zig => "zig",
            Self::Lua => "lua",
            Self::Elixir => "elixir",
            Self::Bash => "bash",
            Self::PowerShell => "powershell",
            Self::Sql => "sql",
            Self::GraphQL => "graphql",
            Self::Proto => "proto",
            Self::Json => "json",
            Self::Toml => "toml",
            Self::Yaml => "yaml",
            Self::Ini => "ini",
            Self::Xml => "xml",
            Self::Make => "make",
            Self::CMake => "cmake",
            Self::Dockerfile => "dockerfile",
            Self::GoSum => "gosum",
            Self::GitIgnore => "gitignore",
            Self::GoMod => "gomod",
            Self::Diff => "diff",
            Self::Astro => "astro",
            Self::Svelte => "svelte",
            Self::Erb => "erb",
            Self::Ejs => "ejs",
            Self::Other => "plaintext",
        }
    }

    /// tree-sitter / editor highlighter name.
    pub fn highlighter_name(self) -> &'static str {
        match self {
            Self::Tsx => "tsx",
            Self::Vue => "html",
            Self::DotEnv => "bash",
            Self::Other => "text",
            _ => self.language_id(),
        }
    }

    /// Whether an external language server can be started for this language.
    ///
    /// PHP is handled by the embedded engine in `crate::php`, not by an LSP
    /// process, so it is intentionally excluded.
    pub fn has_language_server(self) -> bool {
        matches!(
            self,
            Self::Go | Self::JavaScript | Self::TypeScript | Self::Tsx
        )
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
    #[cfg(windows)]
    for ext in ["exe", "cmd", "bat"] {
        if let Some(found) = find_in_path(&format!("{name}.{ext}")) {
            return Some(found);
        }
    }
    if let Some(found) = find_in_path(name) {
        return Some(found);
    }

    #[cfg(windows)]
    {
        let path = match name {
            "gopls" => {
                env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("go/bin/gopls.exe"))
            }
            _ => None,
        };
        if let Some(path) = path.filter(|p| is_executable(p)) {
            return Some(path);
        }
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
/// * PHP → none: handled by the embedded engine (`corvus_core::php`).
pub fn server_for(language: Language) -> Option<ServerSpec> {
    let path_of = |path: PathBuf| path.to_string_lossy().to_string();

    match language {
        Language::Go => find_tool("gopls").map(|path| ServerSpec::new(path_of(path), &[], "go")),
        Language::JavaScript | Language::TypeScript | Language::Tsx => {
            find_tool("typescript-language-server")
                .map(|path| ServerSpec::new(path_of(path), &["--stdio"], language.language_id()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lockfiles_follow_their_actual_formats() {
        for (path, lang) in [
            ("Cargo.lock", Language::Toml),
            ("uv.lock", Language::Toml),
            ("poetry.lock", Language::Toml),
            ("composer.lock", Language::Json),
            ("Pipfile.lock", Language::Json),
            ("deno.lock", Language::Json),
            ("package-lock.json", Language::Json),
            ("yarn.lock", Language::Yaml),
            ("pnpm-lock.yaml", Language::Yaml),
            ("go.sum", Language::GoSum),
            ("go.work.sum", Language::GoSum),
        ] {
            assert_eq!(Language::from_path(Path::new(path)), lang, "{path}");
            assert!(!lang.has_language_server());
        }
        let lock = Path::new("other.LOCK");
        for (text, expected) in [
            ("\u{feff}  { \"a\": 1 }", Language::Json),
            ("[1,2]", Language::Json),
            ("# generated\n[[package]]", Language::Toml),
            ("key = 'value: 1'", Language::Toml),
            ("# file\npackages:", Language::Yaml),
            ("34567", Language::Other),
            ("", Language::Other),
        ] {
            assert_eq!(Language::from_source(lock, text), expected, "{text}");
        }
        assert_eq!(
            Language::from_source(lock, &format!("{}я", " ".repeat(4095))),
            Language::Other
        );
    }

    #[test]
    fn detects_extensionless_scripts_and_build_files() {
        for (path, text, lang) in [
            ("script", "#!/usr/bin/env -S python3 -u", Language::Python),
            ("start", "#!/bin/bash", Language::Bash),
            ("Dockerfile.prod", "", Language::Dockerfile),
            ("Containerfile", "", Language::Dockerfile),
            ("CMakeLists.txt", "", Language::CMake),
            (".editorconfig", "", Language::Ini),
            ("go.mod", "", Language::GoMod),
            ("file.PY", "#!/bin/sh", Language::Python),
            ("no-ext", "hello", Language::Other),
        ] {
            assert_eq!(Language::from_source(Path::new(path), text), lang, "{path}");
        }
    }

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
        assert_eq!(Language::from_extension("ts"), Language::TypeScript);
        assert_eq!(
            Language::from_extension("tsx").language_id(),
            "typescriptreact"
        );
        assert_eq!(Language::from_extension("css"), Language::Css);
        assert_eq!(Language::from_extension("vue").highlighter_name(), "html");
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
        assert!(!Language::Php.has_language_server());
        assert!(!Language::Html.has_language_server());
        assert!(!Language::Other.has_language_server());
    }

    #[test]
    fn php_has_no_external_language_server() {
        assert!(server_for(Language::Php).is_none());
    }

    #[test]
    fn absolute_path_is_checked_directly() {
        // `/bin/sh` exists on any Unix CI box.
        #[cfg(unix)]
        assert!(find_in_path("/bin/sh").is_some());
    }
}
