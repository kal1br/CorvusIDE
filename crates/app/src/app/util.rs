//! Text, path and file-system helpers shared by the application modules.

use corvus_core::{
    lsp::TextChange,
    project::Language,
    project_search::{self, Hit},
};
use gpui_kit::component::input::{Position, Rope, RopeExt};
use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::workspace;

/// Write through a sibling temp file so an interrupted save does not truncate
/// the original. Falls back to a direct write where rename-over-existing is not
/// supported (some WSL shares).
pub(super) fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "buffer".to_string());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let temp = parent.join(format!(".{name}.corvus-{stamp}.tmp"));

    fs::write(&temp, text)?;
    if let Ok(metadata) = fs::metadata(path) {
        let _ = fs::set_permissions(&temp, metadata.permissions());
    }

    if fs::rename(&temp, path).is_ok() {
        return Ok(());
    }

    let result = fs::write(path, text);
    let _ = fs::remove_file(&temp);
    result
}

/// Maximum size of a file loaded into an editor buffer.
pub(super) const MAX_OPEN_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Check a text payload before installing it into an editor buffer.
pub(super) fn ensure_text_size(text: String, max_bytes: u64) -> std::io::Result<String> {
    if text.len() as u64 > max_bytes {
        return Err(std::io::Error::other(format!(
            "файл слишком большой ({} МБ, лимит {} МБ)",
            text.len() / (1024 * 1024),
            max_bytes / (1024 * 1024)
        )));
    }
    Ok(text)
}

/// Read a local text file after checking its size so huge logs cannot freeze
/// the UI or exhaust memory.
pub(super) fn read_file_text(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(std::io::Error::other("это не обычный файл"));
    }
    if metadata.len() > max_bytes {
        return Err(std::io::Error::other(format!(
            "файл слишком большой ({} МБ, лимит {} МБ)",
            metadata.len() / (1024 * 1024),
            max_bytes / (1024 * 1024)
        )));
    }
    fs::read_to_string(path)
}

/// One-line, length-limited error text for the status bar and problems panel.
pub(super) fn lsp_short(text: &str, max_chars: usize) -> String {
    let clean = text.replace(['\n', '\r'], " ");
    let clean = clean.trim();
    if clean.chars().count() <= max_chars {
        return clean.to_string();
    }
    let mut out: String = clean.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Map a URI from `window/showDocument` back to a file path.
pub(super) fn target_path(
    map: &Option<workspace::WslPathMap>,
    uri: &lsp_types::Uri,
) -> Option<PathBuf> {
    let value = uri.as_str();
    if let Some(map) = map
        && let Some(path) = map.path_from_uri(value)
    {
        return Some(path);
    }
    let url = url::Url::parse(value).ok()?;
    if let Some(map) = map
        && url.scheme() == "file"
        && url.host_str().is_none()
    {
        let path = percent_encoding::percent_decode_str(url.path())
            .decode_utf8()
            .ok()?;
        return Some(map.windows_path(&path));
    }
    url.to_file_path().ok()
}

/// Build the smallest ranged change between two snapshots of the document.
///
/// A multi-cursor edit becomes one range spanning both cursors; that is still
/// a valid incremental update and keeps the protocol traffic small compared to
/// sending the whole document on every keystroke.
pub(super) fn change_between(old: &str, new: &str) -> Option<TextChange> {
    if old == new {
        return None;
    }

    let old_bytes = old.as_bytes();
    let new_bytes = new.as_bytes();

    let mut prefix = 0;
    let limit = old_bytes.len().min(new_bytes.len());
    while prefix < limit && old_bytes[prefix] == new_bytes[prefix] {
        prefix += 1;
    }
    while prefix > 0 && !(old.is_char_boundary(prefix) && new.is_char_boundary(prefix)) {
        prefix -= 1;
    }

    let mut suffix = 0;
    while suffix < old_bytes.len() - prefix
        && suffix < new_bytes.len() - prefix
        && old_bytes[old_bytes.len() - 1 - suffix] == new_bytes[new_bytes.len() - 1 - suffix]
    {
        suffix += 1;
    }
    while suffix > 0
        && !(old.is_char_boundary(old.len() - suffix) && new.is_char_boundary(new.len() - suffix))
    {
        suffix -= 1;
    }

    let (start_line, start_character) = position_at(old, prefix);
    let (end_line, end_character) = position_at(old, old.len() - suffix);
    Some(TextChange {
        start_line,
        start_character,
        end_line,
        end_character,
        text: new[prefix..new.len() - suffix].to_string(),
    })
}

/// Convert a UTF-16 LSP position into the char-based position the editor uses.
pub(super) fn lsp_position_to_char(rope: &Rope, position: &lsp_types::Position) -> Position {
    let row = (position.line as usize).min(rope.lines_len().saturating_sub(1));
    let line = rope.slice_line(row);
    let byte = line.utf16_to_byte_idx(position.character as usize);
    let character = line.byte_to_char_idx(byte);
    Position::new(row as u32, character as u32)
}

/// Zero-based line and character position of a byte offset.
fn position_at(text: &str, byte: usize) -> (u32, u32) {
    let before = &text[..byte];
    let line = before.bytes().filter(|byte| *byte == b'\n').count() as u32;
    let line_start = before.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let character = before[line_start..].encode_utf16().count() as u32;
    (line, character)
}

/// Split a quick-open path into `(text, matched, is_file_name)` runs so the
/// directory can be muted, the file name brightened and matched characters
/// highlighted without a text-span API.
pub(super) fn path_runs(path: &str, positions: &[usize]) -> Vec<(String, bool, bool)> {
    let chars: Vec<char> = path.chars().collect();
    let name_start = chars
        .iter()
        .rposition(|ch| *ch == '/')
        .map_or(0, |index| index + 1);

    let mut runs: Vec<(String, bool, bool)> = Vec::new();
    for (index, ch) in chars.iter().enumerate() {
        let matched = positions.contains(&index);
        let is_name = index >= name_start;
        match runs.last_mut() {
            Some((text, run_matched, run_name))
                if *run_matched == matched && *run_name == is_name =>
            {
                text.push(*ch);
            }
            _ => runs.push((ch.to_string(), matched, is_name)),
        }
    }
    runs
}

/// Group flat hits by file, preserving the order of first appearance.
pub(super) fn group_hits(results: &[Hit]) -> Vec<(String, Vec<usize>)> {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, hit) in results.iter().enumerate() {
        match groups.iter_mut().find(|(path, _)| *path == hit.path) {
            Some((_, indices)) => indices.push(index),
            None => groups.push((hit.path.clone(), vec![index])),
        }
    }
    groups
}

/// Child index (file headers included) of the selected result, for scrolling.
pub(super) fn search_child_index(results: &[Hit], selected: usize) -> usize {
    let mut child = 0;
    for (_, indices) in group_hits(results) {
        child += 1; // file header
        if let Some(position) = indices.iter().position(|index| *index == selected) {
            return child + position;
        }
        child += indices.len();
    }
    0
}

/// Russian label for the number of results: 1 результат, 2–4 результата,
/// 5+ результатов (11–14 — результатов).
pub(super) fn results_label(count: usize) -> String {
    let last_two = count % 100;
    let last = count % 10;
    let word = if (11..=14).contains(&last_two) {
        "результатов"
    } else {
        match last {
            1 => "результат",
            2..=4 => "результата",
            _ => "результатов",
        }
    };
    format!("{count} {word}")
}

/// Split a result line into `(text, matched)` runs so the match can be
/// highlighted without a text-span API.
pub(super) fn highlight_runs(
    text: &str,
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
) -> Vec<(String, bool)> {
    let Some((start, end)) = project_search::find_match(text, query, case_sensitive, whole_word)
    else {
        return vec![(text.to_string(), false)];
    };

    let mut runs = Vec::new();
    if start > 0 {
        runs.push((text[..start].to_string(), false));
    }
    runs.push((text[start..end].to_string(), true));
    if end < text.len() {
        runs.push((text[end..].to_string(), false));
    }
    runs
}

pub(super) fn find_source_file(root: &Path, max_depth: usize) -> Option<PathBuf> {
    fn walk(dir: &Path, depth: usize, max_depth: usize, found: &mut Option<PathBuf>) {
        if depth > max_depth || found.is_some() {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            if found.is_some() {
                return;
            }
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();

            if name.starts_with('.')
                || matches!(name.as_ref(), "target" | "vendor" | "node_modules" | "dist")
            {
                continue;
            }

            if path.is_dir() {
                walk(&path, depth + 1, max_depth, found);
            } else if matches!(
                Language::from_path(&path),
                Language::Go
                    | Language::Php
                    | Language::Html
                    | Language::JavaScript
                    | Language::TypeScript
                    | Language::Tsx
                    | Language::Vue
                    | Language::Css
                    | Language::Markdown
            ) {
                *found = Some(path);
                return;
            }
        }
    }

    let mut found = None;
    walk(root, 0, max_depth, &mut found);
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use corvus_core::project_search::Hit;
    use std::{fs, path::PathBuf};

    fn temp_dir(tag: &str) -> PathBuf {
        super::super::tests::temp_dir(tag)
    }

    // Import only what the tests need: `use super::*` would also pull in the
    // GPUI `#[test]` macro and shadow the built-in attribute.

    #[test]
    fn atomic_write_replaces_existing_file() {
        let dir = temp_dir("replace");
        let path = dir.join("main.go");
        fs::write(&path, "old").unwrap();

        write_atomic(&path, "package main\n").unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "package main\n");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn atomic_write_creates_new_file_and_leaves_no_temp() {
        let dir = temp_dir("create");
        let path = dir.join("new.go");

        write_atomic(&path, "package new\n").unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "package new\n");
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name() != "new.go")
            .collect();
        assert!(leftovers.is_empty(), "temporary file was not cleaned up");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn splits_path_runs_for_highlighting() {
        let runs = path_runs("src/app.rs", &[4, 5, 6]);
        assert_eq!(
            runs,
            vec![
                ("src/".to_string(), false, false),
                ("app".to_string(), true, true),
                (".rs".to_string(), false, true),
            ]
        );
    }

    #[test]
    fn computes_incremental_insertion() {
        let change = change_between("abc", "abXc").expect("one change");
        assert_eq!(change.start_line, 0);
        assert_eq!(change.start_character, 2);
        assert_eq!(change.end_line, 0);
        assert_eq!(change.end_character, 2);
        assert_eq!(change.text, "X");
    }

    #[test]
    fn computes_incremental_deletion() {
        let change = change_between("abXc", "abc").expect("one change");
        assert_eq!(change.start_character, 2);
        assert_eq!(change.end_character, 3);
        assert_eq!(change.text, "");
    }

    #[test]
    fn computes_multiline_change_with_unicode() {
        let change = change_between("a\nβc", "a\nβд").expect("one change");
        assert_eq!(change.start_line, 1);
        assert_eq!(change.start_character, 1);
        assert_eq!(change.end_line, 1);
        assert_eq!(change.end_character, 2);
        assert_eq!(change.text, "д");
    }

    #[test]
    fn change_positions_use_utf16_units() {
        let change = change_between("a🎉b", "a🎉c").expect("one change");
        assert_eq!(change.start_character, 3);
        assert_eq!(change.end_character, 4);
        assert_eq!(change.text, "c");
    }

    #[test]
    fn identical_text_produces_no_change() {
        assert!(change_between("same", "same").is_none());
    }

    #[test]
    fn converts_utf16_positions_to_editor_chars() {
        let rope = Rope::from_str("a🎉b");
        let position = lsp_position_to_char(&rope, &lsp_types::Position::new(0, 3));
        assert_eq!(position.line, 0);
        assert_eq!(position.character, 2);
    }

    fn hit(path: &str, line: u32) -> Hit {
        Hit {
            path: path.to_string(),
            line,
            column: 1,
            text: String::new(),
        }
    }

    #[test]
    fn groups_hits_by_file_and_counts_headers_for_scrolling() {
        let results = vec![hit("src/a.rs", 1), hit("src/b.rs", 2), hit("src/a.rs", 3)];

        let groups = group_hits(&results);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, "src/a.rs");
        assert_eq!(groups[0].1, vec![0, 2]);
        assert_eq!(groups[1].1, vec![1]);

        // Children: header(a), hit0, hit2, header(b), hit1.
        assert_eq!(search_child_index(&results, 0), 1);
        assert_eq!(search_child_index(&results, 2), 2);
        assert_eq!(search_child_index(&results, 1), 4);
    }

    #[test]
    fn highlights_the_matched_run_case_insensitively() {
        let runs = highlight_runs("let Needle = 1;", "needle", false, false);
        assert_eq!(
            runs,
            vec![
                ("let ".to_string(), false),
                ("Needle".to_string(), true),
                (" = 1;".to_string(), false),
            ]
        );
        assert_eq!(
            highlight_runs("nothing here", "needle", false, false),
            vec![("nothing here".to_string(), false)]
        );
    }

    #[test]
    fn rejects_oversized_text_before_loading() {
        let dir = temp_dir("size");
        let small = dir.join("small.txt");
        let large = dir.join("large.txt");
        fs::write(&small, "hello").unwrap();
        fs::write(&large, "too large").unwrap();
        assert_eq!(read_file_text(&small, 8).unwrap(), "hello");
        let err = read_file_text(&large, 5).unwrap_err().to_string();
        assert!(err.contains("слишком большой"), "{err}");
        assert!(read_file_text(&dir, 8).is_err());
        let err = ensure_text_size("abcdef".into(), 4)
            .unwrap_err()
            .to_string();
        assert!(err.contains("слишком большой"), "{err}");
        assert!(ensure_text_size("abcd".into(), 4).is_ok());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn pluralises_result_counts() {
        for (count, expected) in [
            (0usize, "0 результатов"),
            (1, "1 результат"),
            (2, "2 результата"),
            (4, "4 результата"),
            (5, "5 результатов"),
            (11, "11 результатов"),
            (12, "12 результатов"),
            (14, "14 результатов"),
            (21, "21 результат"),
            (22, "22 результата"),
            (25, "25 результатов"),
            (101, "101 результат"),
            (111, "111 результатов"),
        ] {
            assert_eq!(results_label(count), expected);
        }
    }
}
