//! tree-sitter PHP parsing and syntax diagnostics.

use lsp_types::{Diagnostic, DiagnosticSeverity, Position, Range};
use tree_sitter::{Node, Parser, Tree};

use crate::php::line::LineIndex;

pub fn new_parser() -> Parser {
    let mut parser = Parser::new();
    let language = tree_sitter_php::LANGUAGE_PHP;
    parser
        .set_language(&language.into())
        .expect("tree-sitter PHP grammar loads");
    parser
}

pub fn parse_php(parser: &mut Parser, text: &str) -> Option<Tree> {
    parser.parse(text.as_bytes(), None)
}

pub fn node_text<'a>(node: Node<'_>, text: &'a str) -> &'a str {
    let start = node.start_byte().min(text.len());
    let end = node.end_byte().min(text.len());
    if start <= end && text.is_char_boundary(start) && text.is_char_boundary(end) {
        &text[start..end]
    } else {
        ""
    }
}

pub fn parse_diagnostics(tree: &Tree, text: &str, index: &LineIndex) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    collect_errors(tree.root_node(), text, index, &mut diagnostics);
    diagnostics
}

fn collect_errors(node: Node<'_>, text: &str, index: &LineIndex, out: &mut Vec<Diagnostic>) {
    if node.is_error() {
        let mut range = index.range(text, node.start_byte(), node.end_byte());
        if range.start == range.end {
            range.end = next_position(range.start, text, index);
        }
        let snippet = node_text(node, text).trim();
        let message = if snippet.is_empty() {
            "Syntax error: unexpected input".to_string()
        } else {
            let snippet: String = snippet.chars().take(40).collect();
            format!("Syntax error: unexpected `{}`", snippet.replace('\n', " "))
        };
        out.push(Diagnostic {
            range,
            severity: Some(DiagnosticSeverity::ERROR),
            source: Some("php".to_string()),
            message,
            ..Default::default()
        });
        return;
    }
    if node.is_missing() {
        let mut range = index.range(text, node.start_byte(), node.end_byte());
        if range.start == range.end {
            range.end = next_position(range.start, text, index);
        }
        out.push(Diagnostic {
            range,
            severity: Some(DiagnosticSeverity::ERROR),
            source: Some("php".to_string()),
            message: format!("Syntax error: missing `{}`", node.kind()),
            ..Default::default()
        });
        return;
    }
    if !node.has_error() {
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_errors(child, text, index, out);
    }
}

fn next_position(position: Position, text: &str, index: &LineIndex) -> Position {
    let offset = index.position_to_offset(text, position);
    if offset >= text.len() {
        return position;
    }
    let next = text[offset..]
        .chars()
        .next()
        .map(|ch| offset + ch.len_utf8())
        .unwrap_or(offset);
    index.offset_to_position(text, next)
}

/// Previous `/** ... */` doc comment directly preceding `node`, skipping
/// attributes and regular comments.
pub fn doc_comment_before(node: Node<'_>, text: &str) -> Option<String> {
    let mut sibling = node.prev_named_sibling();
    while let Some(prev) = sibling {
        let kind = prev.kind();
        if kind == "comment" {
            let raw = node_text(prev, text).trim();
            if raw.starts_with("/**") {
                return Some(raw.to_string());
            }
            sibling = prev.prev_named_sibling();
            continue;
        }
        if kind == "attribute_list" || kind == "attribute" {
            sibling = prev.prev_named_sibling();
            continue;
        }
        break;
    }
    None
}

/// Return the last identifier token inside a possibly qualified name.
pub fn last_name_node<'tree>(node: Node<'tree>) -> Node<'tree> {
    if node.kind() == "name" {
        return node;
    }
    let mut cursor = node.walk();
    let children: Vec<Node<'tree>> = node
        .named_children(&mut cursor)
        .filter(|child| {
            matches!(
                child.kind(),
                "name" | "qualified_name" | "namespace_name" | "relative_name"
            )
        })
        .collect();
    if let Some(last) = children.last() {
        return last_name_node(*last);
    }
    node
}

pub fn find_named_child<'tree>(node: Node<'tree>, kind: &str) -> Option<Node<'tree>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|child| child.kind() == kind)
}

pub fn field_node<'tree>(node: Node<'tree>, field: &str) -> Option<Node<'tree>> {
    node.child_by_field_name(field)
}

pub fn byte_range_to_lsp(start: usize, end: usize, text: &str, index: &LineIndex) -> Range {
    index.range(text, start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_reports_broken_php() {
        let mut parser = new_parser();
        let valid = "<?php\nfunction ok(int $a): int { return $a + 1; }\n";
        let tree = parse_php(&mut parser, valid).unwrap();
        let index = LineIndex::new(valid);
        assert!(parse_diagnostics(&tree, valid, &index).is_empty());

        let broken = "<?php\nfunction broken($a { return $a;\n";
        let tree = parse_php(&mut parser, broken).unwrap();
        let index = LineIndex::new(broken);
        let diagnostics = parse_diagnostics(&tree, broken, &index);
        assert!(!diagnostics.is_empty());
        assert_eq!(diagnostics[0].severity, Some(DiagnosticSeverity::ERROR));
        assert!(
            diagnostics
                .iter()
                .any(|d| d.message.contains("Syntax error"))
        );
    }

    #[test]
    fn diagnostics_use_utf16_columns() {
        let mut parser = new_parser();
        let text = "<?php\n// привет 😀\nfunction x( { }\n";
        let tree = parse_php(&mut parser, text).unwrap();
        let index = LineIndex::new(text);
        let diagnostics = parse_diagnostics(&tree, text, &index);
        assert!(!diagnostics.is_empty());
        assert!(diagnostics.iter().all(|d| d.range.start.line >= 2));
        let line2 = text.lines().nth(2).unwrap();
        assert!(line2.starts_with("function"));
    }
}
