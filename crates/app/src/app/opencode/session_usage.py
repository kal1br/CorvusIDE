"""Read the last model step, not the cumulative session_v2 token counters."""
import base64
import gzip
import json
import os
import sqlite3
import sys
from contextlib import closing
from pathlib import Path


def context_limit(db, model):
    row = db.execute("""
        SELECT value FROM kv WHERE key LIKE 'models-dev:%:catalog'
        ORDER BY time_updated DESC LIMIT 1
    """).fetchone()
    if not row:
        return 0
    catalog = json.loads(gzip.decompress(base64.b64decode(json.loads(row[0])["base"])))
    for provider in catalog:
        if provider["info"]["id"] == model.get("providerID"):
            for entry in provider["models"]:
                if entry["id"] == model.get("id"):
                    return entry["limit"]["context"]
    return 0


def session_usage(db, session):
    row = db.execute("""
        SELECT json_extract(m.data, '$.tokens'),
               coalesce(s.model, json_extract(m.data, '$.model'))
        FROM session_message m JOIN session_v2 s ON s.id = m.session_id
        WHERE m.session_id = ? AND m.type = 'assistant'
          AND json_type(m.data, '$.tokens') = 'object'
        ORDER BY m.seq DESC LIMIT 1
    """, (session,)).fetchone()
    if not row:
        return None
    tokens = json.loads(row[0])
    cache = tokens.get("cache", {})
    used = sum(tokens.get(k, 0) for k in ("input", "output", "reasoning"))
    used += cache.get("read", 0) + cache.get("write", 0)
    if not used:
        return None
    try:
        limit = context_limit(db, json.loads(row[1] or "{}"))
    except (sqlite3.Error, ValueError, KeyError, TypeError, OSError, EOFError):
        limit = 0
    return used, limit


if __name__ == "__main__":
    data = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share")
    path = data / "opencode/opencode.db"
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=0.25)) as db:
        print(json.dumps(session_usage(db, sys.argv[1])))
