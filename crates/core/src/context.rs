//! AI context assembly: open buffers, LSP symbols and project-search hits
//! packed into a deterministic, character-budgeted prompt block.
//!
//! This module is GUI-free and does not touch the language server or project
//! search itself. Callers collect [`Parts`] (possibly in the background) and
//! call [`render`]. Eviction order under budget pressure is fixed:
//! retrieval hits → other open buffers → symbols → the tail of the active
//! file. Truncation always happens on UTF-8 character boundaries.

use std::{collections::BTreeSet, ops::Range, path::Path};

/// Default total character budget for one assembled context block.
pub const DEFAULT_BUDGET_CHARS: usize = 12_000;
/// Environment override for [`configured_budget`].
pub const BUDGET_ENV: &str = "CORVUS_AI_CONTEXT_BUDGET";

/// Maximum characters taken from the active buffer (around the selection or
/// cursor when the file is larger).
pub const MAX_FILE_CHARS: usize = 6_000;
/// Maximum characters taken from each other open buffer.
pub const MAX_OTHER_FILE_CHARS: usize = 1_500;
/// Maximum number of non-active open buffers included.
pub const MAX_OPEN_FILES: usize = 8;
/// Maximum number of LSP symbols included.
pub const MAX_SYMBOLS: usize = 40;
/// Maximum number of retrieval hits included.
pub const MAX_RETRIEVAL_HITS: usize = 12;
/// Maximum characters kept from one retrieval line.
pub const MAX_RETRIEVAL_CHARS: usize = 300;
/// Maximum identifiers extracted for retrieval/symbol queries.
pub const MAX_KEYWORDS: usize = 6;

const TRUNCATION_MARKER: &str = "\n… (усечено)";
const BINARY_PREFIX: usize = 8 * 1024;

/// Whether a file name is excluded from AI context and attachments.
pub fn sensitive(path: &Path) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    name == ".env"
        || name.starts_with(".env.")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || matches!(
            name.as_str(),
            "id_rsa" | "id_ed25519" | "credentials.json" | "auth.json"
        )
}

/// Total budget from `CORVUS_AI_CONTEXT_BUDGET`, falling back to
/// [`DEFAULT_BUDGET_CHARS`] when unset or invalid.
pub fn configured_budget() -> usize {
    std::env::var(BUDGET_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_BUDGET_CHARS)
}

/// Read a regular text file with size and binary checks.
///
/// Oversized, binary (NUL byte in the prefix), unreadable and non-UTF-8 files
/// are skipped instead of producing broken prompt text.
pub fn read_text(path: &Path, max_bytes: u64) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > max_bytes {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.iter().take(BINARY_PREFIX).any(|byte| *byte == 0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// One open editor buffer as seen by the context collector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenFile {
    /// Project-relative path with `/` separators (or a display path).
    pub path: String,
    /// Current editor text, including unsaved changes.
    pub text: String,
    /// `true` when the buffer matches the file on disk.
    pub saved: bool,
    /// Byte range to keep in view when the buffer is truncated (selection or
    /// cursor). Only used for the active buffer.
    pub focus: Option<Range<usize>>,
}

/// One LSP symbol with a 1-based line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub kind: String,
    pub path: String,
    pub line: u32,
}

/// One literal project-search hit with a 1-based line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retrieval {
    pub path: String,
    pub line: u32,
    pub text: String,
}

/// Everything collected before rendering.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parts {
    pub active: Option<OpenFile>,
    pub others: Vec<OpenFile>,
    pub document_symbols: Vec<Symbol>,
    pub workspace_symbols: Vec<Symbol>,
    pub retrieval: Vec<Retrieval>,
}

/// Extract identifier-like keywords from selection, instruction and active
/// text (in that order), filtering short tokens, stopwords and prose in
/// Cyrillic. The result is deduplicated case-insensitively and deterministic.
pub fn extract_keywords(instruction: &str, selection: &str, active: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut keywords = Vec::new();
    for source in [selection, instruction, active] {
        for token in identifiers(source) {
            if token.chars().count() < 3 {
                continue;
            }
            if !token.chars().any(|ch| ch.is_ascii_alphabetic()) {
                continue;
            }
            if token.chars().all(|ch| ch.is_ascii_digit()) {
                continue;
            }
            let lower = token.to_ascii_lowercase();
            if STOPWORDS.contains(&lower.as_str()) {
                continue;
            }
            if seen.insert(lower) {
                keywords.push(token.to_string());
                if keywords.len() >= MAX_KEYWORDS {
                    return keywords;
                }
            }
        }
    }
    keywords
}

fn identifiers(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .filter(|token| {
            token
                .chars()
                .next()
                .is_some_and(|ch| ch.is_alphabetic() || ch == '_')
        })
}

const STOPWORDS: &[&str] = &[
    "and",
    "array",
    "async",
    "await",
    "bool",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "crate",
    "create",
    "default",
    "delete",
    "echo",
    "else",
    "elseif",
    "enum",
    "export",
    "extends",
    "extern",
    "false",
    "final",
    "float",
    "for",
    "foreach",
    "from",
    "func",
    "function",
    "get",
    "if",
    "impl",
    "implements",
    "import",
    "include",
    "insert",
    "int",
    "interface",
    "into",
    "let",
    "list",
    "map",
    "match",
    "mod",
    "module",
    "mut",
    "namespace",
    "new",
    "nil",
    "none",
    "null",
    "package",
    "print",
    "private",
    "protected",
    "pub",
    "public",
    "query",
    "require",
    "return",
    "select",
    "self",
    "static",
    "string",
    "struct",
    "super",
    "switch",
    "table",
    "the",
    "this",
    "trait",
    "true",
    "type",
    "update",
    "use",
    "val",
    "var",
    "void",
    "where",
    "with",
];

/// Rank retrieval hits: active file first, then other open files, then the
/// remaining files by path and line. Duplicates (`path`, `line`) and sensitive
/// paths are removed.
pub fn rank_retrieval(
    hits: Vec<Retrieval>,
    active: Option<&str>,
    open: &[String],
) -> Vec<Retrieval> {
    let open: BTreeSet<&str> = open.iter().map(String::as_str).collect();
    let mut seen = BTreeSet::new();
    let mut ranked: Vec<(u8, String, u32, usize, Retrieval)> = Vec::new();
    for (index, hit) in hits.into_iter().enumerate() {
        if hit.path.trim().is_empty() || sensitive(Path::new(&hit.path)) {
            continue;
        }
        if !seen.insert((hit.path.clone(), hit.line)) {
            continue;
        }
        let group = if active == Some(hit.path.as_str()) {
            0
        } else if open.contains(hit.path.as_str()) {
            1
        } else {
            2
        };
        ranked.push((group, hit.path.clone(), hit.line, index, hit));
    }
    ranked.sort_by(|a, b| (a.0, a.1.as_str(), a.2, a.3).cmp(&(b.0, b.1.as_str(), b.2, b.3)));
    ranked.into_iter().map(|entry| entry.4).collect()
}

/// Map an LSP `SymbolKind` number to a short readable label.
pub fn symbol_kind_name(kind: u64) -> &'static str {
    match kind {
        1 => "File",
        2 => "Module",
        3 => "Namespace",
        4 => "Package",
        5 => "Class",
        6 => "Method",
        7 => "Property",
        8 => "Field",
        9 => "Constructor",
        10 => "Enum",
        11 => "Interface",
        12 => "Function",
        13 => "Variable",
        14 => "Constant",
        15 => "String",
        16 => "Number",
        17 => "Boolean",
        18 => "Array",
        19 => "Object",
        20 => "Key",
        21 => "Null",
        22 => "EnumMember",
        23 => "Struct",
        24 => "Event",
        25 => "Operator",
        26 => "TypeParameter",
        _ => "Symbol",
    }
}

/// Render the collected parts into a single prompt block bounded by `budget`
/// characters (not bytes).
pub fn render(parts: &Parts, budget: usize) -> String {
    if budget == 0 {
        return String::new();
    }

    let active_item = parts
        .active
        .as_ref()
        .filter(|file| !sensitive(Path::new(&file.path)))
        .map(|file| render_file(file, MAX_FILE_CHARS.min(budget), true));

    let mut others_seen = BTreeSet::new();
    if let Some(active) = &parts.active {
        others_seen.insert(active.path.clone());
    }
    let mut other_items = Vec::new();
    let mut others_omitted = 0usize;
    for file in &parts.others {
        if sensitive(Path::new(&file.path)) || !others_seen.insert(file.path.clone()) {
            continue;
        }
        if other_items.len() >= MAX_OPEN_FILES {
            others_omitted += 1;
            continue;
        }
        other_items.push(render_file(file, MAX_OTHER_FILE_CHARS, false));
    }

    let mut symbols: Vec<Symbol> = parts
        .document_symbols
        .iter()
        .chain(parts.workspace_symbols.iter())
        .filter(|symbol| !symbol.name.trim().is_empty() && !sensitive(Path::new(&symbol.path)))
        .cloned()
        .collect();
    symbols.sort_by(|a, b| {
        (a.path.as_str(), a.line, a.name.as_str(), a.kind.as_str()).cmp(&(
            b.path.as_str(),
            b.line,
            b.name.as_str(),
            b.kind.as_str(),
        ))
    });
    symbols.dedup_by(|a, b| a.path == b.path && a.line == b.line && a.name == b.name);
    let symbols_omitted = symbols.len().saturating_sub(MAX_SYMBOLS);
    symbols.truncate(MAX_SYMBOLS);
    let symbol_items: Vec<String> = symbols
        .iter()
        .map(|symbol| {
            if symbol.kind.is_empty() {
                format!("- {}:{} {}", symbol.path, symbol.line, symbol.name)
            } else {
                format!(
                    "- {}:{} {} ({})",
                    symbol.path, symbol.line, symbol.name, symbol.kind
                )
            }
        })
        .collect();

    let active_path = parts.active.as_ref().map(|file| file.path.as_str());
    let open_paths: Vec<String> = parts.others.iter().map(|file| file.path.clone()).collect();
    let ranked = rank_retrieval(parts.retrieval.clone(), active_path, &open_paths);
    let retrieval_omitted = ranked.len().saturating_sub(MAX_RETRIEVAL_HITS);
    let retrieval_items: Vec<String> = ranked
        .into_iter()
        .take(MAX_RETRIEVAL_HITS)
        .map(|hit| {
            let text =
                truncate_with_marker(&hit.text.replace(['\n', '\r'], " "), MAX_RETRIEVAL_CHARS);
            format!("- {}:{}: {}", hit.path, hit.line, text)
        })
        .collect();

    let mut sections = [
        Section {
            title: "Активный файл",
            items: active_item.into_iter().collect(),
            omitted: 0,
        },
        Section {
            title: "Другие открытые буферы",
            items: other_items,
            omitted: others_omitted,
        },
        Section {
            title: "Символы LSP",
            items: symbol_items,
            omitted: symbols_omitted,
        },
        Section {
            title: "Поиск по проекту (ripgrep)",
            items: retrieval_items,
            omitted: retrieval_omitted,
        },
    ];

    loop {
        let text = assemble(&sections);
        if text.chars().count() <= budget {
            return text;
        }
        // Eviction order: retrieval → other buffers → symbols → active tail.
        let mut evicted = false;
        for index in [3usize, 1, 2] {
            if !sections[index].items.is_empty() {
                sections[index].items.pop();
                sections[index].omitted += 1;
                evicted = true;
                break;
            }
        }
        if evicted {
            continue;
        }
        // Only the active section is left: trim its tail (UTF-8 safe).
        if sections[0].items.is_empty() {
            return take_chars(&text, budget);
        }
        let current = assemble(&sections);
        let excess = current.chars().count().saturating_sub(budget);
        let active_len = sections[0].items[0].chars().count();
        let target = active_len.saturating_sub(excess);
        sections[0].items[0] = truncate_with_marker(&sections[0].items[0], target);
        let trimmed = assemble(&sections);
        if trimmed.chars().count() <= budget {
            return trimmed;
        }
        return take_chars(&trimmed, budget);
    }
}

struct Section {
    title: &'static str,
    items: Vec<String>,
    omitted: usize,
}

fn assemble(sections: &[Section]) -> String {
    let mut out = String::new();
    for section in sections {
        if section.items.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("## ");
        out.push_str(section.title);
        out.push('\n');
        for item in &section.items {
            out.push_str(item);
            if !item.ends_with('\n') {
                out.push('\n');
            }
        }
        if section.omitted > 0 {
            out.push_str(&format!(
                "… ещё {} пропущено (лимит/бюджет)\n",
                section.omitted
            ));
        }
    }
    out
}

fn render_file(file: &OpenFile, max_chars: usize, allow_focus: bool) -> String {
    let (fragment, start, end, truncated) = if allow_focus {
        fragment_around(&file.text, file.focus.clone(), max_chars)
    } else {
        let (fragment, truncated) = truncate_prefix(&file.text, max_chars);
        let lines = fragment.lines().count().max(1) as u32;
        (fragment, 1, lines, truncated)
    };
    let state = if file.saved {
        "сохранён"
    } else {
        "не сохранён"
    };
    let range = if truncated {
        format!("{}:{start}-{end} · фрагмент", file.path)
    } else {
        format!("{}:{start}-{end}", file.path)
    };
    let mut out = format!("<<< {range} · {state} >>>\n{fragment}");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!(">>> {}\n", file.path));
    out
}

fn fragment_around(
    text: &str,
    focus: Option<Range<usize>>,
    max_chars: usize,
) -> (String, u32, u32, bool) {
    let chars: Vec<char> = text.chars().collect();
    let total = chars.len();
    let total_lines = line_at(&chars, total);
    if max_chars == 0 {
        return (String::new(), 1, 1, total > 0);
    }
    if total <= max_chars {
        return (text.to_string(), 1, total_lines, false);
    }

    let len = text.len();
    let (focus_start, focus_end) = match focus {
        Some(range) => {
            let start = floor_boundary(text, range.start.min(len));
            let end = ceil_boundary(text, range.end.min(len)).max(start);
            (start, end)
        }
        None => (0, 0),
    };
    let focus_start_chars = text[..focus_start].chars().count();
    let focus_end_chars = text[..focus_end].chars().count();
    let span = focus_end_chars.saturating_sub(focus_start_chars);

    let (start, end) = if span >= max_chars {
        (
            focus_start_chars,
            (focus_start_chars + max_chars).min(total),
        )
    } else {
        let extra = max_chars - span;
        let before = extra / 2;
        let after = extra - before;
        let mut start = focus_start_chars.saturating_sub(before);
        let mut end = (focus_end_chars + after).min(total);
        if end - start < max_chars {
            if start == 0 {
                end = max_chars.min(total);
            } else if end == total {
                start = total.saturating_sub(max_chars);
            }
        }
        (start, end)
    };

    let fragment: String = chars[start..end].iter().collect();
    let truncated = start > 0 || end < total;
    (
        fragment,
        line_at(&chars, start),
        line_at(&chars, end).max(line_at(&chars, start)),
        truncated,
    )
}

fn line_at(chars: &[char], index: usize) -> u32 {
    chars[..index.min(chars.len())]
        .iter()
        .filter(|ch| **ch == '\n')
        .count() as u32
        + 1
}

fn truncate_prefix(text: &str, max_chars: usize) -> (String, bool) {
    if text.chars().count() <= max_chars {
        return (text.to_string(), false);
    }
    (truncate_with_marker(text, max_chars), true)
}

fn truncate_with_marker(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let marker_chars = TRUNCATION_MARKER.chars().count();
    if max_chars <= marker_chars {
        return take_chars(text, max_chars);
    }
    let mut output = take_chars(text, max_chars - marker_chars);
    output.push_str(TRUNCATION_MARKER);
    output
}

fn take_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn floor_boundary(text: &str, mut index: usize) -> usize {
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_boundary(text: &str, mut index: usize) -> usize {
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn open(path: &str, text: &str, saved: bool) -> OpenFile {
        OpenFile {
            path: path.into(),
            text: text.into(),
            saved,
            focus: None,
        }
    }

    fn symbol(path: &str, line: u32, name: &str) -> Symbol {
        Symbol {
            name: name.into(),
            kind: "Function".into(),
            path: path.into(),
            line,
        }
    }

    fn hit(path: &str, line: u32, text: &str) -> Retrieval {
        Retrieval {
            path: path.into(),
            line,
            text: text.into(),
        }
    }

    #[test]
    fn empty_parts_render_empty() {
        assert_eq!(render(&Parts::default(), 12_000), "");
        assert_eq!(render(&Parts::default(), 0), "");
    }

    #[test]
    fn render_is_deterministic_and_marks_unsaved_buffers() {
        let parts = Parts {
            active: Some(OpenFile {
                path: "src/main.go".into(),
                text: "package main\n".into(),
                saved: false,
                focus: Some(0..0),
            }),
            others: vec![open("src/other.go", "package other\n", true)],
            document_symbols: vec![symbol("src/main.go", 3, "main")],
            workspace_symbols: vec![],
            retrieval: vec![hit("src/main.go", 3, "func main()")],
        };
        let first = render(&parts, 12_000);
        let second = render(&parts, 12_000);
        assert_eq!(first, second);
        assert!(first.contains("src/main.go:1-2"));
        assert!(first.contains("не сохранён"));
        assert!(first.contains("сохранён"));
        assert!(first.contains("src/main.go:3 main (Function)"));
        assert!(first.contains("- src/main.go:3: func main()"));
    }

    #[test]
    fn budget_evicts_lowest_priority_sections_first() {
        let parts = Parts {
            active: Some(open("a.go", "const Active = true;\n", true)),
            others: vec![open("b.go", "const Other = true;\n", true)],
            document_symbols: vec![symbol("b.go", 1, "Other")],
            workspace_symbols: vec![],
            retrieval: vec![hit("c.go", 1, "const Found = true;")],
        };
        let full = render(&parts, 12_000);
        assert!(full.contains("## Активный файл"));
        assert!(full.contains("## Другие открытые буферы"));
        assert!(full.contains("## Символы LSP"));
        assert!(full.contains("## Поиск по проекту"));

        // Enough for everything except retrieval.
        let no_retrieval_parts = Parts {
            retrieval: vec![],
            ..parts.clone()
        };
        let no_retrieval_budget = render(&no_retrieval_parts, 12_000).chars().count();
        let no_retrieval = render(&parts, no_retrieval_budget);
        assert!(no_retrieval.contains("## Активный файл"));
        assert!(no_retrieval.contains("## Другие открытые буферы"));
        assert!(no_retrieval.contains("## Символы LSP"));
        assert!(!no_retrieval.contains("## Поиск по проекту"));

        // Tighter: other buffers go before symbols.
        let active_and_symbols = Parts {
            others: vec![],
            retrieval: vec![],
            ..parts.clone()
        };
        let symbols_budget = render(&active_and_symbols, 12_000).chars().count();
        let only_symbols = render(&parts, symbols_budget);
        assert!(only_symbols.contains("## Активный файл"));
        assert!(only_symbols.contains("## Символы LSP"));

        // Tiny budget still keeps the active prefix and stays within budget.
        let tiny = render(&parts, 45);
        assert!(tiny.chars().count() <= 45);
        assert!(tiny.contains("Активный") || tiny.contains("Active"));
    }

    #[test]
    fn truncation_never_splits_utf8_and_respects_budget() {
        let text = "привет 🎉 мир ".repeat(200);
        let parts = Parts {
            active: Some(OpenFile {
                path: "src/uni.rs".into(),
                text: text.clone(),
                saved: true,
                focus: Some(0..0),
            }),
            ..Default::default()
        };
        for budget in [1, 5, 20, 80, 500, 3_000] {
            let rendered = render(&parts, budget);
            assert!(rendered.chars().count() <= budget, "budget {budget}");
            assert!(std::str::from_utf8(rendered.as_bytes()).is_ok());
        }
    }

    #[test]
    fn sensitive_files_are_excluded_everywhere() {
        let parts = Parts {
            active: Some(open(".env", "SECRET=1\n", true)),
            others: vec![
                open("id_rsa", "key\n", true),
                open("src/app.go", "package app\n", true),
            ],
            document_symbols: vec![symbol(".env", 1, "SECRET"), symbol("src/app.go", 1, "app")],
            workspace_symbols: vec![],
            retrieval: vec![
                hit(".env", 1, "SECRET=1"),
                hit("src/app.go", 1, "package app"),
            ],
        };
        let rendered = render(&parts, 12_000);
        assert!(!rendered.contains("SECRET=1"));
        assert!(!rendered.contains("SECRET ("));
        assert!(!rendered.contains("id_rsa"));
        assert!(rendered.contains("src/app.go"));
    }

    #[test]
    fn duplicate_buffers_symbols_and_hits_are_removed() {
        let parts = Parts {
            active: None,
            others: vec![
                open("src/a.go", "one\n", true),
                open("src/a.go", "duplicate\n", true),
            ],
            document_symbols: vec![symbol("src/a.go", 1, "A"), symbol("src/a.go", 1, "A")],
            workspace_symbols: vec![symbol("src/a.go", 1, "A")],
            retrieval: vec![
                hit("src/a.go", 1, "one"),
                hit("src/a.go", 1, "one again"),
                hit("src/a.go", 2, "two"),
            ],
        };
        let rendered = render(&parts, 12_000);
        assert_eq!(rendered.matches("<<< src/a.go").count(), 1);
        assert_eq!(rendered.matches("src/a.go:1 A (Function)").count(), 1);
        assert_eq!(rendered.matches("- src/a.go:1:").count(), 1);
        assert_eq!(rendered.matches("- src/a.go:2:").count(), 1);
    }

    #[test]
    fn retrieval_ranks_active_then_open_then_path_and_line() {
        let hits = vec![
            hit("z.go", 2, "z"),
            hit("other.go", 9, "other"),
            hit("m.go", 5, "m5"),
            hit("active.go", 8, "active"),
            hit("m.go", 1, "m1"),
            hit("m.go", 1, "duplicate"),
            hit(".env", 1, "secret"),
        ];
        let ranked = rank_retrieval(hits, Some("active.go"), &["other.go".into(), "m.go".into()]);
        let order: Vec<_> = ranked
            .iter()
            .map(|hit| (hit.path.as_str(), hit.line))
            .collect();
        assert_eq!(
            order,
            [
                ("active.go", 8),
                ("m.go", 1),
                ("m.go", 5),
                ("other.go", 9),
                ("z.go", 2),
            ]
        );
        assert_eq!(ranked[1].text, "m1");
    }

    #[test]
    fn active_fragment_is_centered_on_focus() {
        let text: String = (0..1_000).map(|i| format!("line {i}\n")).collect();
        let focus_start = text.find("line 950\n").unwrap();
        let focus_end = focus_start + "line 950".len();
        let parts = Parts {
            active: Some(OpenFile {
                path: "big.go".into(),
                text,
                saved: true,
                focus: Some(focus_start..focus_end),
            }),
            ..Default::default()
        };
        let rendered = render(&parts, 12_000);
        assert!(rendered.contains("line 950"));
        assert!(rendered.contains("фрагмент"));
        assert!(!rendered.contains("line 0\n"));
    }

    #[test]
    fn keywords_skip_stopwords_cyrillic_and_duplicates() {
        let keywords = extract_keywords(
            "Переименуй HandleRequest и вызови handleRequest в функции func main",
            "func (s *Service) HandleRequest() {}",
            "package main\nfunc helper() {}",
        );
        assert_eq!(keywords, ["Service", "HandleRequest", "main", "helper"]);
        assert!(extract_keywords("сделай что-нибудь", "", "").is_empty());
    }

    #[test]
    fn read_text_rejects_binary_invalid_and_large_files() {
        let dir = std::env::temp_dir().join(format!(
            "corvus-context-read-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("good.go"), "package main\n").unwrap();
        fs::write(dir.join("binary.dat"), b"a\0b").unwrap();
        fs::write(dir.join("invalid.txt"), [0xff, 0xfe, 0xfd]).unwrap();
        fs::write(dir.join("large.txt"), "x".repeat(64)).unwrap();

        assert_eq!(
            read_text(&dir.join("good.go"), 100).as_deref(),
            Some("package main\n")
        );
        assert!(read_text(&dir.join("binary.dat"), 100).is_none());
        assert!(read_text(&dir.join("invalid.txt"), 100).is_none());
        assert!(read_text(&dir.join("large.txt"), 10).is_none());
        assert!(read_text(&dir.join("missing.go"), 100).is_none());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn huge_invalid_and_out_of_range_focus_do_not_panic() {
        let huge = "😀".repeat(50_000);
        let parts = Parts {
            active: Some(OpenFile {
                path: "huge.rs".into(),
                text: huge,
                saved: true,
                focus: Some(usize::MAX / 2..usize::MAX),
            }),
            others: vec![open("big.txt", &"я".repeat(100_000), true)],
            ..Default::default()
        };
        let rendered = render(&parts, 2_000);
        assert!(rendered.chars().count() <= 2_000);
        assert!(rendered.contains("huge.rs"));
    }

    #[test]
    fn sensitive_names_match_opencode_rules() {
        for file in [
            ".env",
            ".env.local",
            "a/id_rsa",
            "a/my.PEM",
            "auth.json",
            ".ENV",
        ] {
            assert!(sensitive(Path::new(file)), "{file}");
        }
        assert!(!sensitive(Path::new("src/main.go")));
    }
}
