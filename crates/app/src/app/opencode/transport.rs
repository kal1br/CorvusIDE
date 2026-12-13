//! ACP uses one JSON-RPC message per line. All process and pipe I/O runs
//! outside GPUI. Dropping the sender closes stdin and ends the private agent.
use super::super::workspace::WslPathMap;
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub type Events = smol::channel::Receiver<Result<Value, String>>;

pub fn launch(root: &Path, map: Option<&WslPathMap>) -> Result<(String, Command), String> {
    let (cwd, mut command) = if let Some(map) = map {
        let cwd = map
            .unix_path(root)
            .ok_or("Не удалось определить путь проекта WSL")?;
        let mut command = Command::new("wsl.exe");
        // Project paths are arguments, never interpolated into shell code.
        let exe = std::env::var("CORVUS_WSL_OPENCODE").unwrap_or_else(|_| "opencode".into());
        let script = concat!(
            r#"export PATH="$HOME/.opencode/bin:$HOME/.local/bin:$HOME/.config/composer/vendor/bin:"#,
            r#"$HOME/.config/herd-lite/bin:$HOME/go/bin:$HOME/.local/go/bin:$PATH"; exec "$1" acp"#
        );
        if crate::portable::dir("opencode").is_some() {
            command = crate::workspace::wsl_command(map, &cwd, &exe);
            command.arg("acp");
        } else {
            command.current_dir("C:\\").args([
                "-d",
                &map.distro,
                "--cd",
                &cwd,
                "--exec",
                "/bin/sh",
                "-c",
                script,
                "corvus",
                &exe,
            ]);
        }
        (cwd, command)
    } else {
        let exe = if cfg!(windows) {
            "opencode.exe"
        } else {
            "opencode"
        };
        let path = std::env::var_os("CORVUS_OPENCODE")
            .map(std::path::PathBuf::from)
            .or_else(|| crate::portable::dir("opencode").map(|d| d.join(exe)))
            .or_else(|| {
                std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                    .map(|home| {
                        std::path::PathBuf::from(home)
                            .join(".opencode/bin")
                            .join(exe)
                    })
                    .filter(|p| p.is_file())
            })
            .or_else(|| corvus_core::project::find_in_path(exe))
            .ok_or("OpenCode не найден. Укажите путь к CLI в CORVUS_OPENCODE")?;
        let mut command = Command::new(path);
        command.arg("acp").current_dir(root);
        (root.display().to_string(), command)
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    Ok((cwd, command))
}

pub fn start(mut command: Command) -> (mpsc::Sender<Value>, Events) {
    let (write, requests) = mpsc::channel::<Value>();
    let (events, read) = smol::channel::bounded(256);
    thread::spawn(move || {
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                let _ = events.send_blocking(Err(format!("Не удалось запустить OpenCode: {e}")));
                return;
            }
        };
        let stdout = child.stdout.take().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let reader = events.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else {
                    break;
                };
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(value) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if reader.send_blocking(Ok(value)).is_err() {
                    return;
                }
            }
            let error = "OpenCode завершил работу. Проверьте opencode acp в терминале проекта.";
            let _ = reader.send_blocking(Err(error.into()));
        });
        for value in requests {
            let result = serde_json::to_writer(&mut stdin, &value)
                .map_err(io::Error::other)
                .and_then(|_| stdin.write_all(b"\n"))
                .and_then(|_| stdin.flush());
            if result.is_err() {
                break;
            }
        }
        drop(stdin);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
    });
    (write, read)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wsl_directory_is_a_literal_argument() {
        let map = WslPathMap::from_unc(Path::new(r"\\wsl.localhost\Ubuntu\home\user")).unwrap();
        let (cwd, cmd) = launch(
            Path::new(r"\\wsl.localhost\Ubuntu\home\user\my project"),
            Some(&map),
        )
        .unwrap();
        assert_eq!(cwd, "/home/user/my project");
        assert!(cmd.get_args().any(|arg| arg == cwd.as_str()));
    }
}
