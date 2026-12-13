//! Validate every edit against the same snapshot before changing any editor.
use super::{target_path, workspace::WslPathMap};
use lsp_types::{DocumentChanges, OneOf, Position, TextEdit, Uri, WorkspaceEdit};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

pub(super) struct Snapshot {
    pub version: i64,
    pub text: String,
}

pub(super) struct Change {
    pub path: PathBuf,
    pub before: String,
    pub after: String,
}

pub(super) struct Document {
    pub uri: Uri,
    pub version: Option<i32>,
    pub edits: Vec<TextEdit>,
}

pub(super) fn documents(edit: WorkspaceEdit) -> Result<Vec<Document>, String> {
    match edit.document_changes {
        Some(DocumentChanges::Operations(_)) => {
            Err("Сервер запросил операции с файлами. Изменения не применены".into())
        }
        Some(DocumentChanges::Edits(items)) => Ok(items
            .into_iter()
            .map(|d| Document {
                uri: d.text_document.uri,
                version: d.text_document.version,
                edits: d
                    .edits
                    .into_iter()
                    .map(|e| match e {
                        OneOf::Left(e) => e,
                        OneOf::Right(a) => a.text_edit,
                    })
                    .collect(),
            })
            .collect()),
        None => Ok(edit
            .changes
            .unwrap_or_default()
            .into_iter()
            .map(|(uri, edits)| Document {
                uri,
                version: None,
                edits,
            })
            .collect()),
    }
}

fn offset(text: &str, lines: &[usize], pos: Position) -> Option<usize> {
    let row = pos.line as usize;
    let start = *lines.get(row)?;
    let end = lines.get(row + 1).map(|n| n - 1).unwrap_or(text.len());
    let line = text[start..end]
        .strip_suffix('\r')
        .unwrap_or(&text[start..end]);
    let mut units = 0;
    for (byte, ch) in line.char_indices() {
        if units == pos.character {
            return Some(start + byte);
        }
        units += ch.len_utf16() as u32;
        if units > pos.character {
            return None;
        }
    }
    (units == pos.character).then_some(start + line.len())
}

pub(super) fn apply(text: &str, edits: Vec<TextEdit>) -> Result<String, String> {
    let lines: Vec<_> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let mut ranges = Vec::with_capacity(edits.len());
    for edit in edits {
        let start =
            offset(text, &lines, edit.range.start).ok_or("Недопустимое начало правки LSP")?;
        let end = offset(text, &lines, edit.range.end).ok_or("Недопустимый конец правки LSP")?;
        ranges.push((start, end, edit.new_text));
    }
    ranges.sort_by_key(|(start, end, _)| (*start, *end));
    let mut result = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end, new) in ranges {
        if start < cursor || end < start {
            return Err("Некорректные или пересекающиеся правки LSP".into());
        }
        result.push_str(&text[cursor..start]);
        result.push_str(&new);
        cursor = end;
    }
    result.push_str(&text[cursor..]);
    Ok(result)
}

pub(super) fn prepare(
    root: &Path,
    map: &Option<WslPathMap>,
    docs: Vec<Document>,
    mut open: HashMap<PathBuf, Snapshot>,
) -> Result<Vec<Change>, String> {
    let canonical = root.canonicalize().map_err(|e| e.to_string())?;
    let mut seen = HashSet::new();
    let mut changes = Vec::new();
    for doc in docs {
        let path = target_path(map, &doc.uri).ok_or("Неподдерживаемый URI правки")?;
        let target = path
            .canonicalize()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if !path.starts_with(root) || !target.starts_with(&canonical) || !target.is_file() {
            return Err(format!("Недопустимый путь правки: {}", path.display()));
        }
        if !seen.insert(target) {
            return Err("Повторная правка документа в одном запросе".into());
        }
        let before = if let Some(snapshot) = open.remove(&path) {
            if doc.version.is_some_and(|v| v as i64 != snapshot.version) {
                return Err(format!("Устаревшая версия: {}", path.display()));
            }
            snapshot.text
        } else {
            // gopls uses version zero for documents outside the open overlay.
            if doc.version.is_some_and(|v| v != 0) {
                return Err("Сервер ожидает другую версию закрытого файла".into());
            }
            fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?
        };
        let after = apply(&before, doc.edits)?;
        if before != after {
            changes.push(Change {
                path,
                before,
                after,
            });
        }
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use corvus_core::lsp::LspClient;
    use lsp_types::Range;
    use serde_json::json;

    fn edit(row: u32, start: u32, end: u32, new: &str) -> TextEdit {
        TextEdit::new(
            Range::new(Position::new(row, start), Position::new(row, end)),
            new.into(),
        )
    }

    #[test]
    fn applies_unordered_utf16_ranges_and_keeps_crlf() {
        assert_eq!(
            apply(
                "😺é cat\r\ncat",
                vec![
                    edit(1, 0, 3, "dog"),
                    edit(0, 4, 7, "dog"),
                    edit(0, 2, 3, "я")
                ]
            )
            .unwrap(),
            "😺я dog\r\ndog"
        );
        assert_eq!(
            apply("a", vec![edit(0, 0, 0, "1"), edit(0, 0, 0, "2")]).unwrap(),
            "12a"
        );
    }

    #[test]
    fn rejects_invalid_boundaries_overlaps_and_resource_ops() {
        for edits in [
            vec![edit(0, 1, 2, "")],
            vec![edit(0, 0, 3, ""), edit(0, 2, 4, "")],
            vec![edit(1, 0, 0, "")],
            vec![edit(0, 3, 2, "")],
        ] {
            assert!(apply("😺ab", edits).is_err());
        }
        let workspace = serde_json::from_value(
            json!({"documentChanges":[{"kind":"delete","uri":"file:///tmp/test.go"}]}),
        )
        .unwrap();
        assert!(documents(workspace).is_err());
    }

    #[test]
    fn versioned_edits_use_open_text_and_never_write_files() {
        let root = super::super::tests::temp_dir("edits");
        let path = root.join("a.go");
        fs::write(&path, "disk").unwrap();
        let uri = url::Url::from_file_path(&path).unwrap().to_string();
        let open = || {
            HashMap::from([(
                path.clone(),
                Snapshot {
                    version: 3,
                    text: "unsaved".into(),
                },
            )])
        };
        let docs = |version| {
            documents(serde_json::from_value(json!({"documentChanges":[{"textDocument":{"uri":uri,"version":version},"edits":[edit(0,0,7,"new")]}]})).unwrap()).unwrap()
        };
        assert!(prepare(&root, &None, docs(2), open()).is_err());
        let changes = prepare(&root, &None, docs(3), open()).unwrap();
        assert_eq!(changes[0].before, "unsaved");
        assert_eq!(changes[0].after, "new");
        let changes = documents(
            serde_json::from_value(json!({"changes":{(uri):[edit(0,0,4,"plain")]}})).unwrap(),
        )
        .unwrap();
        assert_eq!(
            prepare(&root, &None, changes, HashMap::new()).unwrap()[0].after,
            "plain"
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "disk");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn maps_linux_server_uri_to_the_original_wsl_share() {
        let map = WslPathMap::from_unc(Path::new(r"\\wsl.localhost\Ubuntu\home\user")).unwrap();
        let uri = "file:///home/user/my%20file.go".parse().unwrap();
        assert_eq!(
            target_path(&Some(map), &uri).unwrap(),
            PathBuf::from(r"\\wsl.localhost\Ubuntu\home\user\my file.go")
        );
    }

    #[test]
    #[ignore = "requires local Go and gopls"]
    fn real_gopls_imports() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("main.go");
        let text = "package main\nfunc main(){fmt.Println(1)}\n";
        fs::write(&path, text).unwrap();
        fs::write(
            root.join("go.mod"),
            "module example.com/corvus\n\ngo 1.22\n",
        )
        .unwrap();
        let uri = url::Url::from_file_path(&path).unwrap().to_string();
        let client = LspClient::spawn("gopls", &[], root).unwrap();
        client.initialize(root).unwrap();
        client.did_open(&uri, "go", text).unwrap();
        let params = serde_json::json!({"textDocument":{"uri":uri},"range":{"start":{"line":0,"character":0},"end":{"line":2,"character":0}},"context":{"only":["source.organizeImports"],"diagnostics":[]}});
        let reply = client
            .request_value("textDocument/codeAction", params)
            .unwrap();
        let action = &reply[0];
        assert_eq!(action["kind"], "source.organizeImports", "{reply}");
        assert!(action["command"].is_null(), "{reply}");
        let mut docs = documents(serde_json::from_value(action["edit"].clone()).unwrap()).unwrap();
        let result = apply(text, docs.pop().unwrap().edits).unwrap();
        assert!(result.contains("import \"fmt\""), "{result}");
    }
    #[test]
    #[ignore = "requires local Go and gopls"]
    fn real_gopls_rename_references_and_format() {
        let root = super::super::tests::temp_dir("gopls");
        let main = root.join("main.go");
        let other = root.join("greet.go");
        let text = "package main\nfunc main(){ Greet() }\n";
        fs::write(&main, text).unwrap();
        fs::write(&other, "package main\nfunc Greet() {}\n").unwrap();
        fs::write(
            root.join("go.mod"),
            "module example.com/corvus\n\ngo 1.22\n",
        )
        .unwrap();
        let uri = url::Url::from_file_path(&main).unwrap().to_string();
        let client = LspClient::spawn("gopls", &[], &root).unwrap();
        client.initialize(&root).unwrap();
        client.did_open(&uri, "go", text).unwrap();
        let refs = client.references(&uri, 1, 14).unwrap();
        assert_eq!(refs.as_array().unwrap().len(), 2, "{refs}");
        let response = client.rename(&uri, 1, 14, "Welcome").unwrap();
        let docs = documents(serde_json::from_value(response.clone()).unwrap()).unwrap();
        let snapshots = HashMap::from([(
            main.clone(),
            Snapshot {
                version: 1,
                text: text.into(),
            },
        )]);
        let changes =
            prepare(&root, &None, docs, snapshots).unwrap_or_else(|e| panic!("{e}: {response}"));
        assert_eq!(changes.len(), 2);
        assert!(changes.iter().all(|c| c.after.contains("Welcome")));
        let edits = serde_json::from_value(client.formatting(&uri, 4, false).unwrap()).unwrap();
        assert!(apply(text, edits).unwrap().contains("main() { Greet() }"));
        assert_eq!(fs::read_to_string(main).unwrap(), text);
        client.did_close(&uri).unwrap();
        drop(client);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "requires local PHP and phpactor"]
    fn real_phpactor_local_variable() {
        use corvus_core::project::{Language, server_for};
        let root = super::super::tests::temp_dir("phpactor");
        let file = root.join("example.php");
        let text = "<?php
function hello(string $name): string {
    return $name;
}
";
        fs::write(&file, text).unwrap();
        fs::write(root.join("composer.json"), "{}").unwrap();
        let uri = url::Url::from_file_path(&file).unwrap().to_string();
        let spec = server_for(Language::Php).unwrap();
        let build = std::process::Command::new(&spec.command)
            .arg("index:build")
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(build.status.success(), "Не удалось создать индекс phpactor");
        let client = LspClient::spawn(&spec.command, &spec.args, &root).unwrap();
        let info = client.initialize(&root).unwrap();
        eprintln!(
            "PHP formatting: {}",
            info["capabilities"]["documentFormattingProvider"]
        );
        client.did_open(&uri, "php", text).unwrap();
        let refs = client.references(&uri, 2, 14).unwrap();
        assert!(!refs.as_array().unwrap().is_empty(), "{refs}");
        let response = client.rename(&uri, 2, 14, "person").unwrap();
        let docs = documents(serde_json::from_value(response.clone()).unwrap()).unwrap();
        let snapshots = HashMap::from([(
            file.clone(),
            Snapshot {
                version: 1,
                text: text.into(),
            },
        )]);
        let changes =
            prepare(&root, &None, docs, snapshots).unwrap_or_else(|e| panic!("{e}: {response}"));
        assert_eq!(changes.len(), 1, "{response}");
        assert_eq!(changes[0].after, text.replace("$name", "$person"));
        client.did_close(&uri).unwrap();
        drop(client);
        fs::remove_dir_all(root).unwrap();
    }
}
