use super::*;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdout};
pub(super) struct Snapshot {
    process: Child,
    stream: BufReader<ChildStdout>,
    pub partial: bool,
}
impl Drop for Snapshot {
    fn drop(&mut self) {
        self.process.stdin.take();
        if self.process.try_wait().ok().flatten().is_none() {
            let _ = self.process.kill();
        }
        let _ = self.process.wait();
    }
}
impl Snapshot {
    pub fn start(root: &Path) -> Option<Self> {
        let mut process = debugger::python(root, include_str!("review_snapshot.py"))
            .ok()?
            .spawn()
            .ok()?;
        let mut stream = BufReader::new(process.stdout.take()?);
        let mut header = String::new();
        stream.read_line(&mut header).ok()?;
        if !matches!(header.trim(), "ready" | "partial") {
            let _ = process.kill();
            let _ = process.wait();
            return None;
        }
        Some(Self {
            process,
            stream,
            partial: header.trim() == "partial",
        })
    }
    pub fn finish(mut self, root: &Path) -> Vec<(PathBuf, Option<String>, Option<String>)> {
        if self
            .process
            .stdin
            .take()
            .is_none_or(|mut s| writeln!(s, "finish").is_err())
        {
            return vec![];
        }
        let mut results = vec![];
        for line in (&mut self.stream).lines().map_while(Result::ok) {
            let Ok((name, old, new)) =
                serde_json::from_str::<(String, Option<String>, Option<String>)>(&line)
            else {
                continue;
            };
            if name.contains('\\')
                || !Path::new(&name)
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                continue;
            }
            let path = root.join(name);
            if !opencode::sensitive(&path) {
                results.push((path, old, new))
            }
        }
        results
    }
}
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::Snapshot;
    use std::fs;
    #[test]
    fn captures_closed_created_and_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        for file in ["a", "b", ".env", "auth.json"] {
            fs::write(r.join(file), "old").unwrap()
        }
        let snapshot = Snapshot::start(r).unwrap();
        fs::remove_file(r.join("a")).unwrap();
        for f in ["b", "c", ".env", "auth.json"] {
            fs::write(r.join(f), "new").unwrap()
        }
        let rows = snapshot.finish(r);
        assert_eq!(rows.len(), 3);
        assert!(rows[0].2.is_none());
        assert_eq!(rows[1].1.as_deref(), Some("old"));
        assert!(rows[2].1.is_none());
    }
}
