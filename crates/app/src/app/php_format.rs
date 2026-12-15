//! The embedded PHP engine does not format. Run `php-cs-fixer` as a fallback
//! on a private copy, so neither the original file nor unsaved edits are at
//! risk.
use super::workspace::{self, WslPathMap};
use corvus_core::project;
use std::{
    fs, io,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn run(mut command: Command, path: &Path) -> Result<String, String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Ошибка запуска форматтера: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) if status.success() => {
                return fs::read_to_string(path).map_err(|e| e.to_string());
            }
            Some(status) if status.code() == Some(127) => {
                return Err("В WSL не найден php-cs-fixer или PHP".into());
            }
            Some(status) => return Err(format!("PHP CS Fixer завершился с ошибкой ({status})")),
            None if start.elapsed() > Duration::from_secs(30) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("PHP CS Fixer не ответил за 30 секунд".into());
            }
            None => std::thread::sleep(Duration::from_millis(30)),
        }
    }
}

pub(super) fn format(map: &Option<WslPathMap>, root: &Path, text: &str) -> Result<String, String> {
    let error = |err: io::Error| format!("Не удалось создать временную копию: {err}");
    let dir = match map {
        Some(map) => tempfile::tempdir_in(map.windows_path("/tmp")),
        None => tempfile::tempdir(),
    }
    .map_err(error)?;
    let path = dir.path().join("buffer.php");
    fs::write(&path, text).map_err(error)?;
    let mut command = if let Some(map) = map {
        let unix_root = map.unix_path(root).ok_or("Недоступен путь WSL")?;
        workspace::wsl_command(map, &unix_root, "php-cs-fixer")
    } else {
        let tool = project::find_tool("php-cs-fixer")
            .or_else(|| project::find_tool("php-cs-fixer.exe"))
            .ok_or("Встроенный PHP-движок не форматирует. Установите php-cs-fixer в PATH")?;
        let mut command = Command::new(tool);
        command.current_dir(dir.path());
        command
    };
    command.args(["fix", "--quiet", "--using-cache=no", "--rules=@PSR12"]);
    if let Some(map) = map {
        command.arg(
            map.unix_path(&path)
                .ok_or("Недоступен временный файл WSL")?,
        );
    } else {
        command.arg(&path);
    }
    run(command, &path)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn only_returns_output_for_successful_formatter() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("buffer.php");
        fs::write(&path, "input").unwrap();
        let mut success = Command::new("sh");
        success
            .args(["-c", r#"printf formatted > "$1""#, "test"])
            .arg(&path);
        assert_eq!(run(success, &path).unwrap(), "formatted");
        assert!(run(Command::new("false"), &path).is_err());
    }
}
