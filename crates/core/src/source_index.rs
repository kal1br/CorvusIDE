//! Fuzzy project-file index for quick open (`Ctrl+P`).
//!
//! The index is a flat, sorted list of project-relative paths that use `/` as
//! the separator on every platform. Building it touches the file system, so
//! callers run [`build_local`] or [`build_wsl`] away from the UI thread; this
//! module itself has no GUI dependency.
//!
//! Matching is a plain subsequence search with bonuses for consecutive
//! characters, word boundaries (separators and camelCase) and a match at the
//! start of the file name. Everything is `std` only and deterministic.

use std::{
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

/// Upper bound for one index. Large monorepos are truncated; quick open is not
/// meant to enumerate generated trees.
pub const MAX_FILES: usize = 50_000;

/// Directories that are never indexed, at any depth.
const IGNORED_DIRS: &[&str] = &[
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

/// Maximum directory depth (the project root is depth 0).
const MAX_DEPTH: usize = 32;

/// How long a `find` inside WSL may run before it is treated as empty.
const WSL_TIMEOUT: Duration = Duration::from_secs(30);

/// One quick-open result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    /// Project-relative path with `/` separators.
    pub path: String,
    /// Higher is better. Ties are broken by `path` ascending.
    pub score: i64,
    /// Character indices into `path` that the query matched, for highlighting.
    pub positions: Vec<usize>,
}

/// Index a local project directory.
///
/// Hidden directories at the top level (`.github`, `.husky`, …) and the
/// well-known generated directories are skipped. Symlinked directories are not
/// followed, which keeps cycles out of the walk. Errors and unreadable
/// directories are ignored.
pub fn build_local(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];

    while let Some((dir, depth)) = stack.pop() {
        if depth >= MAX_DEPTH || files.len() >= MAX_FILES {
            continue;
        }
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };

        let mut entries: Vec<_> = read_dir.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            if files.len() >= MAX_FILES {
                break;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };

            if file_type.is_symlink() {
                // Follow links to files, never into directories (cycles).
                if entry.path().is_file()
                    && let Ok(relative) = entry.path().strip_prefix(root)
                {
                    files.push(relative_path(relative));
                }
                continue;
            }

            if file_type.is_dir() {
                if is_ignored_dir(&name, depth + 1) {
                    continue;
                }
                stack.push((entry.path(), depth + 1));
            } else if file_type.is_file()
                && let Ok(relative) = entry.path().strip_prefix(root)
            {
                files.push(relative_path(relative));
            }
        }
    }

    files.sort();
    files.dedup();
    files
}

/// Index a project inside a WSL distribution through `find`.
///
/// The command is `wsl.exe -d <distro> --cd <unix_root> -- find . -type f …`,
/// with the same exclusions as [`build_local`]. Any failure (missing `wsl.exe`,
/// timeout, non-zero exit) yields an empty index instead of an error.
pub fn build_wsl(distro: &str, unix_root: &str) -> Vec<String> {
    let mut command = Command::new("wsl.exe");
    command.args([
        "-d", distro, "--cd", unix_root, "--", "find", ".", "-type", "f",
    ]);
    for name in IGNORED_DIRS {
        command.args(["-not", "-path", &format!("./{name}/*")]);
    }
    // Hidden directories at the top level, but keep dotfiles (`.env`, …).
    command.args(["-not", "-path", "./.*/*"]);
    // `wsl.exe` must not inherit a UNC working directory.
    command.current_dir("C:\\");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    match run_with_timeout(command, WSL_TIMEOUT) {
        Some(stdout) => parse_find_output(&stdout),
        None => Vec::new(),
    }
}

/// Filter `index` by `query`.
///
/// An empty query returns the first `limit` paths with a zero score. Results
/// are sorted by score descending and then by path ascending, so the order is
/// stable between calls.
pub fn filter(index: &[String], query: &str, limit: usize) -> Vec<Match> {
    if limit == 0 {
        return Vec::new();
    }

    let query: Vec<char> = query
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .map(fold)
        .collect();
    if query.is_empty() {
        return index
            .iter()
            .take(limit)
            .map(|path| Match {
                path: path.clone(),
                score: 0,
                positions: Vec::new(),
            })
            .collect();
    }

    let mut matches: Vec<Match> = index
        .iter()
        .filter_map(|path| score_path(path, &query))
        .collect();
    matches.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.path.cmp(&b.path)));
    matches.truncate(limit);
    matches
}

/// Lowercase one character without changing the character count, so folded
/// indices still line up with the original path.
fn fold(ch: char) -> char {
    ch.to_lowercase().next().unwrap_or(ch)
}

/// Join a relative path with `/`, dropping `.` components.
fn relative_path(path: &Path) -> String {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::ParentDir => parts.push("..".to_string()),
            _ => {}
        }
    }
    parts.join("/")
}

fn is_ignored_dir(name: &str, depth: usize) -> bool {
    IGNORED_DIRS.contains(&name) || (depth == 1 && name.starts_with('.'))
}

fn run_with_timeout(mut command: Command, timeout: Duration) -> Option<Vec<u8>> {
    use std::io::Read;

    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;

    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        let _ = sender.send(buffer);
    });

    match receiver.recv_timeout(timeout) {
        Ok(buffer) => {
            let success = child.wait().map(|status| status.success()).unwrap_or(false);
            success.then_some(buffer)
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            None
        }
    }
}

fn parse_find_output(stdout: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(stdout);
    let mut files = Vec::new();
    for line in text.lines() {
        let Some(path) = line.trim_end_matches('\r').strip_prefix("./") else {
            continue;
        };
        if path.is_empty() || files.len() >= MAX_FILES {
            continue;
        }
        files.push(path.to_string());
    }
    files.sort();
    files.dedup();
    files
}

/// Score one candidate. `query` is already folded.
fn score_path(path: &str, query: &[char]) -> Option<Match> {
    let chars: Vec<char> = path.chars().collect();
    if query.len() > chars.len() {
        return None;
    }
    let folded: Vec<char> = chars.iter().map(|ch| fold(*ch)).collect();
    let name_start = chars.iter().rposition(|ch| *ch == '/').map_or(0, |i| i + 1);

    // Whole-path alignment is the fallback; a match that stays inside the file
    // name is usually what the user meant and is tried as well.
    let mut best: Option<Vec<usize>> = align(&folded, query, 0);
    if name_start > 0
        && let Some(positions) = align(&folded, query, name_start)
        && best.as_ref().is_none_or(|current| {
            score_positions(&chars, &positions, name_start, query)
                > score_positions(&chars, current, name_start, query)
        })
    {
        best = Some(positions);
    }
    let positions = best?;

    let score = score_positions(&chars, &positions, name_start, query);
    Some(Match {
        path: path.to_string(),
        score,
        positions,
    })
}

/// Greedy subsequence alignment starting at character `from`.
fn align(haystack: &[char], query: &[char], from: usize) -> Option<Vec<usize>> {
    let mut positions = Vec::with_capacity(query.len());
    let mut next = 0;
    for (index, ch) in haystack.iter().enumerate().skip(from) {
        if next == query.len() {
            break;
        }
        if *ch == query[next] {
            positions.push(index);
            next += 1;
        }
    }
    (next == query.len()).then_some(positions)
}

/// Sum the bonuses of one alignment. `query` is already folded.
fn score_positions(chars: &[char], positions: &[usize], name_start: usize, query: &[char]) -> i64 {
    let mut score = 0i64;
    let mut previous: Option<usize> = None;

    for &position in positions {
        score += 10;

        if let Some(previous) = previous {
            if position == previous + 1 {
                score += 18;
            } else {
                score -= 1;
            }
        }

        let previous_char = position.checked_sub(1).map(|index| chars[index]);
        let boundary = position == 0
            || previous_char.is_some_and(is_word_separator)
            || previous_char
                .is_some_and(|previous| previous.is_lowercase() && chars[position].is_uppercase());
        if boundary {
            score += 24;
        }

        if position == name_start {
            score += 48;
        }
        if position >= name_start {
            score += 4;
        }

        previous = Some(position);
    }

    let name = &chars[name_start..];
    let folded_name: Vec<char> = name.iter().map(|ch| fold(*ch)).collect();
    if folded_name == query {
        score += 600;
    } else if folded_name.starts_with(query) {
        score += 160;
    } else if folded_name
        .windows(query.len())
        .any(|window| window == query)
    {
        score += 60;
    }

    // Prefer short paths and shallow nesting.
    score -= (chars.len() as i64) / 4;
    score -= chars[..name_start].iter().filter(|ch| **ch == '/').count() as i64 * 4;
    score
}

fn is_word_separator(ch: char) -> bool {
    matches!(ch, '/' | '\\' | '_' | '-' | '.' | ' ')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| path.to_string()).collect()
    }

    #[test]
    fn empty_query_returns_first_files() {
        let files = index(&["a.rs", "b.rs", "c.rs"]);
        let matches = filter(&files, "", 2);
        let paths: Vec<_> = matches.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(paths, ["a.rs", "b.rs"]);
        assert!(
            matches
                .iter()
                .all(|m| m.score == 0 && m.positions.is_empty())
        );
    }

    #[test]
    fn empty_query_with_zero_limit_is_empty() {
        let files = index(&["a.rs"]);
        assert!(filter(&files, "", 0).is_empty());
    }

    #[test]
    fn exact_file_name_ranks_above_random_match() {
        let files = index(&["docs/random_main.go.bak", "src/main.go"]);
        let matches = filter(&files, "main.go", 10);
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].path, "src/main.go");
        assert!(matches[0].score > matches[1].score);
    }

    #[test]
    fn prefers_the_file_name_over_directories() {
        let files = index(&["src/main/app.rs", "src/domain.rs"]);
        let matches = filter(&files, "domain", 10);
        assert_eq!(matches[0].path, "src/domain.rs");
    }

    #[test]
    fn highlights_matched_characters() {
        let files = index(&["src/app_state.rs"]);
        let matches = filter(&files, "appstate", 10);
        assert_eq!(matches[0].positions, [4, 5, 6, 8, 9, 10, 11, 12]);
    }

    #[test]
    fn matches_camel_case_initials() {
        let files = index(&["src/QuickOpenPanel.rs"]);
        let matches = filter(&files, "qop", 10);
        assert_eq!(matches.len(), 1);
        // `Q` of `Quick`, then `O` and `p` of `Open`.
        assert_eq!(matches[0].positions, [4, 9, 10]);
    }

    #[test]
    fn matches_across_separators() {
        let files = index(&["src/quick_open_panel.rs"]);
        let matches = filter(&files, "qop", 10);
        assert_eq!(matches.len(), 1);
        // `q`, then the `o` and `p` of `open`.
        assert_eq!(matches[0].positions, [4, 10, 11]);
    }

    #[test]
    fn unmatched_query_returns_nothing() {
        let files = index(&["src/main.go", "src/app.rs"]);
        assert!(filter(&files, "zzz", 10).is_empty());
    }

    #[test]
    fn query_longer_than_path_does_not_match() {
        let files = index(&["a.rs"]);
        assert!(filter(&files, "aaaaaaaa", 10).is_empty());
    }

    #[test]
    fn respects_limit_and_is_deterministic() {
        let files = index(&["a/main.rs", "b/main.rs", "c/main.rs"]);
        let matches = filter(&files, "main.rs", 2);
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].path, "a/main.rs");
        assert_eq!(matches[1].path, "b/main.rs");
    }

    #[test]
    fn builds_local_index_and_skips_generated_dirs() {
        let root = std::env::temp_dir().join(format!(
            "corvus-source-index-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::create_dir_all(root.join(".hiddendir")).unwrap();
        std::fs::write(root.join("src/keep.rs"), "").unwrap();
        std::fs::write(root.join("target/skip.rs"), "").unwrap();
        std::fs::write(root.join(".hiddendir/hidden.rs"), "").unwrap();
        std::fs::write(root.join("top.go"), "").unwrap();

        let files = build_local(&root);

        assert_eq!(files, ["src/keep.rs", "top.go"]);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn parses_find_output() {
        let stdout = b"./src/main.go\r\n./README.md\nnot-a-path\n./src/main.go\n";
        assert_eq!(parse_find_output(stdout), ["README.md", "src/main.go"]);
    }
}
