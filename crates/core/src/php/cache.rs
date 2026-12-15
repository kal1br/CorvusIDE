//! Versioned persistent index cache stored as JSON on disk.
//!
//! The cache is keyed by the workspace root (stable FNV-1a hash of the
//! normalized root path) and format version, so different projects never share
//! entries. Writes are atomic (temp file in the same directory + rename) and
//! loading is tolerant: a corrupt file, an unknown version or a different root
//! simply results in a cold index.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::php::index::FileFingerprint;
use crate::php::model::FileAnalysis;

/// Bump when the serialized model or the cache layout changes.
pub const CACHE_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CacheEntry {
    pub path: PathBuf,
    pub fingerprint: FileFingerprint,
    pub analysis: FileAnalysis,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CacheFile {
    pub version: u32,
    pub root: String,
    pub entries: Vec<CacheEntry>,
}

fn root_key(root: &Path) -> String {
    root.to_string_lossy().replace('\\', "/")
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Path of the cache file for `root` inside `cache_dir`.
pub fn cache_path(cache_dir: &Path, root: &Path) -> PathBuf {
    let hash = fnv1a(root_key(root).as_bytes());
    cache_dir.join(format!("php-index-v{CACHE_VERSION}-{hash:016x}.json"))
}

/// Load the cache for `root`. Returns `None` for missing, corrupt, mismatched
/// version or mismatched root files.
pub fn load_cache(cache_dir: &Path, root: &Path) -> Option<CacheFile> {
    let path = cache_path(cache_dir, root);
    let data = std::fs::read_to_string(path).ok()?;
    let file: CacheFile = serde_json::from_str(&data).ok()?;
    if file.version != CACHE_VERSION || file.root != root_key(root) {
        return None;
    }
    Some(file)
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Atomically write `entries` as the cache for `root`.
pub fn save_cache(
    cache_dir: &Path,
    root: &Path,
    mut entries: Vec<CacheEntry>,
) -> std::io::Result<()> {
    std::fs::create_dir_all(cache_dir)?;
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let file = CacheFile {
        version: CACHE_VERSION,
        root: root_key(root),
        entries,
    };
    let bytes = serde_json::to_vec(&file)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let path = cache_path(cache_dir, root);
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_name = format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("php-index"),
        std::process::id(),
        seq
    );
    let temp_path = cache_dir.join(temp_name);
    std::fs::write(&temp_path, bytes)?;
    if let Err(error) = std::fs::rename(&temp_path, &path) {
        // Windows can refuse to overwrite an existing destination in some
        // situations; retry after removing it, otherwise clean the temp file.
        let retry =
            std::fs::remove_file(&path).is_ok() && std::fs::rename(&temp_path, &path).is_ok();
        if !retry {
            let _ = std::fs::remove_file(&temp_path);
            return Err(error);
        }
    }
    Ok(())
}
