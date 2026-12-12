//! Smoke test the LSP client against a real language server.
//!
//! ```bash
//! cargo run -p corvus-core --example lsp_smoke -- examples/sample-go examples/sample-go/main.go
//! ```

use std::{env, path::PathBuf, thread, time::Duration};

use corvus_core::{
    lsp::{LspClient, TextChange},
    project::{self, Language},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(
        env::args()
            .nth(1)
            .unwrap_or_else(|| "examples/sample-go".to_string()),
    );
    let file = PathBuf::from(
        env::args()
            .nth(2)
            .unwrap_or_else(|| "examples/sample-go/main.go".to_string()),
    );

    let root = std::fs::canonicalize(&root)?;
    let file = std::fs::canonicalize(&file)?;
    let language = Language::from_path(&file);
    let spec = project::server_for(language)
        .ok_or_else(|| format!("no language server installed for {language:?}"))?;

    println!("language: {language:?}");
    println!("server:   {} {:?}", spec.command, spec.args);

    let client = LspClient::spawn(&spec.command, &spec.args, &root)?;
    let capabilities = client.initialize(&root)?;
    println!(
        "initialize ok (capabilities present: {})",
        capabilities.get("capabilities").is_some()
    );
    println!("sync kind: {:?}", client.sync_kind());

    let text = std::fs::read_to_string(&file)?;
    let uri = url::Url::from_file_path(&file)
        .map_err(|_| "could not build file URI")?
        .to_string();
    client.did_open(&uri, &spec.language_id, &text)?;

    // Give the server time to publish diagnostics.
    let mut seen = 0;
    for _ in 0..100 {
        thread::sleep(Duration::from_millis(50));
        let diagnostics = client.diagnostics(&uri);
        if !diagnostics.is_empty() {
            seen = diagnostics.len();
            println!("diagnostics: {diagnostics:?}");
            break;
        }
    }
    if seen == 0 {
        println!("diagnostics: none yet (ok for a clean file)");
    }

    // `msg := Greet("world")` in the sample: line 5 (0-based), inside `Greet`.
    let hover = client.hover(&uri, 5, 11)?;
    println!("hover: {}", truncate(&hover.to_string()));

    let definition = client.definition(&uri, 5, 11)?;
    println!("definition: {}", truncate(&definition.to_string()));

    let completion = client.completion(&uri, 5, 11)?;
    let items = if completion.is_array() {
        completion.as_array().map(Vec::len).unwrap_or(0)
    } else {
        completion
            .get("items")
            .and_then(|items| items.as_array())
            .map(Vec::len)
            .unwrap_or(0)
    };
    println!(
        "completion: shape={} items={items}",
        if completion.is_array() {
            "array"
        } else {
            "list"
        }
    );

    // Exercise ranged synchronization when the server supports it.
    if client.supports_incremental_sync() {
        let lines: Vec<&str> = text.split('\n').collect();
        let end_line = (lines.len() - 1) as u32;
        let end_character = lines.last().map(|l| l.encode_utf16().count()).unwrap_or(0) as u32;
        client.did_change_incremental(
            &uri,
            2,
            &[TextChange {
                start_line: end_line,
                start_character: end_character,
                end_line,
                end_character,
                text: "\n// smoke\n".to_string(),
            }],
        )?;
        thread::sleep(Duration::from_millis(200));
        let after = client.hover(&uri, 5, 11)?;
        println!(
            "incremental didChange: ok, alive={}, hover-after={}",
            client.is_alive(),
            truncate(&after.to_string())
        );
    }

    println!("OK");
    Ok(())
}

fn truncate(text: &str) -> String {
    const MAX: usize = 240;
    if text.len() <= MAX {
        text.to_string()
    } else {
        format!("{}…", &text[..MAX])
    }
}
