use gpui_kit::{
    component::highlighter::{HighlightTheme, ThemeStyle},
    rgb,
};
use std::sync::{Arc, LazyLock};

// GPUI exposes ThemeStyle through its theme file format.
fn token(hex: u32) -> Option<ThemeStyle> {
    Some(serde_json::from_value(serde_json::json!({"color": rgb(hex)})).expect("valid RGB token"))
}

pub fn islands_dark() -> Arc<HighlightTheme> {
    let mut theme = HighlightTheme::default_dark();
    let highlight = Arc::make_mut(&mut theme);
    highlight.name = "Islands Dark".into();
    let style = &mut highlight.style;
    style.editor_background = Some(rgb(0x191a1c).into());
    style.editor_gutter_background = style.editor_background;
    style.editor_foreground = Some(rgb(0xbcbec4).into());
    style.editor_active_line = Some(rgb(0x1f2024).into());
    style.editor_line_number = Some(rgb(0x4b5059).into());
    style.editor_active_line_number = Some(rgb(0xa1a3ab).into());
    let s = &mut style.syntax;
    *s = Default::default();
    s.keyword = token(0xcf8e6d);
    s.boolean = s.keyword;
    s.preproc = s.keyword;
    s.string_escape = s.keyword;
    s.function = token(0x56a8f5);
    s.title = s.function;
    s.link_text = s.function;
    s.link_uri = s.function;
    s.number = token(0x2aacb8);
    s.string = token(0x6aab73);
    s.comment = token(0x7a7e85);
    s.comment_doc = token(0x5f826b);
    s.property = token(0xc77dbb);
    // PHP variables and constants inherit PhpDarcula in Islands Dark.
    s.variable = token(0x9876aa);
    s.constant = s.variable;
    s.type_ = token(0xbcbec4);
    s.constructor = s.type_;
    s.operator = s.type_;
    s.punctuation = s.type_;
    s.attribute = token(0xb3ae60);
    s.tag = token(0xd5b778);
    theme
}

// OpenCode CLI, sandbox-indigo (dark).
pub mod cli {
    use super::*;
    pub const BG: u32 = 0x151618;
    pub const PANEL: u32 = 0x222325;
    pub const RAISED: u32 = 0x303133;
    pub const BORDER: u32 = 0x505154;
    pub const RESPONSE_HEADING: u32 = 0xffda59;
    pub const HEADING: u32 = 0xf6f6f7;
    pub const TEXT: u32 = 0xf4f4f5;
    pub const MUTED: u32 = 0xb4b4b8;
    pub const PRIMARY: u32 = 0xfac6a4;
    pub const ACCENT: u32 = 0xcba8ef;
    pub const SUCCESS: u32 = 0x88e58c;
    pub const ERROR: u32 = 0xff8675;
    pub const WARNING: u32 = 0xf3b474;

    pub static CODE: LazyLock<Arc<HighlightTheme>> = LazyLock::new(|| {
        let mut theme = HighlightTheme::default_dark();
        let highlight = Arc::make_mut(&mut theme);
        highlight.name = "sandbox-indigo".into();
        highlight.style.editor_background = Some(rgb(PANEL).into());
        highlight.style.editor_foreground = Some(rgb(TEXT).into());
        let s = &mut highlight.style.syntax;
        *s = Default::default();
        s.keyword = token(ACCENT);
        s.boolean = s.keyword;
        s.function = token(PRIMARY);
        s.variable = token(ERROR);
        s.property = s.variable;
        s.string = token(SUCCESS);
        s.number = token(0xf5a742);
        s.constant = s.number;
        s.type_ = token(0xe5c07b);
        s.constructor = s.type_;
        s.operator = token(0x56b6c2);
        s.punctuation = token(TEXT);
        s.comment = token(MUTED);
        s.tag = s.keyword;
        s.attribute = s.function;
        theme
    });
}

#[test]
fn editor_and_chat_keep_separate_syntax_colors() {
    let editor = islands_dark();
    for (theme, color) in [(&editor, 0xcf8e6d), (&*cli::CODE, cli::ACCENT)] {
        assert_eq!(
            theme.style.syntax.style("keyword").unwrap().color,
            Some(rgb(color).into())
        );
    }
}
