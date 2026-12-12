//! Map a core [`corvus_core::project::Language`] to a GPUI highlighter language.

use gpui_kit::component::highlighter::Language;

pub fn highlighter_for(language: corvus_core::project::Language) -> Language {
    match language {
        corvus_core::project::Language::Go => Language::Go,
        corvus_core::project::Language::Php => Language::Php,
        // Unknown files still get a reasonable fallback highlighter.
        corvus_core::project::Language::Other => Language::Plain,
    }
}
