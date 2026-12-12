//! Map a core [`corvus_core::project::Language`] to a GPUI highlighter language.

use gpui_kit::component::highlighter::Language;

pub fn highlighter_for(language: corvus_core::project::Language) -> Language {
    match language {
        corvus_core::project::Language::Go => Language::Go,
        corvus_core::project::Language::Php => Language::Php,
        corvus_core::project::Language::Html => Language::Html,
        corvus_core::project::Language::JavaScript => Language::JavaScript,
        corvus_core::project::Language::Markdown => Language::Markdown,
        // `.env` files are KEY=value plus comments; the Bash grammar gets
        // assignments, strings and comments right.
        corvus_core::project::Language::DotEnv => Language::Bash,
        // Unknown files still get a reasonable fallback highlighter.
        corvus_core::project::Language::Other => Language::Plain,
    }
}

#[cfg(test)]
mod tests {
    use super::highlighter_for;
    use corvus_core::project::Language as ProjectLanguage;
    use gpui_kit::component::highlighter::Language;

    #[test]
    fn maps_supported_languages_to_highlighters() {
        assert_eq!(highlighter_for(ProjectLanguage::Go), Language::Go);
        assert_eq!(highlighter_for(ProjectLanguage::Php), Language::Php);
        assert_eq!(highlighter_for(ProjectLanguage::Html), Language::Html);
        assert_eq!(
            highlighter_for(ProjectLanguage::JavaScript),
            Language::JavaScript
        );
        assert_eq!(
            highlighter_for(ProjectLanguage::Markdown),
            Language::Markdown
        );
        assert_eq!(highlighter_for(ProjectLanguage::DotEnv), Language::Bash);
        assert_eq!(highlighter_for(ProjectLanguage::Other), Language::Plain);
    }
}
