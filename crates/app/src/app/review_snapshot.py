"""Hold a bounded workspace snapshot locally for one OpenCode turn."""
import json
import os
import pathlib
import sys
import time

root = pathlib.Path.cwd()
ignored = {"vendor", "target", "node_modules", "dist", "build", "__pycache__", "storage"}
secret = {"auth.json", "credentials.json", "id_rsa", "id_ed25519"}
limit = 1024 * 1024


def snapshot():
    data = {}
    seen = set()
    budget = 32 * limit
    until = time.monotonic() + 2
    complete = True
    for parent, dirs, files in os.walk(root):
        dirs[:] = sorted(d for d in dirs if not d.startswith(".") and d not in ignored)
        for name in sorted(files):
            if time.monotonic() > until or len(seen) > 25000:
                return data, seen, False
            if name.startswith(".") or name.lower() in secret or name.lower().endswith((".key", ".pem")):
                continue
            path = pathlib.Path(parent, name)
            rel = path.relative_to(root).as_posix()
            seen.add(rel)
            try:
                if path.is_symlink() or not path.is_file() or path.stat().st_size > limit:
                    continue
                with path.open("rb") as f:
                    buf = f.read(limit + 1)
                if len(buf) > limit or b"\0" in buf:
                    continue
                if len(buf) > budget:
                    complete = False
                    continue
                data[rel] = buf.decode("utf8")
                budget -= len(buf)
            except (OSError, UnicodeError):
                continue
    return data, seen, complete


old, seen, complete = snapshot()
print("ready" if complete else "partial", flush=True)
if sys.stdin.readline():
    new, current, full = snapshot()
    for path in sorted(set(old) | set(new)):
        if path not in old and (not complete or path in seen):
            continue
        if path not in new and (not full or path in current or os.path.lexists(path)):
            continue
        if old.get(path) != new.get(path):
            print(json.dumps([path, old.get(path), new.get(path)], ensure_ascii=True))
