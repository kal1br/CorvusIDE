use crate::palette::cli;
use gpui_kit::base::StyledExt as _;
use gpui_kit::{
    base::text::{
        MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin, markdown_ast::Node,
    },
    *,
};
use std::sync::LazyLock;

pub(super) static LABELS: LazyLock<MarkdownExtensions> =
    LazyLock::new(|| MarkdownExtensions::default().plugin(SectionLabel));

struct SectionLabel;

fn is_label(before: &str, text: &str, after: &str) -> bool {
    let prefix = before.rsplit('\n').next().unwrap_or_default().trim();
    let rest = after.split('\n').next().unwrap_or_default().trim();
    matches!(prefix, "" | "-" | "*" | "+" | ">")
        && !text.contains('\n')
        && text.chars().count() <= 60
        && (rest.is_empty() || rest.starts_with(':') || text.ends_with(':'))
}

impl MarkdownPlugin for SectionLabel {
    fn name(&self) -> &str {
        "opencode-section-label"
    }

    fn parse(&self, node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let Node::Strong(strong) = node else {
            return None;
        };
        let [Node::Text(text)] = strong.children.as_slice() else {
            return None;
        };
        let pos = node.position()?;
        let source = cx.source();
        is_label(
            source.get(..pos.start.offset)?,
            &text.value,
            source.get(pos.end.offset..)?,
        )
        .then(|| MarkdownNode::new(self.name(), ()).text(text.value.clone()))
    }

    fn render(&self, node: &MarkdownNode, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .font_bold()
            .text_color(rgb(cli::RESPONSE_HEADING))
            .child(node.as_text().to_owned())
    }
}

// Plain replies can also use a short standalone title followed by "Label: body".
// Only add presentation markup to plain prose, never to code or Markdown.
pub(super) fn response_markdown(text: &str) -> String {
    if !text.contains(": ") || text.contains(['`', '~', '*', '_', '[', '<', '#', '\t']) {
        return text.to_owned();
    }
    let mut lines = text.split_inclusive('\n').peekable();
    let mut result = String::with_capacity(text.len());
    let mut paragraph_start = true;
    while let Some(line) = lines.next() {
        if let Some((label, body)) = plain_label(line) {
            result.push_str("**");
            result.push_str(label);
            result.push_str(":** ");
            result.push_str(body);
        } else if paragraph_start
            && short_title(line.trim_end())
            && lines.peek().is_some_and(|next| plain_label(next).is_some())
        {
            result.push_str("### ");
            result.push_str(line);
        } else {
            result.push_str(line);
        }
        paragraph_start = line.trim().is_empty();
    }
    result
}

fn short_title(value: &str) -> bool {
    value.starts_with(char::is_uppercase)
        && value.chars().count() <= 48
        && value
            .chars()
            .all(|c| c.is_alphabetic() || c == ' ' || c == '-')
}

fn plain_label(line: &str) -> Option<(&str, &str)> {
    let (label, body) = line.split_once(": ")?;
    short_title(label).then_some((label, body))
}

#[cfg(test)]
mod tests {
    use super::{is_label, response_markdown};

    #[test]
    fn section_and_label_leave_body_unchanged() {
        assert_eq!(
            response_markdown("Что сделано\nМеханизм: один общий экшен"),
            "### Что сделано\n**Механизм:** один общий экшен"
        );
        assert!(is_label("", "Что сделано", "\n**Механизм:** текст"));
        assert!(is_label("- ", "Механизм", ": текст"));
        assert!(is_label("", "Механизм:", " текст"));
        assert!(!is_label("Это ", "важно", "."));
        for source in [
            "```\nМеханизм: текст\n```",
            "    Механизм: текст",
            "**Механизм:** текст",
        ] {
            assert_eq!(response_markdown(source), source);
        }
    }
}
