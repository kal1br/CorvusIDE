# ACP replays the status at delegation time, even for finished tasks.
def child_status(parent):
    import os
    import sqlite3
    from contextlib import closing
    from pathlib import Path

    data = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share")
    path = data / "opencode/opencode.db"
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=0.25)) as db:
        # time_suspended may be set while another OpenCode process is still streaming.
        return {key: (state, duration) for key, state, duration in db.execute("""
            SELECT id, CASE
                WHEN time_busy IS NOT NULL AND (time_idle IS NULL OR time_busy > time_idle)
                    THEN 'running'
                WHEN idle_outcome = 'succeeded' THEN 'completed'
                ELSE coalesce(idle_outcome, 'idle')
            END,
                max(0, (CASE WHEN time_busy IS NOT NULL AND (time_idle IS NULL OR time_busy > time_idle)
                    THEN cast(strftime('%s','now') AS INTEGER) * 1000 ELSE time_idle END
                    - time_created) / 1000)
            FROM session_v2 WHERE parent_id = ?
        """, (parent,))}

