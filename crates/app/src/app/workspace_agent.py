"""Private stdio protocol for CorvusIDE in WSL. Run with python3 -I -u."""
import ctypes
import json
import os
import select
import struct
import sys
import time

root = os.path.realpath(".")
ignored = {".git", "vendor", "target", "node_modules", ".idea", "build", "dist", ".cache"}
lib = ctypes.CDLL(None)
fd = lib.inotify_init1(os.O_NONBLOCK)
watches = {}
# IN_CLOSE_WRITE, MOVED_FROM/TO, CREATE, DELETE, DELETE_SELF, MOVE_SELF
mask = 0xFC8


def watch(path):
    if fd < 0:
        return
    for parent, dirs, _ in os.walk(path):
        if len(watches) >= 16000:
            break
        dirs[:] = [d for d in dirs if d not in ignored]
        wd = lib.inotify_add_watch(fd, os.fsencode(parent), mask)
        if wd >= 0:
            watches[wd] = parent


def events():
    data = os.read(fd, 65536)
    offset = 0
    kind = 0
    while offset < len(data):
        wd, flags, _, size = struct.unpack_from("iIII", data, offset)
        offset += 16
        name = os.fsdecode(data[offset:offset+size].rstrip(b"\0"))
        offset += size
        if flags & 0x8000:
            watches.pop(wd, None)
            continue
        if name in ignored:
            continue
        if flags & 0x40000000 and flags & 0x180 and wd in watches:
            path = os.path.join(watches[wd], name)
            if not os.path.islink(path):
                watch(path)
        kind = max(kind, 1 if flags & 8 else 2)
    return kind


def read(line):
    try:
        path = os.path.realpath(json.loads(line))
        if os.path.commonpath([root, path]) == root and os.path.isfile(path):
            with open(path, "rb") as file:
                buf = file.read(4194305)
                if len(buf) <= 4194304:
                    return buf.decode("utf-8")
    except (OSError, ValueError, TypeError):
        pass
    return None


def safe(name):
    if not name or os.path.isabs(name) or ".." in name.split("/"):
        raise ValueError("Invalid relative path")
    path = os.path.abspath(name)
    if os.path.commonpath([root, os.path.realpath(os.path.dirname(path))]) != root or path == root:
        raise ValueError("Outside workspace")
    return path


def entries(expanded):
    remaining = 5000
    def tree(folder):
        nonlocal remaining
        rows = []
        try:
            with os.scandir(folder) as listing:
                for entry in listing:
                    name = entry.name
                    if name in {"target", "node_modules", "vendor", "dist", "__pycache__"}:
                        continue
                    if name.startswith(".") and name.lower() != ".env" and not name.lower().startswith(".env."):
                        continue
                    if "\\" in name or not name.isprintable():
                        continue
                    if entry.is_symlink() and not entry.is_file():
                        continue
                    rows.append([name, entry.is_dir(), []])
                    if len(rows) >= remaining:
                        break
        except OSError:
            pass
        rows.sort(key=lambda row: (not row[1], row[0].lower()))
        remaining -= len(rows)
        for row in rows:
            path = os.path.join(folder, row[0])
            if remaining > 0 and row[1] and path in expanded:
                row[2] = tree(path)
        return rows
    return tree(root)


def list_files():
    """Return workspace-relative PHP candidates for the embedded engine."""
    result = []
    limit = 50000
    ignored_dirs = {
        ".git", "vendor", "node_modules", "target", "dist",
        ".idea", "build", ".cache", "__pycache__",
    }
    sensitive = {"id_rsa", "id_ed25519", "credentials.json", "auth.json"}
    extensions = (".php", ".phtml", ".php3", ".php4", ".php5")
    for parent, dirs, files in os.walk(root):
        dirs[:] = sorted(
            name for name in dirs
            if not name.startswith(".")
            and name not in ignored_dirs
            and not os.path.islink(os.path.join(parent, name))
        )
        for name in sorted(files):
            lower = name.lower()
            if name.startswith(".") or lower in sensitive or lower.endswith((".pem", ".key")):
                continue
            if not lower.endswith(extensions):
                continue
            path = os.path.join(parent, name)
            if os.path.islink(path) or not os.path.isfile(path):
                continue
            result.append(os.path.relpath(path, root).replace(os.sep, "/"))
            if len(result) >= limit:
                return result
    return result


def save(path, expected, text):
    import tempfile
    import stat
    def current():
        try:
            meta = os.lstat(path)
            if not stat.S_ISREG(meta.st_mode):
                raise ValueError("Not a regular file")
            with open(path, "rb") as f:
                return f.read(), stat.S_IMODE(meta.st_mode)
        except FileNotFoundError:
            return None, None
    data = text.encode("utf-8")
    before, mode = current()
    if data == before:
        return "ok"
    if before != (expected.encode("utf-8") if expected is not None else None):
        return "conflict"
    fd, tmp = tempfile.mkstemp(dir=os.path.dirname(path), prefix=".corvus-")
    try:
        with os.fdopen(fd,"wb") as stream:
            stream.write(data)
            stream.flush()
            if mode is not None:
                os.fchmod(fd, mode & 0o777)
            os.fsync(fd)
        if current()[0] != before:
            return "conflict"
        if before is None:
            os.link(tmp, path)
        else:
            os.replace(tmp, path)
        return "ok"
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)


def dispatch(line):
    request = json.loads(line)
    if isinstance(request, str):
        return read(line)
    op = request["op"]
    if op == "opencode_children":
        return child_status(request["parent"])
    if op == "tree":
        return entries({safe(name) for name in request["expanded"] if name})
    if op == "list":
        return list_files()
    path = safe(request["path"])
    if op == "stat":
        return {"exists": os.path.lexists(path), "dir": os.path.isdir(path), "file": os.path.isfile(path)}
    if op == "save":
        return save(path, request["expected"], request["text"])
    if op == "file":
        with open(path, "xb"):
            pass
    elif op == "folder":
        os.mkdir(path)
    elif op == "rename":
        source = safe(request["source"])
        libc = ctypes.CDLL(None, use_errno=True)
        if libc.renameat2(-100, os.fsencode(source), -100, os.fsencode(path), 1):
            raise OSError(os.strerror(ctypes.get_errno()))
    elif op == "delete":
        if request["dir"]:
            import shutil
            shutil.rmtree(path)
        else:
            os.unlink(path)
    else:
        raise ValueError("Unsupported operation")
    return "ok"


watch(root)
inputs = [0, fd] if fd >= 0 else [0]
pending = 0
deadline = 0
while True:
    ready, _, _ = select.select(inputs, [], [], max(0, deadline - time.monotonic()) if pending else None)
    if 0 in ready:
        line = sys.stdin.buffer.readline()
        if not line:
            break
        try:
            print(json.dumps(dispatch(line)))
        except Exception as error:
            print(json.dumps({"error": str(error)}))
    if fd in ready:
        if not pending:
            deadline = time.monotonic() + 0.3
        pending = max(pending, events())
    if pending and time.monotonic() >= deadline:
        print("tree" if pending == 2 else "write")
        pending = 0
