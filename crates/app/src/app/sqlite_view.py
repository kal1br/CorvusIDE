"""One bounded, read-only view over a SQLite file."""
import json
import pathlib
import sqlite3
import sys
import time

def cell(value):
    if value is None:
        return "NULL"
    if isinstance(value, bytes):
        return f"BLOB ({len(value)})"
    s = str(value)
    return s[:512] + ("…" if len(s) > 512 else "")


def query(req):
    path = pathlib.Path(req["file"]).resolve(strict=True)
    if not path.is_file():
        raise ValueError("Укажите файл базы данных")
    db = sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=1)
    db.execute("PRAGMA query_only=ON")
    db.execute("PRAGMA trusted_schema=OFF")
    if hasattr(db, "setlimit"):
        db.setlimit(sqlite3.SQLITE_LIMIT_LENGTH, 16 * 1024 * 1024)
    deadline = time.monotonic() + 4
    db.set_progress_handler(lambda: int(time.monotonic() > deadline), 5000)
    names = [row[0] for row in db.execute(
        "SELECT name FROM sqlite_master WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%' ORDER BY name LIMIT 500")]
    db.set_authorizer(lambda op, *_: sqlite3.SQLITE_OK if op in
                      (sqlite3.SQLITE_READ, sqlite3.SQLITE_SELECT, sqlite3.SQLITE_FUNCTION, sqlite3.SQLITE_RECURSIVE)
                      else sqlite3.SQLITE_DENY)
    sql = req["sql"].strip().rstrip(";")
    if not sql:
        if not names:
            return dict(tables=[], columns=[], rows=[], more=False)
        sql = 'SELECT * FROM "' + names[0].replace('"','""') + '"'
    cursor = db.execute("SELECT * FROM (\n" + sql + "\n) LIMIT 51 OFFSET ?", (req["page"] * 50,))
    columns = [c[0] for c in cursor.description]
    if len(columns) > 100:
        raise ValueError("Выберите до 100 столбцов")
    rows = [[cell(v) for v in row] for row in cursor]
    return dict(tables=names, columns=columns, rows=rows[:50], more=len(rows)>50)


try:
    print(json.dumps(query(json.load(sys.stdin))))
except Exception as error:
    print(json.dumps({"error":str(error)}))
