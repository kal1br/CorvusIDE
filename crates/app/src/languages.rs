//! Additional Tree-sitter grammars outside GPUI Kit's built-in language set.
use gpui_kit::component::highlighter::{GrammarConfig, LanguageRegistry};

pub fn register() {
    let registry = LanguageRegistry::singleton();
    // GPUI Kit ships a GraphQL parser without capture rules, and only the
    // TypeScript-specific additions for TSX. Keep the bundled parsers.
    let Some(mut graph) = registry.language("graphql") else {
        return;
    };
    graph.highlights=r#"
        (comment) @comment
        (operation_type) @keyword
        ["type" "schema" "fragment" "on" "input" "interface" "enum" "scalar" "union" "extend" "implements"] @keyword
        (operation_definition (name) @function)
        (field (name) @property)
        (field_definition (name) @property)
        (argument (name) @attribute)
        (variable) @variable
        (named_type) @type
        (string_value) @string
        [(int_value) (float_value)] @number
        [(boolean_value) (null_value)] @constant
    "#.into();
    registry.register("graphql", &graph);
    let (Some(mut tsx), Some(typescript)) =
        (registry.language("tsx"), registry.language("typescript"))
    else {
        return;
    };
    tsx.highlights = format!(
        "{}\n{}",
        typescript.highlights,
        r#"
        (jsx_opening_element (identifier) @tag)
        (jsx_closing_element (identifier) @tag)
        (jsx_self_closing_element (identifier) @tag)
        (jsx_attribute (property_identifier) @attribute)
    "#
    )
    .into();
    registry.register("tsx", &tsx);

    for (name, parser, highlights) in [
        (
            "gitignore",
            tree_sitter_gitignore::LANGUAGE,
            tree_sitter_gitignore::HIGHLIGHTS_QUERY,
        ),
        (
            "gosum",
            tree_sitter_gosum_orchard::LANGUAGE,
            tree_sitter_gosum_orchard::HIGHLIGHTS_QUERY,
        ),
        (
            "ini",
            tree_sitter_ini::LANGUAGE,
            tree_sitter_ini::HIGHLIGHTS_QUERY,
        ),
        (
            "xml",
            tree_sitter_xml::LANGUAGE_XML,
            tree_sitter_xml::XML_HIGHLIGHT_QUERY,
        ),
        (
            "powershell",
            tree_sitter_powershell::LANGUAGE,
            tree_sitter_powershell::HIGHLIGHTS_QUERY,
        ),
        (
            "dockerfile",
            tree_sitter_dockerfile_orchard::LANGUAGE,
            tree_sitter_dockerfile_orchard::HIGHLIGHTS_QUERY,
        ),
        (
            "gomod",
            tree_sitter_gomod_orchard::LANGUAGE,
            tree_sitter_gomod_orchard::HIGHLIGHTS_QUERY,
        ),
    ] {
        registry.register(
            name,
            &GrammarConfig::new(name, parser.into(), vec![], highlights, "", ""),
        );
    }
}

pub fn caption(name: &str) -> String {
    match name {
        "text" => "Обычный текст".into(),
        "cpp" => "C++".into(),
        "csharp" => "C#".into(),
        "javascript" => "JavaScript".into(),
        "typescript" => "TypeScript".into(),
        "powershell" => "PowerShell".into(),
        "graphql" => "GraphQL".into(),
        "cmake" => "CMake".into(),
        "gomod" => "go.mod".into(),
        "gosum" => "go.sum".into(),
        "gitignore" => ".gitignore".into(),
        "make" => "Makefile".into(),
        "php" | "sql" | "xml" | "html" | "json" | "css" | "yaml" | "toml" | "ini" | "tsx"
        | "erb" | "ejs" => name.to_ascii_uppercase(),
        _ => {
            let mut name = name.to_owned();
            if let Some(first) = name.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            name
        }
    }
}

pub fn choices() -> Vec<gpui_kit::SharedString> {
    let mut names = LanguageRegistry::singleton().languages();
    names.retain(|name| !matches!(name.as_ref(), "markdown_inline" | "jsdoc"));
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use corvus_core::project::Language;
    use gpui_kit::component::{highlighter::SyntaxHighlighter, input::Rope};
    use std::path::Path;

    #[test]
    fn editor_grammars_parse_and_produce_colors() {
        super::register();
        let themes = [
            crate::palette::islands_dark(),
            gpui_kit::component::highlighter::HighlightTheme::default_light(),
        ];
        let mut missing = Vec::new();
        let names = super::choices();
        let mut tested = std::collections::HashSet::new();
        for (path, source) in [
            ("Cargo.lock", "version = 4\n[[package]]\nname = \"app\""),
            (
                "composer.lock",
                r#"{"packages": [{"name": "example/demo"}]}"#,
            ),
            ("pnpm-lock.yaml", "lockfileVersion: '9.0'"),
            ("yarn.lock", "__metadata:\n  version: 8"),
            ("Dockerfile.dev", "FROM alpine:3.20\nRUN echo ok\n"),
            (".gitignore", "# build output\n/target/\n*.log\n"),
            ("go.sum", "example.com/demo v1.2.3 h1:YWJjZA==\n"),
            ("go.mod", "module example.org/app\n\ngo 1.22\n"),
            (".editorconfig", "[*.rs]\nindent_size = 4\n"),
            ("build.ps1", "$x = 'hello'\nWrite-Output $x"),
            ("test.xml", "<project version=\"1\"/>"),
            ("main.c", "int main(void) { return 1; }"),
            ("main.zig", "const n: u32 = 42;"),
            ("query.graphql", "query Test { users { name } }"),
            ("app.ex", "defmodule Demo do\n  def hello, do: 1\nend"),
            (
                "example.proto",
                "syntax = \"proto3\";\nmessage Foo { string id = 1; }",
            ),
            ("readme.md", "# Title\n\n**Bold**"),
            ("input.diff", "@@ -1 +1 @@\n-old\n+new\n"),
            ("app.jsx", "const message = 'test';"),
            ("main.tsx", "const x = <div>Hello</div>"),
            ("main.css", "a { color: red; }"),
            ("test.scala", "object Test { val count = 2 }"),
            ("app.astro", "<p>Hello</p>"),
            ("app.svelte", "<p>Hello</p>"),
            ("app.erb", "<%= 42 %>"),
            ("app.ejs", "<%= 42 %>"),
            ("main.rs", "fn main() { let x = 1; }"),
            ("test.py", "def f(): return 42"),
            ("query.sql", "SELECT id FROM users WHERE id = 42;"),
            ("main.cpp", "int main() { return 1; }"),
            ("foo.cs", "class Test { int x = 2; }"),
            ("Test.java", "class Test { int x = 2; }"),
            ("Gemfile", "gem 'rails'"),
            ("main.kt", "fun main() { println(42) }"),
            ("app.swift", "let hello = \"Hello\""),
            ("main.lua", "local x = 42"),
            ("Makefile", "all:\n\techo \"hello\"\n"),
            ("CMakeLists.txt", "project(Example)\n"),
            ("run", "#!/usr/bin/env bash\necho 'test'"),
            ("main.go", "package main\nfunc main() {}"),
            ("index.php", "<?php echo 123;"),
            ("script.ts", "const x: number = 1;"),
            ("page.vue", "<template><p>Hello</p></template>"),
            (".env.local", "PORT=\"8080\""),
        ] {
            let lang = Language::from_source(Path::new(path), source).highlighter_name();
            tested.insert(lang);
            let mut parser = SyntaxHighlighter::new(lang);
            assert_eq!(parser.language().as_ref(), lang, "{path}");
            parser.update(None, &Rope::from(source), None);
            assert!(parser.tree().is_some(), "{path}");
            for theme in &themes {
                let styles = parser.styles(&(0..source.len()), &**theme);
                if !styles.iter().any(|(_, s)| s.color.is_some()) {
                    missing.push(format!("{path} in {}", theme.name));
                }
            }
        }
        assert!(missing.is_empty(), "Missing colors: {missing:?}");
        for name in names {
            assert!(
                name == "text" || tested.contains(name.as_ref()),
                "untested grammar {name}"
            );
        }
    }
}
