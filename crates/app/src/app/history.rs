//! Optional saved revisions, separate from crash recovery and session metadata.
use super::{opencode, session};
use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, Write},
    path::{Path, PathBuf},
};

const LIMIT: usize = 32;
pub(super) fn allowed(path: &Path, text: &str) -> bool {
    text.len() <= 512 * 1024 && !opencode::sensitive(path)
}

pub(super) fn directory(root: &Path) -> Option<PathBuf> {
    let mut hash = DefaultHasher::new();
    root.hash(&mut hash);
    Some(
        session::config_path()?
            .with_file_name("history")
            .join(format!("{:016x}", hash.finish())),
    )
}

fn files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = vec![];
    for item in fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        if path.extension().is_some_and(|ext| ext == "revision") && item.file_type()?.is_file() {
            files.push(path);
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    Ok(files)
}

pub(super) fn record(dir: &Path, path: &Path, text: &str) -> io::Result<()> {
    if !allowed(path, text) {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, &(path, text))?;
    tmp.flush()?;
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = format!(
        "{time:032}-{}.revision",
        tmp.path()
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| std::borrow::Cow::Borrowed("revision"))
    );
    tmp.persist_noclobber(dir.join(name))?;
    for old in files(dir)?.into_iter().skip(LIMIT) {
        fs::remove_file(old)?;
    }
    Ok(())
}

pub(super) fn load(dir: &Path, path: &Path) -> Vec<String> {
    if opencode::sensitive(path) {
        return vec![];
    }
    files(dir)
        .unwrap_or_default()
        .into_iter()
        .take(LIMIT)
        .filter_map(|file| {
            if fs::metadata(&file).ok()?.len() > 4 * 1024 * 1024 {
                return None;
            }
            let (saved, text): (PathBuf, String) =
                serde_json::from_slice(&fs::read(file).ok()?).ok()?;
            (saved == path && allowed(path, &text)).then_some(text)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_is_bounded_filtered_and_separate_from_project_files() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("history");
        let p = d.path().join("a.go");
        for i in 0..35 {
            record(&dir, &p, &i.to_string()).unwrap();
        }
        record(&dir, Path::new(".env"), "secret").unwrap();
        record(&dir, Path::new("x.key"), "key").unwrap();
        record(&dir, &p, &"x".repeat(512 * 1024 + 1)).unwrap();
        assert_eq!(files(&dir).unwrap().len(), LIMIT);
        assert_eq!(load(&dir, &p).len(), LIMIT);
        assert!(load(&dir, Path::new("b.go")).is_empty());
        assert!(!p.exists());
    }
}
