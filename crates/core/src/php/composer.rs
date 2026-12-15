//! Composer autoload map (PSR-4 / PSR-0) for lazy class resolution.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::php::index::WorkspaceSource;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MappingKind {
    Psr4,
    Psr0,
}

#[derive(Clone, Debug)]
struct Mapping {
    kind: MappingKind,
    /// Namespace prefix without leading/trailing backslashes.
    prefix: String,
    /// Absolute directory (already validated to stay under the project root).
    dir: PathBuf,
}

/// PSR-4/PSR-0 mappings collected from the root `composer.json` (including
/// `autoload-dev`) and `vendor/*/*/composer.json`.
#[derive(Clone, Debug, Default)]
pub struct ComposerMap {
    mappings: Vec<Mapping>,
    files: Vec<PathBuf>,
}

impl ComposerMap {
    pub fn is_empty(&self) -> bool {
        self.mappings.is_empty() && self.files.is_empty()
    }

    /// Candidate PHP files for a fully-qualified class name, in resolution
    /// order (root mappings first, then vendor packages).
    pub fn type_candidates(&self, fqn: &str) -> Vec<PathBuf> {
        let fqn = fqn.trim_start_matches('\\');
        if fqn.is_empty() {
            return Vec::new();
        }
        let lower = fqn.to_ascii_lowercase();
        let mut out = Vec::new();
        for mapping in &self.mappings {
            let prefix_lower = mapping.prefix.to_ascii_lowercase();
            match mapping.kind {
                MappingKind::Psr4 => {
                    if !prefix_matches(&lower, &prefix_lower) {
                        continue;
                    }
                    let rest = if mapping.prefix.is_empty() {
                        fqn
                    } else {
                        &fqn[mapping.prefix.len() + 1..]
                    };
                    if rest.is_empty() {
                        continue;
                    }
                    if let Some(path) = namespace_file(&mapping.dir, rest, false) {
                        push_unique(&mut out, path);
                    }
                }
                MappingKind::Psr0 => {
                    if !prefix_lower.is_empty() && !lower.starts_with(&prefix_lower) {
                        continue;
                    }
                    if let Some(path) = namespace_file(&mapping.dir, fqn, true) {
                        push_unique(&mut out, path);
                    }
                }
            }
        }
        out
    }

    /// Files listed in Composer `autoload.files` (useful for lazy functions and
    /// constants that live in explicitly included bootstrap files).
    pub fn file_candidates(&self) -> &[PathBuf] {
        &self.files
    }
}

fn prefix_matches(fqn_lower: &str, prefix_lower: &str) -> bool {
    if prefix_lower.is_empty() {
        return true;
    }
    fqn_lower.len() > prefix_lower.len()
        && fqn_lower.starts_with(prefix_lower)
        && fqn_lower.as_bytes().get(prefix_lower.len()) == Some(&b'\\')
}

fn push_unique(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !out.contains(&path) {
        out.push(path);
    }
}

fn valid_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment
            .chars()
            .any(|ch| matches!(ch, '/' | '\\' | ':' | '\0'))
}

fn namespace_file(dir: &Path, name: &str, psr0: bool) -> Option<PathBuf> {
    let mut parts: Vec<&str> = Vec::new();
    for raw in name.split('\\') {
        if raw.is_empty() {
            return None;
        }
        if psr0 {
            for part in raw.split('_') {
                if !valid_segment(part) {
                    return None;
                }
                parts.push(part);
            }
        } else {
            if !valid_segment(raw) {
                return None;
            }
            parts.push(raw);
        }
    }
    let last = parts.len().checked_sub(1)?;
    let mut path = dir.to_path_buf();
    for (idx, part) in parts.iter().enumerate() {
        if idx == last {
            path.push(format!("{part}.php"));
        } else {
            path.push(part);
        }
    }
    Some(path)
}

fn safe_join(base: &Path, root: &Path, raw: &str) -> Option<PathBuf> {
    let normalized = raw.trim().replace('\\', "/");
    if normalized.is_empty() {
        return None;
    }
    let candidate = Path::new(&normalized);
    if candidate.is_absolute() {
        return None;
    }
    let mut out = base.to_path_buf();
    for component in candidate.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => {
                let text = part.to_string_lossy();
                if text.contains(':') {
                    return None;
                }
                out.push(part);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if !out.starts_with(root) {
        return None;
    }
    Some(out)
}

fn parse_autoload_section(
    section: &Value,
    base: &Path,
    root: &Path,
    mappings: &mut Vec<Mapping>,
    files: &mut Vec<PathBuf>,
) {
    let Some(object) = section.as_object() else {
        return;
    };
    for (key, kind) in [("psr-4", MappingKind::Psr4), ("psr-0", MappingKind::Psr0)] {
        let Some(map) = object.get(key).and_then(Value::as_object) else {
            continue;
        };
        for (prefix, value) in map {
            let prefix = prefix
                .trim()
                .trim_start_matches('\\')
                .trim_end_matches('\\');
            let dirs: Vec<&str> = match value {
                Value::String(dir) => vec![dir.as_str()],
                Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
                _ => continue,
            };
            for dir in dirs {
                if let Some(abs) = safe_join(base, root, dir) {
                    mappings.push(Mapping {
                        kind,
                        prefix: prefix.to_string(),
                        dir: abs,
                    });
                }
            }
        }
    }
    if let Some(value) = object.get("files") {
        let entries: Vec<&str> = match value {
            Value::String(file) => vec![file.as_str()],
            Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        for file in entries {
            if let Some(abs) = safe_join(base, root, file) {
                if !files.contains(&abs) {
                    files.push(abs);
                }
            }
        }
    }
}

/// Build the Composer map from `root/composer.json` and vendor package
/// manifests. Invalid or missing composer files are ignored.
pub fn build(root: &Path, source: &dyn WorkspaceSource) -> ComposerMap {
    let mut map = ComposerMap::default();
    let root_composer = root.join("composer.json");
    if source.file_exists(root, &root_composer) {
        if let Some(text) = source.read(&root_composer) {
            if let Ok(value) = serde_json::from_str::<Value>(&text) {
                if let Some(autoload) = value.get("autoload") {
                    parse_autoload_section(autoload, root, root, &mut map.mappings, &mut map.files);
                }
                if let Some(dev) = value.get("autoload-dev") {
                    parse_autoload_section(dev, root, root, &mut map.mappings, &mut map.files);
                }
            }
        }
    }
    for composer_path in source.vendor_composer_files(root) {
        let Some(package_dir) = composer_path.parent() else {
            continue;
        };
        if !package_dir.starts_with(root) {
            continue;
        }
        let Some(text) = source.read(&composer_path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if let Some(autoload) = value.get("autoload") {
            parse_autoload_section(
                autoload,
                package_dir,
                root,
                &mut map.mappings,
                &mut map.files,
            );
        }
    }
    map
}
