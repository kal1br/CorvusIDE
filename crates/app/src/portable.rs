//! The release PE ends in independently compressed component archives. Sizes
//! and digests are linked into the executable, never read from the overlay.
use corvus_core::project::{Language, ServerSpec};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Seek},
    path::{Path, PathBuf},
    sync::OnceLock,
};

#[derive(Deserialize)]
struct Identity {
    name: String,
    version: String,
}

#[derive(Deserialize)]
#[cfg(any(windows, test))]
struct Bundle {
    name: String,
    size: u64,
    sha256: String,
}

pub struct Component {
    pub name: String,
    pub version: String,
    pub dir: PathBuf,
}

static COMPONENTS: OnceLock<Vec<Component>> = OnceLock::new();

pub fn components() -> &'static [Component] {
    COMPONENTS.get().map_or(&[], Vec::as_slice)
}

pub fn dir(name: &str) -> Option<&'static Path> {
    components()
        .iter()
        .find(|c| c.name == name)
        .map(|c| c.dir.as_path())
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn inspect(dir: &Path, name: &str) -> io::Result<Identity> {
    let info: Identity = serde_json::from_slice(&fs::read(dir.join("component.json"))?)?;
    let files: &[&str] = match name {
        "go" => &["go/bin/go.exe", "go/src/runtime/runtime.go"],
        "gopls" => &["gopls.exe"],
        "php" => &["php.exe", "php8.dll", "ext/php_mbstring.dll"],
        "phpactor" => &["phpactor.phar", "phpactor.php"],
        "python" => &["python.exe", "_sqlite3.pyd"],
        "opencode" => &["opencode.exe"],
        _ => return Err(invalid("Неизвестный компонент")),
    };
    if info.name != name
        || info.version.is_empty()
        || !dir.join("linux.tar.gz").is_file()
        || files.iter().any(|f| !dir.join(f).is_file())
    {
        return Err(invalid("Неверный или неполный пакет"));
    }
    Ok(info)
}

fn checksum(mut input: impl Read) -> io::Result<String> {
    let mut sha = Sha256::new();
    io::copy(&mut input, &mut sha)?;
    Ok(format!("{:x}", sha.finalize()))
}

fn install(root: &Path, name: &str, hash: &str, mut input: impl Read) -> io::Result<Component> {
    let dest = root.join(format!("{name}-{}", &hash[..16]));
    if !dest.exists() {
        let temp = tempfile::tempdir_in(root)?;
        // Validate before unpacking executable code.
        let mut archive = tempfile::tempfile_in(root)?;
        io::copy(&mut input, &mut archive)?;
        archive.rewind()?;
        if checksum(&mut archive)? != hash {
            return Err(invalid("Контрольная сумма компонента не совпадает"));
        }
        archive.rewind()?;
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
        for entry in tar.entries()? {
            let mut entry = entry?;
            let kind = entry.header().entry_type();
            if !(kind.is_dir() || kind.is_file()) || !entry.unpack_in(temp.path())? {
                return Err(invalid("Недопустимый путь в пакете"));
            }
        }
        inspect(temp.path(), name)?;
        if name == "php" {
            let ext = dest.join("ext");
            fs::write(
                temp.path().join("php.ini"),
                format!(
                    "extension_dir = \"{}\"\nextension=mbstring\nextension=openssl\nextension=curl\nextension=fileinfo\nextension=pdo_sqlite\nextension=sqlite3\n",
                    ext.display()
                ),
            )?;
        }
        if let Err(error) = fs::rename(temp.path(), &dest)
            && !dest.exists()
        {
            return Err(error);
        }
    }
    let info = inspect(&dest, name)?;
    Ok(Component {
        name: info.name,
        version: info.version,
        dir: dest,
    })
}

pub fn update(name: &str, path: &Path) -> io::Result<String> {
    if path.extension().is_none_or(|e| e != "corvus") {
        return Err(invalid("Выберите доверенный пакет .corvus"));
    }
    let root = dir(name)
        .and_then(Path::parent)
        .ok_or_else(|| invalid("Нет каталога компонентов"))?;
    let mut file = File::open(path)?;
    let hash = checksum(&mut file)?;
    file.rewind()?;
    let component = install(root, name, &hash, file)?;
    let mut marker = tempfile::NamedTempFile::new_in(root)?;
    std::io::Write::write_all(&mut marker, format!("{name}-{}", &hash[..16]).as_bytes())?;
    marker.persist(root.join(format!("{name}.active")))?;
    Ok(component.version)
}

#[cfg(any(windows, test))]
fn unpack(
    mut exe: File,
    root: &Path,
    bundles: Vec<Bundle>,
    mut progress: impl FnMut(&str),
) -> io::Result<Vec<Component>> {
    fs::create_dir_all(root)?;
    let mut offset = exe.metadata()?.len();
    for item in &bundles {
        offset = offset
            .checked_sub(item.size)
            .ok_or_else(|| invalid("Неполная сборка CorvusIDE"))?;
    }
    let mut installed = Vec::new();
    for item in bundles {
        let name = &item.name;
        let active = fs::read_to_string(root.join(format!("{name}.active")))
            .ok()
            .filter(|s| {
                s.strip_prefix(&format!("{name}-"))
                    .is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            })
            .map(|s| root.join(s));
        let component = if let Some(dir) = active
            && let Ok(info) = inspect(&dir, name)
        {
            Component {
                name: info.name,
                version: info.version,
                dir,
            }
        } else {
            if !root.join(format!("{name}-{}", &item.sha256[..16])).is_dir() {
                progress(name);
            }
            exe.seek(io::SeekFrom::Start(offset))?;
            install(root, name, &item.sha256, (&mut exe).take(item.size))?
        };
        installed.push(component);
        offset += item.size;
    }
    Ok(installed)
}

#[cfg(windows)]
pub fn start(quiet: bool) -> io::Result<()> {
    use std::env;
    let bundles: Vec<Bundle> = serde_json::from_str(env!("CORVUS_BUNDLE"))?;
    if bundles.is_empty() || env::var_os("CORVUS_SYSTEM_TOOLS").is_some() {
        return Ok(());
    }
    let root =
        PathBuf::from(env::var_os("LOCALAPPDATA").ok_or_else(|| invalid("Нет LOCALAPPDATA"))?)
            .join("CorvusIDE/tools");
    let mut progress = None;
    let installed = unpack(File::open(env::current_exe()?)?, &root, bundles, |name| {
        if !quiet {
            let tx = progress.get_or_insert_with(progress_window);
            let _ = tx.send(name.to_owned());
        }
    })?;
    drop(progress);
    let mut paths: Vec<_> = installed
        .iter()
        .map(|c| {
            if c.name == "go" {
                c.dir.join("go/bin")
            } else {
                c.dir.clone()
            }
        })
        .collect();
    paths.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
    let path = env::join_paths(paths).map_err(io::Error::other)?;
    // Windows only, before GPUI starts. Changes are private to the IDE process.
    unsafe {
        env::set_var("PATH", path);
        if let Some(go) = installed.iter().find(|c| c.name == "go") {
            env::set_var("GOROOT", go.dir.join("go"));
        }
    }
    COMPONENTS.set(installed).ok();
    Ok(())
}

pub fn server(language: Language) -> Option<ServerSpec> {
    let path = |p: PathBuf| p.to_string_lossy().into_owned();
    match language {
        Language::Go => Some(ServerSpec {
            command: path(dir("gopls")?.join("gopls.exe")),
            args: vec![],
            language_id: "go".into(),
        }),
        Language::Php => {
            let php = dir("php")?;
            Some(ServerSpec {
                command: path(php.join("php.exe")),
                args: vec![
                    "-n".into(),
                    "-d".into(),
                    format!("extension_dir={}", php.join("ext").display()),
                    "-d".into(),
                    "extension=mbstring".into(),
                    "-d".into(),
                    "extension=openssl".into(),
                    path(dir("phpactor")?.join("phpactor.php")),
                    "language-server".into(),
                ],
                language_id: "php".into(),
            })
        }
        _ => None,
    }
}

pub fn wsl_args() -> Vec<String> {
    let Some(root) = dir("go").and_then(Path::parent) else {
        return Vec::new();
    };
    let mut args = vec![
        "/bin/sh".into(),
        "-c".into(),
        include_str!("portable-wsl.sh").into(),
        "corvus-tools".into(),
        root.display().to_string(),
    ];
    for name in ["go", "gopls", "php", "phpactor", "opencode", "python"] {
        args.push(
            dir(name)
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
    }
    args
}

#[cfg(windows)]
fn progress_window() -> std::sync::mpsc::Sender<String> {
    use std::{ptr::null_mut, sync::mpsc, time::Duration};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let (tx, rx) = mpsc::channel::<String>();
    // Keep the native message loop responsive while thousands of SDK files
    // are unpacked. GPUI has not started yet.
    std::thread::spawn(move || unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            windows_sys::core::w!("STATIC"),
            windows_sys::core::w!("CorvusIDE"),
            WS_POPUP | WS_DLGFRAME | WS_VISIBLE,
            (GetSystemMetrics(SM_CXSCREEN) - 420) / 2,
            (GetSystemMetrics(SM_CYSCREEN) - 100) / 2,
            420,
            100,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
        );
        if hwnd.is_null() {
            return;
        }
        // SS_CENTER | SS_CENTERIMAGE on the static text control.
        CreateWindowExW(
            0,
            windows_sys::core::w!("STATIC"),
            windows_sys::core::w!("CorvusIDE"),
            WS_CHILD | WS_VISIBLE | 0x0201,
            0,
            0,
            410,
            40,
            hwnd,
            null_mut(),
            null_mut(),
            null_mut(),
        );
        let label = CreateWindowExW(
            0,
            windows_sys::core::w!("STATIC"),
            null_mut(),
            WS_CHILD | WS_VISIBLE | 0x0201,
            0,
            40,
            410,
            40,
            hwnd,
            null_mut(),
            null_mut(),
            null_mut(),
        );
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            match rx.recv_timeout(Duration::from_millis(40)) {
                Ok(name) => {
                    let text: Vec<u16> = format!("Установка компонента {name}…\0")
                        .encode_utf16()
                        .collect();
                    SetWindowTextW(label, text.as_ptr());
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(_) => {}
            }
        }
        DestroyWindow(hwnd);
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn package() -> Vec<u8> {
        let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut archive = tar::Builder::new(gzip);
        for (path, data) in [
            ("component.json", r#"{"name":"gopls","version":"1"}"#),
            ("gopls.exe", "test"),
            ("linux.tar.gz", "linux"),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            archive
                .append_data(&mut header, path, data.as_bytes())
                .unwrap();
        }
        archive.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn reads_overlay_after_executable_and_reuses_version() {
        let root = tempfile::tempdir().unwrap();
        let data = package();
        let mut exe = tempfile::tempfile().unwrap();
        exe.write_all(b"MZ...").unwrap();
        exe.write_all(&data).unwrap();
        let load = || {
            vec![Bundle {
                name: "gopls".into(),
                size: data.len() as u64,
                sha256: checksum(data.as_slice()).unwrap(),
            }]
        };
        let items = unpack(exe.try_clone().unwrap(), root.path(), load(), |_| {}).unwrap();
        assert_eq!(items[0].version, "1");
        assert_eq!(fs::read(items[0].dir.join("gopls.exe")).unwrap(), b"test");
        unpack(exe, root.path(), load(), |_| panic!("unexpected reinstall")).unwrap();
    }

    #[test]
    fn corrupt_or_wrong_component_is_never_activated() {
        let root = tempfile::tempdir().unwrap();
        let data = package();
        let hash = checksum(data.as_slice()).unwrap();
        assert!(install(root.path(), "go", &hash, data.as_slice()).is_err());
        assert!(install(root.path(), "gopls", &hash, &data[1..]).is_err());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
}
