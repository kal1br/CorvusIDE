//! Local language-server log next to `session.json`.
//!
//! Stderr and LSP protocol errors are valuable when a server crashes on Windows
//! (where GUI builds have no console). Lines are redacted before writing and
//! the file is rotated once it reaches [`LOG_MAX_BYTES`].
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const LOG_MAX_BYTES: u64 = 512 * 1024;

pub(super) fn path() -> Option<PathBuf> {
    super::session::config_path().map(|path| path.with_file_name("lsp.log"))
}

/// Append one event to the user's `lsp.log`; errors are ignored.
pub(super) fn log(tag: &str, message: &str, secret: Option<&str>) {
    if let Some(path) = path() {
        let _ = append(&path, LOG_MAX_BYTES, tag, message, secret);
    }
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

/// Remove newlines, secrets and excessive length so every event is one line.
pub(super) fn sanitize(message: &str, secret: Option<&str>) -> String {
    let mut clean = crate::app::ai_runtime::redact_secret(message, secret);
    if let Ok(env_secret) = std::env::var("IDE_AI_API_KEY") {
        let env_secret = env_secret.trim();
        if !env_secret.is_empty() {
            clean = clean.replace(env_secret, "***");
        }
    }
    clean.chars().take(500).collect()
}

pub(super) fn append(
    path: &Path,
    limit: u64,
    tag: &str,
    message: &str,
    secret: Option<&str>,
) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Ok(metadata) = fs::metadata(path)
        && metadata.len() >= limit
    {
        let rotated = path.with_file_name(format!(
            "{}.1",
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(path, &rotated);
    }
    let clean = sanitize(message, secret);
    let line = format!("ts={} tag={tag} {clean}\n", unix_ms());
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::{append, sanitize};
    use std::fs;

    #[test]
    fn redacts_secrets_and_rotates() {
        let dir = std::env::temp_dir().join(format!(
            "corvus-lsp-log-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lsp.log");
        let secret = "sk-super-secret";
        append(
            &path,
            80,
            "stderr",
            &format!("authorization: {secret}\nnext line"),
            Some(secret),
        )
        .unwrap();
        let first = fs::read_to_string(&path).unwrap();
        assert!(first.contains("***"));
        assert!(!first.contains(secret));
        assert_eq!(first.lines().count(), 1);
        assert_eq!(sanitize(secret, Some(secret)), "***");

        for _ in 0..5 {
            append(&path, 80, "stderr", "another long diagnostic line", None).unwrap();
        }
        assert!(path.is_file());
        assert!(path.with_file_name("lsp.log.1").is_file());
        assert!(fs::metadata(&path).unwrap().len() < 160);
        fs::remove_dir_all(dir).ok();
    }
}
