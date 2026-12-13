use super::*;
pub(super) fn command(root: &Path, program: &str) -> Result<std::process::Command, String> {
    #[allow(unused_mut)]
    let mut cmd = if let Some(map) = workspace::WslPathMap::from_unc(root) {
        workspace::wsl_command(
            &map,
            &map.unix_path(root).ok_or("Неверный путь WSL")?,
            program,
        )
    } else {
        let executable = match program {
            "python" | "python3" => crate::portable::dir("python").map(|d| d.join("python.exe")),
            _ => None,
        };
        let mut cmd =
            std::process::Command::new(executable.as_deref().unwrap_or_else(|| Path::new(program)));
        cmd.current_dir(root);
        cmd
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    Ok(cmd)
}
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::Stdio,
    sync::mpsc,
};
type Read = (Value, mpsc::Sender<Value>);
#[derive(Clone)]
pub(super) struct Agent {
    root: PathBuf,
    requests: mpsc::Sender<Read>,
}
impl Agent {
    fn spawn(root: PathBuf, events: smol::channel::Sender<bool>) -> Self {
        let (requests, queue) = mpsc::channel::<Read>();
        let dir = root.clone();
        std::thread::spawn(move || {
            let Ok(mut cmd) = command(&dir, "python3") else {
                return;
            };
            let Ok(mut proc) = cmd
                .args([
                    "-I",
                    "-u",
                    "-c",
                    concat!(
                        include_str!("opencode/child_status.py"),
                        include_str!("workspace_agent.py")
                    ),
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
            else {
                return;
            };
            let mut input = proc.stdin.take().unwrap();
            let output = proc.stdout.take().unwrap();
            let (send, answers) = mpsc::channel();
            std::thread::spawn(move || {
                for line in BufReader::new(output).lines().map_while(Result::ok) {
                    match line.as_str() {
                        "tree" | "write" => {
                            let _ = events.try_send(line == "tree");
                        }
                        _ => {
                            if send
                                .send(serde_json::from_str::<Value>(&line).unwrap_or(Value::Null))
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            });
            for (file, reply) in queue {
                if writeln!(input, "{}", serde_json::to_string(&file).unwrap()).is_err() {
                    break;
                }
                let Ok(answer) = answers.recv_timeout(Duration::from_secs(5)) else {
                    break;
                };
                let _ = reply.send(answer);
            }
            drop(input);
            let _ = proc.kill();
            let _ = proc.wait();
        });
        Self { root, requests }
    }
    pub(super) fn rel(&self, file: &Path) -> Option<String> {
        Some(
            file.strip_prefix(&self.root)
                .ok()?
                .to_str()?
                .replace(std::path::MAIN_SEPARATOR, "/"),
        )
    }
    // A missing receiver means the request was never sent. Once submitted,
    // a mutation must not be replayed after a lost response.
    pub(super) fn request(&self, request: Value) -> Option<std::io::Result<Value>> {
        let (reply, rx) = mpsc::channel();
        self.requests.send((request, reply)).ok()?;
        Some(
            rx.recv_timeout(Duration::from_secs(5))
                .map_err(|_| std::io::Error::other("WSL не подтвердил операцию"))
                .and_then(|v| {
                    if let Some(err) = v["error"].as_str() {
                        Err(std::io::Error::other(err.to_owned()))
                    } else {
                        Ok(v)
                    }
                }),
        )
    }
    pub(super) fn read(&self, file: &Path) -> Option<String> {
        self.request(json!(self.rel(file)?))?
            .ok()?
            .as_str()
            .map(str::to_owned)
    }
    pub(super) fn tree(&self, expanded: &HashSet<PathBuf>) -> Option<Vec<workspace::Entry>> {
        let names = expanded
            .iter()
            .filter_map(|p| self.rel(p))
            .collect::<Vec<_>>();
        let rows = self.request(json!({"op":"tree","expanded":names}))?.ok()?;
        workspace::remote_items(&self.root, expanded, &rows)
    }
    pub(super) fn save(
        &self,
        file: &Path,
        expected: Option<&[u8]>,
        text: &str,
    ) -> Option<std::io::Result<bool>> {
        let expected = expected.map(std::str::from_utf8).transpose().ok()?;
        self.request(json!({"op":"save","path":self.rel(file)?,"expected":expected,"text":text}))
            .map(|r| {
                r.and_then(|v| match v.as_str() {
                    Some("ok") => Ok(true),
                    Some("conflict") => Ok(false),
                    _ => Err(std::io::Error::other("Некорректный ответ агента")),
                })
            })
    }
}
impl IdeApp {
    pub(super) fn start_agent(&mut self, w: &Window, c: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        if self.path_map.is_none() {
            return;
        }
        let (events, rx) = smol::channel::bounded(32);
        self.agent = Some(Agent::spawn(root, events));
        let generation = self.project_generation;
        let handle = w.window_handle();
        c.spawn(async move |view, c| {
            while let Ok(mut tree) = rx.recv().await {
                while let Ok(more) = rx.try_recv() {
                    tree |= more
                }
                if view
                    .update(c, |a, c| {
                        if a.project_generation != generation {
                            return false;
                        }
                        if tree {
                            a.refresh_files(c)
                        }
                        a.check_disk(handle, c);
                        if a.sidebar_view == SidebarView::Changes {
                            a.git_refresh(c)
                        }
                        true
                    })
                    .ok()
                    != Some(true)
                {
                    break;
                }
            }
        })
        .detach()
    }
}
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::Agent;
    #[test]
    fn agent_tree_save_and_conflicts() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("test.php");
        let (send, _) = smol::channel::bounded(4);
        let agent = Agent::spawn(d.path().into(), send);
        assert!(agent.save(&file, None, "one").unwrap().unwrap());
        assert!(!agent.save(&file, Some(b"wrong"), "two").unwrap().unwrap());
        assert_eq!(agent.read(&file).as_deref(), Some("one"));
        assert!(agent.save(&file, Some(b"one"), "two").unwrap().unwrap());
        assert!(agent.tree(&Default::default()).is_some());
        assert!(
            agent
                .request(serde_json::json!({"op":"rename","source":"test.php","path":"new.php"}))
                .unwrap()
                .is_ok()
        );
        assert!(
            agent
                .request(serde_json::json!({"op":"file","path":"../escape"}))
                .unwrap()
                .is_err()
        );
        assert_eq!(
            agent.read(&d.path().join("new.php")).as_deref(),
            Some("two")
        );
    }
    #[test]
    fn agent_preserves_crlf_and_reports_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("привет.txt");
        std::fs::write(&file, "а\r\n").unwrap();
        let (send, rx) = smol::channel::bounded(4);
        let agent = Agent::spawn(dir.path().into(), send);
        assert_eq!(agent.read(&file).as_deref(), Some("а\r\n"));
        std::fs::write(dir.path().join("new"), "test").unwrap();
        for _ in 0..40 {
            if rx.try_recv() == Ok(true) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50))
        }
        panic!("no inotify event")
    }
}
