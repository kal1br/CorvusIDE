//! Project indexing, workspace file sources and path filtering.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use lsp_types::Range;
use serde::{Deserialize, Serialize};

use crate::context;
use crate::php::model::{ConstDecl, FileAnalysis, FunctionDecl, ImportKind, RefKind, TypeDecl};

/// Files larger than this are never indexed or parsed.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Maximum number of files returned by the local scanner.
pub const MAX_SCANNED_FILES: usize = 50_000;

/// Source of PHP files for indexing. The IDE uses the local filesystem, while
/// WSL projects can implement this trait on top of the workspace agent.
pub trait WorkspaceSource: Send + Sync {
    /// List candidate files under `root` (the engine filters extensions,
    /// excluded directories, hidden paths and sensitive files).
    fn list_files(&self, root: &Path) -> Vec<PathBuf>;
    /// Read a file as UTF-8 text. Oversized/binary files should return `None`.
    fn read(&self, path: &Path) -> Option<String>;
    /// Cheap change detector used by the persistent index cache. Sources that
    /// cannot provide a stable fingerprint simply keep the default `None` and
    /// are not cached on disk.
    fn fingerprint(&self, path: &Path) -> Option<FileFingerprint> {
        let _ = path;
        None
    }
    /// Cheap existence check for non-PHP workspace files (Composer manifests).
    /// Implementations should avoid reading file contents.
    fn file_exists(&self, root: &Path, path: &Path) -> bool {
        if self.fingerprint(path).is_some() {
            return true;
        }
        self.list_files(root).iter().any(|candidate| {
            candidate == path || (candidate.is_relative() && path.ends_with(candidate))
        })
    }
    /// List `vendor/<vendor>/<package>/composer.json` files for lazy PSR-4
    /// resolution. Sources that expose vendor composer files override this;
    /// the default inspects [`WorkspaceSource::list_files`].
    fn vendor_composer_files(&self, root: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self
            .list_files(root)
            .into_iter()
            .filter_map(|path| {
                let relative = if path.is_absolute() {
                    path.strip_prefix(root).ok()?.to_path_buf()
                } else {
                    path.clone()
                };
                let text = relative.to_string_lossy().replace('\\', "/");
                let parts: Vec<&str> = text.split('/').filter(|part| !part.is_empty()).collect();
                if parts.len() == 4 && parts[0] == "vendor" && parts[3] == "composer.json" {
                    Some(if path.is_absolute() {
                        path
                    } else {
                        root.join(path)
                    })
                } else {
                    None
                }
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }
}

/// File identity for the persistent index cache: size plus modification time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub len: u64,
    pub mtime_ns: u64,
}

#[derive(Default, Clone, Copy, Debug)]
pub struct LocalSource;

impl LocalSource {
    pub fn new() -> Self {
        Self
    }
}

impl WorkspaceSource for LocalSource {
    fn list_files(&self, root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        walk_dir(root, 0, &mut out);
        out.sort();
        out.truncate(MAX_SCANNED_FILES);
        out
    }

    fn read(&self, path: &Path) -> Option<String> {
        let metadata = std::fs::metadata(path).ok()?;
        if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
            return None;
        }
        let bytes = std::fs::read(path).ok()?;
        if bytes.iter().any(|byte| *byte == 0) {
            return None;
        }
        String::from_utf8(bytes).ok()
    }

    fn fingerprint(&self, path: &Path) -> Option<FileFingerprint> {
        let metadata = std::fs::metadata(path).ok()?;
        if !metadata.is_file() {
            return None;
        }
        let mtime_ns = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
            .unwrap_or(0);
        Some(FileFingerprint {
            len: metadata.len(),
            mtime_ns,
        })
    }

    fn file_exists(&self, _root: &Path, path: &Path) -> bool {
        std::fs::metadata(path)
            .map(|metadata| metadata.is_file())
            .unwrap_or(false)
    }

    fn vendor_composer_files(&self, root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let vendor = root.join("vendor");
        let Ok(vendors) = std::fs::read_dir(&vendor) else {
            return out;
        };
        for vendor_entry in vendors.flatten() {
            let Ok(vendor_type) = vendor_entry.file_type() else {
                continue;
            };
            if !vendor_type.is_dir() {
                continue;
            }
            let Ok(packages) = std::fs::read_dir(vendor_entry.path()) else {
                continue;
            };
            for package in packages.flatten() {
                let Ok(package_type) = package.file_type() else {
                    continue;
                };
                if !package_type.is_dir() {
                    continue;
                }
                let composer = package.path().join("composer.json");
                if composer.is_file() {
                    out.push(composer);
                }
            }
        }
        out.sort();
        out
    }
}

fn walk_dir(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 32 || out.len() >= MAX_SCANNED_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if out.len() >= MAX_SCANNED_FILES {
            return;
        }
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if file_type.is_dir() {
            if name.starts_with('.') || matches!(name.as_str(), "vendor" | "node_modules" | ".git")
            {
                continue;
            }
            walk_dir(&path, depth + 1, out);
        } else if file_type.is_file() {
            if name.starts_with('.') || context::sensitive(&path) {
                continue;
            }
            if is_php_file(&path) {
                out.push(path);
            }
        }
    }
}

/// In-memory file source, useful for tests and virtual workspaces.
#[derive(Default, Debug)]
pub struct MemorySource {
    files: Mutex<HashMap<PathBuf, String>>,
}

impl MemorySource {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, path: impl AsRef<Path>, text: impl Into<String>) {
        self.files
            .lock()
            .unwrap()
            .insert(path.as_ref().to_path_buf(), text.into());
    }

    pub fn remove(&self, path: impl AsRef<Path>) {
        self.files.lock().unwrap().remove(path.as_ref());
    }
}

impl WorkspaceSource for MemorySource {
    fn list_files(&self, root: &Path) -> Vec<PathBuf> {
        let files = self.files.lock().unwrap();
        let mut out: Vec<PathBuf> = files
            .keys()
            .filter(|path| {
                root.as_os_str().is_empty() || path.starts_with(root) || path.is_relative()
            })
            .cloned()
            .collect();
        out.sort();
        out
    }

    fn read(&self, path: &Path) -> Option<String> {
        let files = self.files.lock().unwrap();
        if let Some(text) = files.get(path) {
            return Some(text.clone());
        }
        files
            .iter()
            .find(|(key, _)| key.is_relative() && path.ends_with(key))
            .map(|(_, text)| text.clone())
    }

    fn file_exists(&self, _root: &Path, path: &Path) -> bool {
        let files = self.files.lock().unwrap();
        files.contains_key(path)
            || files
                .keys()
                .any(|key| key.is_relative() && path.ends_with(key))
    }

    fn fingerprint(&self, path: &Path) -> Option<FileFingerprint> {
        let files = self.files.lock().unwrap();
        let text = files.get(path).or_else(|| {
            files
                .iter()
                .find(|(key, _)| key.is_relative() && path.ends_with(key))
                .map(|(_, text)| text)
        })?;
        Some(FileFingerprint {
            len: text.len() as u64,
            mtime_ns: fnv1a_content(text),
        })
    }

    fn vendor_composer_files(&self, root: &Path) -> Vec<PathBuf> {
        let files = self.files.lock().unwrap();
        let mut out: Vec<PathBuf> = files
            .keys()
            .filter_map(|path| {
                let relative = if path.is_absolute() {
                    path.strip_prefix(root).ok()?
                } else {
                    path.as_path()
                };
                let components: Vec<String> = relative
                    .components()
                    .filter_map(|component| match component {
                        Component::Normal(name) => Some(name.to_string_lossy().to_string()),
                        _ => None,
                    })
                    .collect();
                if components.len() == 4
                    && components[0] == "vendor"
                    && components[3] == "composer.json"
                {
                    Some(if path.is_absolute() {
                        path.clone()
                    } else {
                        root.join(path)
                    })
                } else {
                    None
                }
            })
            .collect();
        out.sort();
        out
    }
}

fn fnv1a_content(text: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub fn is_php_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "php" | "phtml" | "php3" | "php4" | "php5"
            )
        })
        .unwrap_or(false)
}

pub fn path_allowed(root: &Path, path: &Path) -> bool {
    if context::sensitive(path) || !is_php_file(path) {
        return false;
    }
    let relative = path.strip_prefix(root).unwrap_or(path);
    for component in relative.components() {
        if let Component::Normal(name) = component {
            let name = name.to_string_lossy();
            if name.is_empty() {
                continue;
            }
            if matches!(name.as_ref(), "vendor" | "node_modules" | ".git") {
                return false;
            }
            if name.starts_with('.') {
                return false;
            }
        }
    }
    true
}

/// Permission check for a file resolved lazily through Composer autoloading.
/// Unlike [`path_allowed`], vendor directories are allowed here, but paths
/// must stay inside `root`, be PHP files and never be sensitive.
pub fn lazy_path_allowed(root: &Path, path: &Path) -> bool {
    if context::sensitive(path) || !is_php_file(path) {
        return false;
    }
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    !relative.components().any(|component| match component {
        Component::ParentDir | Component::RootDir | Component::Prefix(_) => true,
        Component::Normal(name) => name.to_string_lossy().starts_with('.'),
        Component::CurDir => false,
    })
}

pub fn text_allowed(text: &str) -> bool {
    if text.len() as u64 > MAX_FILE_BYTES {
        return false;
    }
    !text.as_bytes().iter().any(|byte| *byte == 0)
}

pub fn resolve_path(root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

#[derive(Clone, Debug)]
pub struct Loc {
    pub path: PathBuf,
    pub index: usize,
}

#[derive(Default, Debug)]
pub struct LookupMaps {
    pub types: HashMap<String, Vec<Loc>>,
    pub functions: HashMap<String, Vec<Loc>>,
    pub constants: HashMap<String, Vec<Loc>>,
    pub types_by_short: HashMap<String, Vec<Loc>>,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum OccItem {
    Type {
        index: usize,
    },
    Function {
        index: usize,
    },
    Constant {
        index: usize,
    },
    MemberDecl {
        type_index: usize,
        member_index: usize,
    },
    Import {
        index: usize,
    },
    Ref {
        index: usize,
    },
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct Occurrence {
    pub(crate) path: PathBuf,
    pub(crate) range: Range,
    pub(crate) full_range: Range,
    pub(crate) item: OccItem,
}

#[derive(Default, Debug)]
pub(crate) struct Occurrences {
    classes: HashMap<String, Vec<Occurrence>>,
    functions: HashMap<String, Vec<Occurrence>>,
    constants: HashMap<String, Vec<Occurrence>>,
    members: HashMap<String, Vec<Occurrence>>,
}

fn remove_loc(map: &mut HashMap<String, Vec<Loc>>, key: &str, path: &Path, index: usize) {
    let mut empty = false;
    if let Some(list) = map.get_mut(key) {
        list.retain(|loc| !(loc.path.as_path() == path && loc.index == index));
        empty = list.is_empty();
    }
    if empty {
        map.remove(key);
    }
}

fn remove_path_occ(map: &mut HashMap<String, Vec<Occurrence>>, key: &str, path: &Path) {
    let mut empty = false;
    if let Some(list) = map.get_mut(key) {
        list.retain(|occ| occ.path.as_path() != path);
        empty = list.is_empty();
    }
    if empty {
        map.remove(key);
    }
}

fn add_analysis(
    lookup: &mut LookupMaps,
    occurrences: &mut Occurrences,
    path: &Path,
    analysis: &FileAnalysis,
) {
    for (idx, ty) in analysis.types.iter().enumerate() {
        let loc = Loc {
            path: path.to_path_buf(),
            index: idx,
        };
        lookup
            .types
            .entry(ty.fqn.to_ascii_lowercase())
            .or_default()
            .push(loc.clone());
        lookup
            .types_by_short
            .entry(ty.name.to_ascii_lowercase())
            .or_default()
            .push(loc);
        occurrences
            .classes
            .entry(ty.fqn.to_ascii_lowercase())
            .or_default()
            .push(Occurrence {
                path: path.to_path_buf(),
                range: ty.name_range,
                full_range: ty.full_range,
                item: OccItem::Type { index: idx },
            });
        for (member_index, member) in ty.members.iter().enumerate() {
            occurrences
                .members
                .entry(member.name.to_ascii_lowercase())
                .or_default()
                .push(Occurrence {
                    path: path.to_path_buf(),
                    range: member.name_range,
                    full_range: member.full_range,
                    item: OccItem::MemberDecl {
                        type_index: idx,
                        member_index,
                    },
                });
        }
    }
    for (idx, function) in analysis.functions.iter().enumerate() {
        lookup
            .functions
            .entry(function.fqn.to_ascii_lowercase())
            .or_default()
            .push(Loc {
                path: path.to_path_buf(),
                index: idx,
            });
        occurrences
            .functions
            .entry(function.fqn.to_ascii_lowercase())
            .or_default()
            .push(Occurrence {
                path: path.to_path_buf(),
                range: function.name_range,
                full_range: function.full_range,
                item: OccItem::Function { index: idx },
            });
    }
    for (idx, constant) in analysis.constants.iter().enumerate() {
        lookup
            .constants
            .entry(constant.fqn.to_ascii_lowercase())
            .or_default()
            .push(Loc {
                path: path.to_path_buf(),
                index: idx,
            });
        occurrences
            .constants
            .entry(constant.fqn.to_ascii_lowercase())
            .or_default()
            .push(Occurrence {
                path: path.to_path_buf(),
                range: constant.name_range,
                full_range: constant.full_range,
                item: OccItem::Constant { index: idx },
            });
    }
    for (idx, import) in analysis.imports.iter().enumerate() {
        let map = match import.kind {
            ImportKind::Function => &mut occurrences.functions,
            ImportKind::Const => &mut occurrences.constants,
            ImportKind::Class => continue,
        };
        map.entry(import.fqn.to_ascii_lowercase())
            .or_default()
            .push(Occurrence {
                path: path.to_path_buf(),
                range: import.imported_range,
                full_range: import.full_range,
                item: OccItem::Import { index: idx },
            });
    }
    for (idx, reference) in analysis.refs.iter().enumerate() {
        let occurrence = |range: Range, full_range: Range| Occurrence {
            path: path.to_path_buf(),
            range,
            full_range,
            item: OccItem::Ref { index: idx },
        };
        match &reference.kind {
            RefKind::Class { fqn, .. } => {
                occurrences
                    .classes
                    .entry(fqn.to_ascii_lowercase())
                    .or_default()
                    .push(occurrence(reference.range, reference.full_range));
            }
            RefKind::Function { name, candidates } => {
                let mut keys: Vec<String> = Vec::new();
                for key in candidates
                    .iter()
                    .map(|candidate| candidate.to_ascii_lowercase())
                    .chain(std::iter::once(name.to_ascii_lowercase()))
                {
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                }
                for key in keys {
                    occurrences
                        .functions
                        .entry(key)
                        .or_default()
                        .push(occurrence(reference.range, reference.full_range));
                }
            }
            RefKind::Constant { name, candidates } => {
                let mut keys: Vec<String> = Vec::new();
                for key in candidates
                    .iter()
                    .map(|candidate| candidate.to_ascii_lowercase())
                    .chain(std::iter::once(name.to_ascii_lowercase()))
                {
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                }
                for key in keys {
                    occurrences
                        .constants
                        .entry(key)
                        .or_default()
                        .push(occurrence(reference.range, reference.full_range));
                }
            }
            RefKind::Method { name, .. }
            | RefKind::StaticMethod { name, .. }
            | RefKind::Property { name, .. }
            | RefKind::StaticProperty { name, .. }
            | RefKind::ClassConstant { name, .. } => {
                occurrences
                    .members
                    .entry(name.to_ascii_lowercase())
                    .or_default()
                    .push(occurrence(reference.range, reference.full_range));
            }
            _ => {}
        }
    }
}

fn remove_analysis(
    lookup: &mut LookupMaps,
    occurrences: &mut Occurrences,
    path: &Path,
    analysis: &FileAnalysis,
) {
    for (idx, ty) in analysis.types.iter().enumerate() {
        let fqn_key = ty.fqn.to_ascii_lowercase();
        let short_key = ty.name.to_ascii_lowercase();
        remove_loc(&mut lookup.types, &fqn_key, path, idx);
        remove_loc(&mut lookup.types_by_short, &short_key, path, idx);
        remove_path_occ(&mut occurrences.classes, &fqn_key, path);
        for member in &ty.members {
            remove_path_occ(
                &mut occurrences.members,
                &member.name.to_ascii_lowercase(),
                path,
            );
        }
    }
    for (idx, function) in analysis.functions.iter().enumerate() {
        let key = function.fqn.to_ascii_lowercase();
        remove_loc(&mut lookup.functions, &key, path, idx);
        remove_path_occ(&mut occurrences.functions, &key, path);
    }
    for (idx, constant) in analysis.constants.iter().enumerate() {
        let key = constant.fqn.to_ascii_lowercase();
        remove_loc(&mut lookup.constants, &key, path, idx);
        remove_path_occ(&mut occurrences.constants, &key, path);
    }
    for import in &analysis.imports {
        let key = import.fqn.to_ascii_lowercase();
        match import.kind {
            ImportKind::Function => remove_path_occ(&mut occurrences.functions, &key, path),
            ImportKind::Const => remove_path_occ(&mut occurrences.constants, &key, path),
            ImportKind::Class => {}
        }
    }
    for reference in &analysis.refs {
        match &reference.kind {
            RefKind::Class { fqn, .. } => {
                remove_path_occ(&mut occurrences.classes, &fqn.to_ascii_lowercase(), path);
            }
            RefKind::Function { name, candidates } => {
                for key in candidates
                    .iter()
                    .map(|candidate| candidate.to_ascii_lowercase())
                    .chain(std::iter::once(name.to_ascii_lowercase()))
                {
                    remove_path_occ(&mut occurrences.functions, &key, path);
                }
            }
            RefKind::Constant { name, candidates } => {
                for key in candidates
                    .iter()
                    .map(|candidate| candidate.to_ascii_lowercase())
                    .chain(std::iter::once(name.to_ascii_lowercase()))
                {
                    remove_path_occ(&mut occurrences.constants, &key, path);
                }
            }
            RefKind::Method { name, .. }
            | RefKind::StaticMethod { name, .. }
            | RefKind::Property { name, .. }
            | RefKind::StaticProperty { name, .. }
            | RefKind::ClassConstant { name, .. } => {
                remove_path_occ(&mut occurrences.members, &name.to_ascii_lowercase(), path);
            }
            _ => {}
        }
    }
}

#[derive(Debug)]
pub struct ProjectIndex {
    pub(crate) files: HashMap<PathBuf, Arc<FileAnalysis>>,
    pub(crate) lookup: LookupMaps,
    occurrences: Occurrences,
    dirty: bool,
}

impl Default for ProjectIndex {
    fn default() -> Self {
        Self {
            files: HashMap::new(),
            lookup: LookupMaps::default(),
            occurrences: Occurrences::default(),
            dirty: true,
        }
    }
}

impl ProjectIndex {
    pub fn upsert(&mut self, path: PathBuf, analysis: Arc<FileAnalysis>) {
        if !self.dirty {
            let old = self.files.get(&path).cloned();
            if let Some(old) = old {
                remove_analysis(&mut self.lookup, &mut self.occurrences, &path, &old);
            }
            add_analysis(&mut self.lookup, &mut self.occurrences, &path, &analysis);
        }
        self.files.insert(path, analysis);
    }

    pub fn remove(&mut self, path: &Path) -> Option<Arc<FileAnalysis>> {
        let removed = self.files.remove(path);
        if !self.dirty {
            if let Some(old) = &removed {
                remove_analysis(&mut self.lookup, &mut self.occurrences, path, old);
            }
        }
        removed
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.files.contains_key(path)
    }

    pub fn get(&self, path: &Path) -> Option<&Arc<FileAnalysis>> {
        self.files.get(path)
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn files_iter(&self) -> impl Iterator<Item = (&PathBuf, &Arc<FileAnalysis>)> {
        self.files.iter()
    }

    pub fn ensure_lookup(&mut self) {
        if !self.dirty {
            return;
        }
        self.rebuild_lookup();
        self.dirty = false;
    }

    fn rebuild_lookup(&mut self) {
        let mut lookup = LookupMaps::default();
        let mut occurrences = Occurrences::default();
        for (path, analysis) in &self.files {
            add_analysis(&mut lookup, &mut occurrences, path, analysis);
        }
        self.lookup = lookup;
        self.occurrences = occurrences;
    }

    pub(crate) fn class_occurrences(&self, fqn: &str) -> &[Occurrence] {
        self.occurrences
            .classes
            .get(&fqn.to_ascii_lowercase())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub(crate) fn function_occurrences(&self, fqn: &str) -> &[Occurrence] {
        self.occurrences
            .functions
            .get(&fqn.to_ascii_lowercase())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub(crate) fn constant_occurrences(&self, fqn: &str) -> &[Occurrence] {
        self.occurrences
            .constants
            .get(&fqn.to_ascii_lowercase())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub(crate) fn member_occurrences(&self, name: &str) -> &[Occurrence] {
        self.occurrences
            .members
            .get(&name.to_ascii_lowercase())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn find_types(&self, fqn: &str) -> Vec<(PathBuf, TypeDecl)> {
        let Some(locs) = self.lookup.types.get(&fqn.to_ascii_lowercase()) else {
            return Vec::new();
        };
        locs.iter()
            .filter_map(|loc| {
                let analysis = self.files.get(&loc.path)?;
                analysis
                    .types
                    .get(loc.index)
                    .map(|ty| (loc.path.clone(), ty.clone()))
            })
            .collect()
    }

    pub fn find_type(&self, fqn: &str) -> Option<(PathBuf, TypeDecl)> {
        self.find_types(fqn).into_iter().next()
    }

    pub fn find_functions(&self, fqn: &str) -> Vec<(PathBuf, FunctionDecl)> {
        let Some(locs) = self.lookup.functions.get(&fqn.to_ascii_lowercase()) else {
            return Vec::new();
        };
        locs.iter()
            .filter_map(|loc| {
                let analysis = self.files.get(&loc.path)?;
                analysis
                    .functions
                    .get(loc.index)
                    .map(|function| (loc.path.clone(), function.clone()))
            })
            .collect()
    }

    pub fn find_function(&self, fqn: &str) -> Option<(PathBuf, FunctionDecl)> {
        self.find_functions(fqn).into_iter().next()
    }

    pub fn find_constants(&self, fqn: &str) -> Vec<(PathBuf, ConstDecl)> {
        let Some(locs) = self.lookup.constants.get(&fqn.to_ascii_lowercase()) else {
            return Vec::new();
        };
        locs.iter()
            .filter_map(|loc| {
                let analysis = self.files.get(&loc.path)?;
                analysis
                    .constants
                    .get(loc.index)
                    .map(|constant| (loc.path.clone(), constant.clone()))
            })
            .collect()
    }

    pub fn find_constant(&self, fqn: &str) -> Option<(PathBuf, ConstDecl)> {
        self.find_constants(fqn).into_iter().next()
    }

    pub fn find_by_short(&self, short: &str) -> Vec<(PathBuf, TypeDecl)> {
        let Some(locs) = self.lookup.types_by_short.get(&short.to_ascii_lowercase()) else {
            return Vec::new();
        };
        locs.iter()
            .filter_map(|loc| {
                let analysis = self.files.get(&loc.path)?;
                analysis
                    .types
                    .get(loc.index)
                    .map(|ty| (loc.path.clone(), ty.clone()))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_vendor_git_hidden_sensitive_and_extensions() {
        let root = Path::new("/proj");
        assert!(path_allowed(root, Path::new("/proj/src/App.php")));
        assert!(path_allowed(root, Path::new("/proj/src/App.phtml")));
        assert!(!path_allowed(root, Path::new("/proj/vendor/lib/X.php")));
        assert!(!path_allowed(
            root,
            Path::new("/proj/node_modules/pkg/X.php")
        ));
        assert!(!path_allowed(root, Path::new("/proj/.git/X.php")));
        assert!(!path_allowed(root, Path::new("/proj/.hidden/X.php")));
        assert!(!path_allowed(root, Path::new("/proj/src/.env.php")));
        assert!(!path_allowed(root, Path::new("/proj/src/.env.local.php")));
        assert!(!path_allowed(root, Path::new("/proj/src/credentials.json")));
        assert!(!path_allowed(root, Path::new("/proj/src/App.txt")));
        assert!(!text_allowed("hello\0world"));
        assert!(!text_allowed(&"a".repeat(MAX_FILE_BYTES as usize + 1)));
        assert!(text_allowed("<?php echo 1;"));
    }

    #[test]
    fn memory_source_respects_root() {
        let source = MemorySource::new();
        source.insert("/proj/a.php", "<?php");
        source.insert("/other/b.php", "<?php");
        let files = source.list_files(Path::new("/proj"));
        assert_eq!(files, vec![PathBuf::from("/proj/a.php")]);
    }
}
