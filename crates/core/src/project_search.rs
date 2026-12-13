//! Literal project-wide search for `Ctrl+Shift+F`.
//!
//! The local path walks the file list produced by [`crate::source_index`] and
//! reads the files itself; the WSL path delegates to `rg` (or `grep` when
//! `rg` is missing) inside the distribution so the 9P share is not involved.
//!
//! Matching is a plain, case-aware substring search. Regular expressions are
//! intentionally not supported: the default project search is literal, and it
//! keeps the WSL command line free of escaping.

use std::{
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

/// Files larger than this are not searched.
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Upper bound for files inspected by one local search.
pub const MAX_SEARCH_FILES: usize = 20_000;

/// Upper bound for bytes read by one local search.
pub const MAX_SEARCH_BYTES: u64 = 200 * 1024 * 1024;

/// How many bytes at the start of a file are checked for a NUL byte.
const BINARY_PREFIX: usize = 8 * 1024;

/// Maximum number of characters kept from a matching line.
const MAX_TEXT_CHARS: usize = 200;

/// Characters kept before the match when a line is truncated.
const CONTEXT_BEFORE: usize = 60;

/// How long a search command inside WSL may run.
const WSL_TIMEOUT: Duration = Duration::from_secs(30);

/// Directories that are never searched, at any depth. Mirrors
/// [`crate::source_index`] so both paths see the same project.
const EXCLUDED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "vendor",
    "target",
    "dist",
    "build",
    ".cache",
    ".idea",
    ".vscode",
    "tmp",
];

/// One match: a file, a 1-based line and character column, and the line text
/// around the match with the trailing newline removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// Project-relative path with `/` separators.
    pub path: String,
    /// 1-based line number.
    pub line: u32,
    /// 1-based column in characters.
    pub column: u32,
    /// Matching line, truncated to [`MAX_TEXT_CHARS`] characters.
    pub text: String,
}

/// Knobs for one search request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub max_results: usize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            case_sensitive: false,
            whole_word: false,
            max_results: 200,
        }
    }
}

/// Search the files already listed in `index` under `root`.
///
/// Binary files (a NUL in the first [`BINARY_PREFIX`] bytes) and files larger
/// than [`MAX_FILE_BYTES`] are skipped. The walk stops at `max_results`, after
/// [`MAX_SEARCH_FILES`] files or [`MAX_SEARCH_BYTES`] read.
pub fn search_local(root: &Path, index: &[String], query: &str, opts: &SearchOptions) -> Vec<Hit> {
    search_local_cancellable(root, index, query, opts, &AtomicBool::new(false))
}

/// Stop scanning when a newer query supersedes the caller.
pub fn search_local_cancellable(
    root: &Path,
    index: &[String],
    query: &str,
    opts: &SearchOptions,
    cancel: &AtomicBool,
) -> Vec<Hit> {
    let query = query.trim_end_matches(['\r', '\n']);
    if cancel.load(Ordering::Relaxed) || query.is_empty() || opts.max_results == 0 {
        return Vec::new();
    }

    let mut hits = Vec::new();
    let mut bytes_read = 0u64;

    for (scanned, relative) in index.iter().enumerate() {
        if cancel.load(Ordering::Relaxed)
            || hits.len() >= opts.max_results
            || scanned >= MAX_SEARCH_FILES
        {
            break;
        }

        let full = root.join(relative);
        let Ok(metadata) = std::fs::metadata(&full) else {
            continue;
        };
        if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
            continue;
        }
        if bytes_read + metadata.len() > MAX_SEARCH_BYTES {
            break;
        }

        let Ok(bytes) = std::fs::read(&full) else {
            continue;
        };
        bytes_read += bytes.len() as u64;
        if bytes.iter().take(BINARY_PREFIX).any(|byte| *byte == 0) {
            continue;
        }

        let text = String::from_utf8_lossy(&bytes);
        search_lines(relative, &text, query, opts, &mut hits, cancel);
    }

    hits
}

/// Search `unix_root` inside `distro` with `rg`, falling back to `grep -rnI`
/// when `rg` is not installed.
///
/// A timeout returns whatever was read before the process was killed (often
/// nothing) instead of panicking.
pub fn search_wsl(distro: &str, unix_root: &str, query: &str, opts: &SearchOptions) -> Vec<Hit> {
    search_wsl_cancellable(distro, unix_root, query, opts, &AtomicBool::new(false))
}

/// Stop scanning when a newer query supersedes the caller.
pub fn search_wsl_cancellable(
    distro: &str,
    unix_root: &str,
    query: &str,
    opts: &SearchOptions,
    cancel: &AtomicBool,
) -> Vec<Hit> {
    let query = query.trim_end_matches(['\r', '\n']);
    if cancel.load(Ordering::Relaxed) || query.is_empty() || opts.max_results == 0 {
        return Vec::new();
    }

    let path = wsl_path(unix_root);
    let mut command = wsl_command(distro, unix_root, &path);
    command.args([
        "rg",
        "--line-number",
        "--no-heading",
        "--color",
        "never",
        "--fixed-strings",
        "--max-filesize",
        "2M",
    ]);
    command.arg("--max-count").arg(opts.max_results.to_string());
    if !opts.case_sensitive {
        command.arg("--ignore-case");
    }
    if opts.whole_word {
        command.arg("--word-regexp");
    }
    for dir in EXCLUDED_DIRS {
        command.arg("--glob").arg(format!("!{dir}/**"));
    }
    command.arg("--").arg(query);

    match run_with_timeout(command, WSL_TIMEOUT, cancel) {
        Outcome::SpawnFailed => Vec::new(),
        Outcome::TimedOut(stdout) => parse_search_output(&stdout, query, opts),
        Outcome::Finished { code: 127, .. } => {
            search_wsl_grep(distro, unix_root, query, opts, cancel)
        }
        // `rg` exits 1 when there are no matches; other non-zero codes are
        // usually permission errors, but any output already printed is still
        // useful, so parse it.
        Outcome::Finished { stdout, .. } => parse_search_output(&stdout, query, opts),
    }
}

/// The `grep` fallback used when `rg` is not available in the distribution.
fn search_wsl_grep(
    distro: &str,
    unix_root: &str,
    query: &str,
    opts: &SearchOptions,
    cancel: &AtomicBool,
) -> Vec<Hit> {
    let path = wsl_path(unix_root);
    let mut command = wsl_command(distro, unix_root, &path);
    command.args(["grep", "-r", "-n", "-I", "-F"]);
    if !opts.case_sensitive {
        command.arg("-i");
    }
    if opts.whole_word {
        command.arg("-w");
    }
    command.arg("-m").arg(opts.max_results.to_string());
    for dir in EXCLUDED_DIRS {
        command.arg(format!("--exclude-dir={dir}"));
    }
    command.args(["--", query, "."]);

    match run_with_timeout(command, WSL_TIMEOUT, cancel) {
        Outcome::TimedOut(stdout) => parse_search_output(&stdout, query, opts),
        Outcome::Finished { stdout, .. } => parse_search_output(&stdout, query, opts),
        Outcome::SpawnFailed => Vec::new(),
    }
}

/// Byte range of the first match of `query` in `line`.
///
/// `whole_word` requires non-word characters (or the line ends) on both sides.
/// Shared with the UI so result highlighting uses the same rules as matching.
pub fn find_match(
    line: &str,
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
) -> Option<(usize, usize)> {
    if query.is_empty() {
        return None;
    }
    let haystack: Vec<(usize, char)> = line.char_indices().collect();
    let needle: Vec<char> = query.chars().collect();
    if needle.len() > haystack.len() {
        return None;
    }

    for start in 0..=haystack.len() - needle.len() {
        let matches = needle.iter().enumerate().all(|(offset, expected)| {
            chars_equal(haystack[start + offset].1, *expected, case_sensitive)
        });
        if !matches {
            continue;
        }
        if whole_word && !word_bounded(&haystack, start, needle.len()) {
            continue;
        }

        let byte_start = haystack[start].0;
        let byte_end = haystack
            .get(start + needle.len())
            .map(|(byte, _)| *byte)
            .unwrap_or(line.len());
        return Some((byte_start, byte_end));
    }

    None
}

fn search_lines(
    path: &str,
    text: &str,
    query: &str,
    opts: &SearchOptions,
    hits: &mut Vec<Hit>,
    cancel: &AtomicBool,
) {
    for (number, raw) in text.lines().enumerate() {
        if cancel.load(Ordering::Relaxed) || hits.len() >= opts.max_results {
            break;
        }
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let Some((start, _end)) = find_match(line, query, opts.case_sensitive, opts.whole_word)
        else {
            continue;
        };
        let char_start = line[..start].chars().count();
        hits.push(Hit {
            path: path.to_string(),
            line: number as u32 + 1,
            column: char_start as u32 + 1,
            text: excerpt(line, char_start),
        });
    }
}

/// Keep at most [`MAX_TEXT_CHARS`] characters around the match starting at
/// `match_char`.
fn excerpt(line: &str, match_char: usize) -> String {
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= MAX_TEXT_CHARS {
        return line.to_string();
    }

    let mut start = match_char.saturating_sub(CONTEXT_BEFORE);
    let mut end = (start + MAX_TEXT_CHARS).min(chars.len());
    start = end.saturating_sub(MAX_TEXT_CHARS);
    if end <= start {
        end = chars.len();
    }
    chars[start..end].iter().collect()
}

fn chars_equal(left: char, right: char, case_sensitive: bool) -> bool {
    if case_sensitive {
        left == right
    } else {
        fold(left) == fold(right)
    }
}

/// Lowercase one character without changing the character count, so folds keep
/// the same indices as the original line.
fn fold(ch: char) -> char {
    ch.to_lowercase().next().unwrap_or(ch)
}

fn word_bounded(haystack: &[(usize, char)], start: usize, len: usize) -> bool {
    let before = start == 0 || !is_word_char(haystack[start - 1].1);
    let after = start + len >= haystack.len() || !is_word_char(haystack[start + len].1);
    before && after
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Parse `rg --no-heading`/`grep -n` output: `path:line:text`.
///
/// Splitting at the first two colons keeps `:` inside the matched text and
/// spaces inside the path intact.
fn parse_search_output(stdout: &[u8], query: &str, opts: &SearchOptions) -> Vec<Hit> {
    let text = String::from_utf8_lossy(stdout);
    let mut hits = Vec::new();

    for raw in text.lines() {
        if hits.len() >= opts.max_results {
            break;
        }
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let Some((path, rest)) = raw.split_once(':') else {
            continue;
        };
        let Some((number, body)) = rest.split_once(':') else {
            continue;
        };
        let Ok(line) = number.parse::<u32>() else {
            continue;
        };
        let path = path.strip_prefix("./").unwrap_or(path);
        if path.is_empty() || line == 0 {
            continue;
        }

        let (column, snippet) = match find_match(body, query, opts.case_sensitive, opts.whole_word)
        {
            Some((start, _end)) => {
                let char_start = body[..start].chars().count();
                (char_start as u32 + 1, excerpt(body, char_start))
            }
            None => (1, excerpt(body, 0)),
        };

        hits.push(Hit {
            path: path.to_string(),
            line,
            column,
            text: snippet,
        });
    }

    hits
}

/// Build a `wsl.exe … -- env PATH=…` command with `C:\` as its working
/// directory: `wsl.exe` must not inherit a UNC working directory.
fn wsl_command(distro: &str, unix_root: &str, path: &str) -> Command {
    let mut command = Command::new("wsl.exe");
    let path_arg = format!("PATH={path}");
    command.args([
        "-d",
        distro,
        "--cd",
        unix_root,
        "--",
        "env",
        path_arg.as_str(),
    ]);
    command.current_dir("C:\\");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// PATH for commands run inside the distribution, with the usual per-user
/// tool locations in front of the system directories.
fn wsl_path(unix_root: &str) -> String {
    let mut parts = Vec::new();
    if let Some(home) = unix_home(unix_root) {
        parts.push(format!("{home}/.cargo/bin"));
        parts.push(format!("{home}/.local/bin"));
        parts.push(format!("{home}/go/bin"));
    }
    parts.extend(
        [
            "/usr/local/sbin",
            "/usr/local/bin",
            "/usr/sbin",
            "/usr/bin",
            "/sbin",
            "/bin",
        ]
        .map(str::to_string),
    );
    parts.join(":")
}

fn unix_home(unix_path: &str) -> Option<String> {
    let mut parts = unix_path.trim_start_matches('/').split('/');
    match (parts.next(), parts.next()) {
        (Some("home"), Some(user)) if !user.is_empty() => Some(format!("/home/{user}")),
        (Some("root"), _) => Some("/root".to_string()),
        _ => None,
    }
}

enum Outcome {
    Finished { code: i32, stdout: Vec<u8> },
    TimedOut(Vec<u8>),
    SpawnFailed,
}

/// Run `command`, collecting stdout on a helper thread so the caller can stop
/// a hung process after `timeout`.
fn run_with_timeout(mut command: Command, timeout: Duration, cancel: &AtomicBool) -> Outcome {
    use std::io::Read;

    let Ok(mut child) = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .spawn()
    else {
        return Outcome::SpawnFailed;
    };
    let Some(mut stdout) = child.stdout.take() else {
        return Outcome::SpawnFailed;
    };

    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        let _ = sender.send(buffer);
    });

    let deadline = std::time::Instant::now() + timeout;
    let result = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Outcome::TimedOut(Vec::new());
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match receiver.recv_timeout(left.min(Duration::from_millis(40))) {
            Err(mpsc::RecvTimeoutError::Timeout) if !left.is_zero() => continue,
            result => break result,
        }
    };
    match result {
        Ok(stdout) => {
            let code = child
                .wait()
                .ok()
                .and_then(|status| status.code())
                .unwrap_or(-1);
            Outcome::Finished { code, stdout }
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            // The reader thread may still deliver what it managed to read
            // before the process was killed.
            let partial = receiver
                .recv_timeout(Duration::from_millis(250))
                .unwrap_or_default();
            Outcome::TimedOut(partial)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    #[test]
    fn cancelled_search_returns_no_results() {
        let dir = temp_dir("cancel");
        fs::write(dir.join("file"), "needle").unwrap();
        let hits = search_local_cancellable(
            &dir,
            &["file".into()],
            "needle",
            &SearchOptions::default(),
            &AtomicBool::new(true),
        );
        assert!(hits.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "corvus-project-search-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn options(case_sensitive: bool, whole_word: bool, max_results: usize) -> SearchOptions {
        SearchOptions {
            case_sensitive,
            whole_word,
            max_results,
        }
    }

    #[test]
    fn search_is_case_insensitive_by_default() {
        let root = temp_dir("case-insensitive");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/main.go"),
            "package main\n\nfunc Hello() {}\n",
        )
        .unwrap();

        let index = vec!["src/main.go".to_string()];
        let hits = search_local(&root, &index, "hello", &options(false, false, 10));

        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "src/main.go");
        assert_eq!(hits[0].line, 3);
        assert_eq!(hits[0].column, 6);
        assert_eq!(hits[0].text, "func Hello() {}");
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn case_sensitive_search_respects_case() {
        let root = temp_dir("case-sensitive");
        fs::write(root.join("a.txt"), "Hello\nhello\n").unwrap();

        let index = vec!["a.txt".to_string()];
        let hits = search_local(&root, &index, "Hello", &options(true, false, 10));

        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 1);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn whole_word_skips_substrings() {
        let root = temp_dir("whole-word");
        fs::write(root.join("a.txt"), "concatenate cat\n").unwrap();

        let index = vec!["a.txt".to_string()];
        let hits = search_local(&root, &index, "cat", &options(false, true, 10));

        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].column, 13);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn long_lines_are_truncated_around_the_match() {
        let root = temp_dir("truncate");
        let line = format!("{}needle{}", "a".repeat(500), "b".repeat(500));
        fs::write(root.join("a.txt"), &line).unwrap();

        let index = vec!["a.txt".to_string()];
        let hits = search_local(&root, &index, "needle", &options(false, false, 10));

        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text.chars().count(), MAX_TEXT_CHARS);
        assert!(hits[0].text.contains("needle"));
        assert_eq!(hits[0].column, 501);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn binary_and_large_files_are_skipped() {
        let root = temp_dir("skipped");
        fs::write(root.join("binary.dat"), b"needle\0more").unwrap();
        let mut large = vec![b'a'; MAX_FILE_BYTES as usize + 1];
        large[..6].copy_from_slice(b"needle");
        fs::write(root.join("large.txt"), large).unwrap();
        fs::write(root.join("small.txt"), "needle\n").unwrap();

        let index = vec![
            "binary.dat".to_string(),
            "large.txt".to_string(),
            "small.txt".to_string(),
        ];
        let hits = search_local(&root, &index, "needle", &options(false, false, 10));

        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "small.txt");
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn stops_at_max_results() {
        let root = temp_dir("limit");
        let content: String = (0..10).map(|_| "needle\n").collect();
        fs::write(root.join("a.txt"), content).unwrap();

        let index = vec!["a.txt".to_string()];
        let hits = search_local(&root, &index, "needle", &options(false, false, 3));

        assert_eq!(hits.len(), 3);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn parses_rg_output_with_spaces_and_colons() {
        let stdout =
            b"./src/My File.go:12:let needle = foo: bar;\n./src/My File.go:40:foo: needle\n";
        let hits = parse_search_output(stdout, "needle", &options(false, false, 10));

        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path, "src/My File.go");
        assert_eq!(hits[0].line, 12);
        assert_eq!(hits[0].column, 5);
        assert_eq!(hits[0].text, "let needle = foo: bar;");
        assert_eq!(hits[1].line, 40);
        assert_eq!(hits[1].column, 6);
        assert_eq!(hits[1].text, "foo: needle");
    }

    #[test]
    fn parses_grep_output_and_skips_malformed_lines() {
        let stdout = b"./a/b.txt:3:xxx:yyy needle\nnot a match\n./c.txt:xx:needle\n";
        let hits = parse_search_output(stdout, "needle", &options(false, false, 10));

        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "a/b.txt");
        assert_eq!(hits[0].line, 3);
        assert_eq!(hits[0].column, 9);
        assert_eq!(hits[0].text, "xxx:yyy needle");
    }

    #[test]
    fn parses_output_with_crlf() {
        let stdout = b"a.txt:7:needle\r\n";
        let hits = parse_search_output(stdout, "needle", &options(false, false, 10));

        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text, "needle");
    }

    #[test]
    fn find_match_reports_byte_offsets() {
        // 2-byte `π` before the match: the byte offset is 4, the character
        // column passed to `Hit` would be 4 as well (`π`, `x`, space, `n`).
        let (start, end) = find_match("πx needle", "needle", false, false).unwrap();
        assert_eq!((start, end), (4, 10));
        assert_eq!("πx needle"[..start].chars().count(), 3);
    }

    #[test]
    fn empty_query_finds_nothing() {
        let root = temp_dir("empty");
        fs::write(root.join("a.txt"), "anything\n").unwrap();
        let index = vec!["a.txt".to_string()];
        assert!(search_local(&root, &index, "  ", &options(false, false, 10)).is_empty());
        assert!(search_local(&root, &index, "", &options(false, false, 10)).is_empty());
        fs::remove_dir_all(root).ok();
    }
}
