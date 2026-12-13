"""Build offline CorvusIDE component archives and append them to a linked PE."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile

HERE = Path(__file__).resolve().parent
CACHE = HERE.parents[1] / "target/portable"
CACHE.mkdir(parents=True, exist_ok=True)
os.chdir(CACHE)
VERSIONS = {
    "go": "1.27.5", "gopls": "0.24.0", "php": "8.4.28 / 8.4.23",
    "phpactor": "2026.11.22.0", "opencode": "2.5.1", "python": "3.13.9 / 3.13.18",
}


def digest(path):
    with open(path, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def fetch():
    for line in (HERE / "sources.lock").read_text().splitlines():
        sha, name, url = line.split()
        if Path(name).exists() and digest(name) == sha:
            continue
        tmp = name + ".part"
        subprocess.run(["curl", "-fsSL", "--retry", "3", "-o", tmp, url], check=True)
        if digest(tmp) != sha:
            raise ValueError(f"SHA256 mismatch for {name}")
        os.replace(tmp, name)


def build_gopls():
    # Use the pinned SDK and Go's module checksum database for both targets.
    sdk = CACHE / "sdk" / VERSIONS["go"]
    if not (sdk / "go/bin/go").exists():
        with tarfile.open(f"go{VERSIONS['go']}.linux-amd64.tar.gz") as t:
            t.extractall(sdk, filter="data")
    go = sdk / "go/bin/go"
    env = dict(os.environ, GOROOT=str(sdk / "go"), GOPATH=str(CACHE / "gopath"),
               GOBIN="", CGO_ENABLED="0", GOARCH="amd64", GOTOOLCHAIN="local")
    for system, name in [("linux", "gopls"), ("windows", "windows_amd64/gopls.exe")]:
        subprocess.run([go, "install", "-trimpath", "-ldflags=-s -w",
                        "golang.org/x/tools/gopls@v" + VERSIONS["gopls"]],
                       env=dict(env, GOOS=system), check=True)
        shutil.copy2(CACHE / "gopath/bin" / name, Path(name).name)
    shutil.copyfile(CACHE / "gopath/pkg/mod/golang.org/x/tools" /
                    ("gopls@v" + VERSIONS["gopls"]) / "LICENSE", "gopls-license")


def make_component(name, root):
    linux = root / "linux.tar.gz"
    if name in ("go", "php", "python", "opencode"):
        stem = {"go": f"go{VERSIONS['go']}.windows-amd64",
                "opencode": "opencode-windows-x64-baseline"}.get(name, name)
        with zipfile.ZipFile(stem + ".zip") as z:
            z.extractall(root)
        src = {"go": f"go{VERSIONS['go']}.linux-amd64",
               "opencode": "opencode-linux-x64-baseline"}.get(name, name)
        shutil.copyfile(src + ".tar.gz", linux)
        if name == "php":
            with zipfile.ZipFile("python.zip") as z:
                for dll in ("vcruntime140.dll", "vcruntime140_1.dll"):
                    z.extract(dll, root)
    else:
        if name == "gopls":
            build_gopls()
            shutil.copyfile("gopls.exe", root / "gopls.exe")
            binary = "gopls"
        else:
            shutil.copyfile("phpactor.phar", root / "phpactor.phar")
            shutil.copyfile(HERE / "phpactor.php", root / "phpactor.php")
            binary = "phpactor.phar"
        with tarfile.open(linux, "w:gz") as t:
            t.add(binary)
    if Path(name + "-license").exists():
        shutil.copyfile(name + "-license", root / "LICENSE")
    (root / "component.json").write_text(json.dumps({"name": name, "version": VERSIONS[name]}))
    with tarfile.open(name + ".tmp", "w:gz", compresslevel=2) as t:
        for path in sorted(root.iterdir()):
            t.add(path, arcname=path.name)


def prepare():
    stamp = hashlib.sha256(b"".join(p.read_bytes() for p in sorted(HERE.iterdir())
                                   if p.is_file())).hexdigest()
    manifest = Path("manifest.json")
    if manifest.exists() and Path("stamp").exists() and Path("stamp").read_text() == stamp:
        if all(Path(row["name"] + ".corvus").is_file() and
               digest(row["name"] + ".corvus") == row["sha256"]
               for row in json.loads(manifest.read_text())):
            return
    fetch()
    rows = []
    for name, version in VERSIONS.items():
        print("Packaging", name, flush=True)
        with tempfile.TemporaryDirectory(dir=CACHE) as d:
            make_component(name, Path(d))
        path = Path(name + ".corvus")
        os.replace(name + ".tmp", path)
        rows.append(dict(name=name, version=version, size=path.stat().st_size, sha256=digest(path)))
    manifest.write_text(json.dumps(rows))
    Path("stamp").write_text(stamp)


if __name__ == "__main__":
    if len(sys.argv) == 1:
        prepare()
    else:
        with open("CorvusIDE.tmp", "wb") as out:
            for path in [sys.argv[1]] + [name + ".corvus" for name in VERSIONS]:
                with open(path, "rb") as src:
                    shutil.copyfileobj(src, out)
        os.replace("CorvusIDE.tmp", "CorvusIDE.exe")
