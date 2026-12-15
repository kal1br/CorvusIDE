//! Static Laravel references. Never execute a project's configuration to index it.
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionTextEdit, Position, Range, TextEdit,
};
use std::{
    path::Path,
    sync::{Arc, RwLock},
};
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    View,
    Config,
    Route,
    Env,
}
#[derive(Clone)]
struct Entry {
    kind: Kind,
    key: String,
    path: String,
    line: u32,
}
#[derive(Clone, Default)]
pub struct Laravel(Arc<RwLock<Vec<Entry>>>);

fn literal(s: &str) -> Option<&str> {
    let s = s.trim_start();
    let delim = s.chars().next()?;
    if !matches!(delim, '\'' | '"') {
        return None;
    }
    Some(s[1..].split_once(delim)?.0)
}
fn context(prefix: &str) -> Option<(Kind, &str)> {
    let quote = prefix.rfind(['\'', '"'])?;
    let key = &prefix[quote + 1..];
    if !key
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
    {
        return None;
    }
    let call = prefix[..quote]
        .trim_end()
        .strip_suffix('(')?
        .trim_end()
        .rsplit(|ch: char| !ch.is_alphanumeric() && ch != '_')
        .next()?;
    Some((
        match call {
            "view" | "include" | "includeIf" | "extends" | "component" => Kind::View,
            "route" | "to_route" => Kind::Route,
            "config" => Kind::Config,
            "env" => Kind::Env,
            _ => return None,
        },
        key,
    ))
}
fn parse_file(path: &str, text: &str, entries: &mut Vec<Entry>) {
    let config = path.starts_with("config/");
    let stem = path.trim_start_matches("config/").trim_end_matches(".php");
    let mut keys = vec![];
    for (line, s) in text.lines().enumerate() {
        let s = s.trim_start();
        let (kind, key) = if config {
            if s.starts_with(']') {
                keys.pop();
                continue;
            }
            let Some((head, tail)) = s.split_once("=>") else {
                continue;
            };
            let Some(key) = literal(head) else { continue };
            keys.push(key);
            let name = format!("{stem}.{}", keys.join("."));
            if !tail.trim().starts_with('[') || tail.contains(']') {
                keys.pop();
            }
            (Kind::Config, name)
        } else {
            if s.starts_with("//") {
                continue;
            }
            let Some(name) = s.split_once("->name(").and_then(|(_, part)| literal(part)) else {
                continue;
            };
            (Kind::Route, name.to_string())
        };
        entries.push(Entry {
            kind,
            key,
            path: path.into(),
            line: line as u32,
        });
    }
}
impl Laravel {
    pub fn build(root: &Path, files: &[String]) -> Self {
        let mut entries = vec![];
        // Index only names declared by the sample file, never read the live .env.
        let sample = root.join(".env.example");
        if std::fs::symlink_metadata(&sample).is_ok_and(|m| m.is_file() && m.len() < 1024 * 1024)
            && let Ok(text) = std::fs::read_to_string(sample)
        {
            for (line, s) in text.lines().enumerate() {
                if let Some((key, _)) = s.split_once('=')
                    && !key.trim().is_empty()
                    && key
                        .trim()
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    entries.push(Entry {
                        kind: Kind::Env,
                        path: ".env.example".into(),
                        key: key.trim().into(),
                        line: line as u32,
                    });
                }
            }
        }
        for path in files {
            if let Some(view) = path
                .strip_prefix("resources/views/")
                .and_then(|v| v.strip_suffix(".blade.php"))
            {
                entries.push(Entry {
                    kind: Kind::View,
                    key: view.replace('/', "."),
                    path: path.clone(),
                    line: 0,
                });
            } else if (path.starts_with("config/") || path.starts_with("routes/"))
                && path.ends_with(".php")
            {
                let file = root.join(path);
                if std::fs::symlink_metadata(&file)
                    .is_ok_and(|m| m.is_file() && m.len() < 1024 * 1024)
                    && let Ok(text) = std::fs::read_to_string(file)
                {
                    parse_file(path, &text, &mut entries)
                }
            }
        }
        Self(Arc::new(RwLock::new(entries)))
    }
    pub fn replace(&self, other: Self) {
        if let Ok(mut next) = other.0.write()
            && let Ok(mut current) = self.0.write()
        {
            *current = std::mem::take(&mut *next)
        }
    }
    pub fn lookup(&self, line: &str) -> Option<(String, u32)> {
        if let Some((_, tag)) = line.split_once("<x-") {
            let name = tag
                .split(|c: char| c.is_whitespace() || c == '/' || c == '>')
                .next()?;
            let key = format!("components.{name}");
            if let Some(e) = self
                .0
                .read()
                .ok()?
                .iter()
                .find(|e| e.kind == Kind::View && e.key == key)
            {
                return Some((e.path.clone(), e.line));
            }
        }
        for (i, c) in line.char_indices() {
            if matches!(c, '\'' | '"')
                && let Some((kind, _)) = context(&line[..i + 1])
                && let Some(key) = literal(&line[i..])
            {
                let list = self.0.read().ok()?;
                if let Some(entry) = list.iter().find(|e| e.kind == kind && e.key == key) {
                    return Some((entry.path.clone(), entry.line));
                }
            }
        }
        None
    }
    pub fn completions(&self, prefix: &str, pos: Position) -> Vec<CompletionItem> {
        let Some((kind, typed)) = context(prefix) else {
            return vec![];
        };
        let Ok(entries) = self.0.read() else {
            return vec![];
        };
        let start = Position::new(
            pos.line,
            pos.character
                .saturating_sub(typed.encode_utf16().count() as u32),
        );
        entries
            .iter()
            .filter(|e| e.kind == kind && e.key.starts_with(typed))
            .take(80)
            .map(|e| CompletionItem {
                label: e.key.clone(),
                kind: Some(CompletionItemKind::REFERENCE),
                detail: Some(e.path.clone()),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: Range::new(start, pos),
                    new_text: e.key.clone(),
                })),
                ..Default::default()
            })
            .collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn route_config_and_view() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        for (path, text) in [
            (".env.example", "APP_NAME=secret\n#IGNORE=no"),
            ("routes/web.php", "Route::get('/')->name('home');"),
            (
                "config/app.php",
                "return [\n 'mail' => [\n 'driver' => 'smtp',\n ],\n 'name' => 'app'\n];",
            ),
        ] {
            std::fs::create_dir_all(r.join(path).parent().unwrap()).unwrap();
            std::fs::write(r.join(path), text).unwrap()
        }
        let db = Laravel::build(
            r,
            &[
                "routes/web.php".into(),
                "config/app.php".into(),
                "resources/views/posts/index.blade.php".into(),
                "resources/views/components/ui/button.blade.php".into(),
            ],
        );
        assert_eq!(
            db.lookup("<x-ui.button />").unwrap().0,
            "resources/views/components/ui/button.blade.php"
        );
        let vars = db.completions("env('", Position::default());
        assert_eq!(vars.len(), 1);
        assert_eq!(vars[0].label, "APP_NAME");
        assert_eq!(
            db.lookup("{{ route('home') }}").unwrap().0,
            "routes/web.php"
        );
        assert_eq!(db.lookup("config('app.mail.driver')").unwrap().1, 2);
        assert_eq!(
            db.completions("return view('posts.i", Position::new(0, 20))[0].label,
            "posts.index"
        );
        assert!(
            db.completions("something('posts.i", Position::default())
                .is_empty()
        );
    }
}
