//! Map a core [`ide_core::project::Language`] to a GPUI highlighter language.

use gpui_kit::component::highlighter::Language;

pub fn highlighter_for(language: ide_core::project::Language) -> Language {
    match language {
        ide_core::project::Language::Go => Language::Go,
        ide_core::project::Language::Php => Language::Php,
        // Unknown files still get a reasonable fallback highlighter.
        ide_core::project::Language::Other => Language::Plain,
    }
}
