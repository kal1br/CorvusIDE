//! Byte offset ↔ LSP UTF-16 position conversion.
//!
//! tree-sitter reports byte offsets, while LSP positions use UTF-16 code
//! units. Cyrillic and emoji make byte columns and UTF-16 columns diverge, so
//! every conversion goes through [`LineIndex`].

use lsp_types::{Position, Range};
use std::cmp::Ordering;

#[derive(Clone, Debug, Default)]
pub struct LineIndex {
    /// Byte offset of the start of each line.
    starts: Vec<usize>,
}

impl LineIndex {
    pub fn new(text: &str) -> Self {
        let mut starts = vec![0];
        for (index, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                starts.push(index + 1);
            }
        }
        Self { starts }
    }

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    pub fn line_start_offset(&self, line: usize) -> usize {
        self.starts
            .get(line)
            .copied()
            .unwrap_or_else(|| self.starts.last().copied().unwrap_or(0))
    }

    /// End of line content, excluding `\r`/`\n`.
    pub fn line_end_offset(&self, text: &str, line: usize) -> usize {
        let start = self.line_start_offset(line);
        let end = self.starts.get(line + 1).copied().unwrap_or(text.len());
        let mut end = end.min(text.len());
        if end > start && text.as_bytes().get(end - 1) == Some(&b'\n') {
            end -= 1;
            if end > start && text.as_bytes().get(end - 1) == Some(&b'\r') {
                end -= 1;
            }
        }
        end
    }

    pub fn line_of_offset(&self, offset: usize) -> usize {
        let idx = self.starts.partition_point(|&start| start <= offset);
        idx.saturating_sub(1)
    }

    pub fn offset_to_position(&self, text: &str, offset: usize) -> Position {
        let offset = offset.min(text.len());
        let mut offset = offset;
        while offset > 0 && !text.is_char_boundary(offset) {
            offset -= 1;
        }
        let line = self.line_of_offset(offset);
        let start = self.line_start_offset(line);
        let column = text[start..offset].encode_utf16().count();
        Position::new(line as u32, column as u32)
    }

    pub fn position_to_offset(&self, text: &str, position: Position) -> usize {
        let line = position.line as usize;
        let start = match self.starts.get(line) {
            Some(start) => *start,
            None => return text.len(),
        };
        let end = self.line_end_offset(text, line);
        let target = position.character as usize;
        let mut units = 0usize;
        for (idx, ch) in text[start..end].char_indices() {
            if units >= target {
                return start + idx;
            }
            let next = units + ch.len_utf16();
            if next > target {
                // Position split a surrogate pair; clamp to the character start.
                return start + idx;
            }
            units = next;
        }
        end
    }

    pub fn range(&self, text: &str, start: usize, end: usize) -> Range {
        Range::new(
            self.offset_to_position(text, start),
            self.offset_to_position(text, end),
        )
    }

    pub fn full_range(&self, text: &str) -> Range {
        Range::new(
            Position::new(0, 0),
            self.offset_to_position(text, text.len()),
        )
    }
}

pub fn pos_cmp(a: Position, b: Position) -> Ordering {
    (a.line, a.character).cmp(&(b.line, b.character))
}

pub fn position_in_range(position: Position, range: Range) -> bool {
    pos_cmp(position, range.start) != Ordering::Less
        && pos_cmp(position, range.end) != Ordering::Greater
}

pub fn position_in_range_strict(position: Position, range: Range) -> bool {
    pos_cmp(position, range.start) != Ordering::Less
        && pos_cmp(position, range.end) == Ordering::Less
}

pub fn range_contains_range(outer: Range, inner: Range) -> bool {
    pos_cmp(inner.start, outer.start) != Ordering::Less
        && pos_cmp(inner.end, outer.end) != Ordering::Greater
}

pub fn ranges_overlap(a: Range, b: Range) -> bool {
    pos_cmp(a.start, b.end) != Ordering::Greater && pos_cmp(b.start, a.end) != Ordering::Greater
}

pub fn position_min(a: Position, b: Position) -> Position {
    if pos_cmp(a, b) == Ordering::Greater {
        b
    } else {
        a
    }
}

pub fn position_max(a: Position, b: Position) -> Position {
    if pos_cmp(a, b) == Ordering::Less {
        b
    } else {
        a
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_columns_for_cyrillic_and_emoji() {
        let text = "<?php\n// привет 😀\n$x = 'ёжик';\n";
        let index = LineIndex::new(text);
        let line2_start = index.line_start_offset(1);
        // "// " (3) + "привет" (6) + " " (1) = 10 UTF-16 units before emoji;
        // emoji is a surrogate pair (2 units).
        let emoji_byte = text.find('😀').unwrap();
        let pos = index.offset_to_position(text, emoji_byte);
        assert_eq!(pos, Position::new(1, 10));
        let after_emoji = emoji_byte + '😀'.len_utf8();
        let pos_after = index.offset_to_position(text, after_emoji);
        assert_eq!(pos_after, Position::new(1, 12));
        assert_eq!(index.position_to_offset(text, pos), emoji_byte);
        assert_eq!(index.position_to_offset(text, pos_after), after_emoji);
        // The Cyrillic line stays on line 2 with byte offsets != UTF-16 columns.
        let x = text.find("$x").unwrap();
        assert_eq!(index.offset_to_position(text, x), Position::new(2, 0));
        assert_eq!(index.position_to_offset(text, Position::new(2, 0)), x);
        let comment = text.find("привет").unwrap();
        assert_eq!(comment, line2_start + 3);
    }

    #[test]
    fn clamps_past_end_of_line() {
        let text = "abc\r\ndef";
        let index = LineIndex::new(text);
        assert_eq!(index.position_to_offset(text, Position::new(0, 99)), 3);
        assert_eq!(
            index.position_to_offset(text, Position::new(9, 0)),
            text.len()
        );
        assert_eq!(index.offset_to_position(text, 5), Position::new(1, 0));
    }
}
