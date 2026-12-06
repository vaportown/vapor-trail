"""Local SQLite index for native agent exchange and usage records."""

import hashlib
import json
import math
import os
import re
import sqlite3
import stat
import sys
import tempfile
from datetime import date, datetime, timezone
from pathlib import Path

from .parser import Decoder, MAIL_PATH, key, session_key

VERSION = 5
PARSER_REVISION = 4
LINE_LIMIT = 16 * 1024 * 1024
ANCHOR = 256
PROVIDERS = {"codex": "openai", "claude": "anthropic", "antigravity": "google"}
SCHEMA = """
CREATE TABLE IF NOT EXISTS sources (
 src TEXT PRIMARY KEY, harness TEXT NOT NULL, sid TEXT, session_key TEXT, parent TEXT,
 kind TEXT, project TEXT, account TEXT, state TEXT NOT NULL DEFAULT '{}', cursor INTEGER NOT NULL DEFAULT 0,
 dev TEXT, inode TEXT, size INTEGER, mtime TEXT, anchor TEXT, head TEXT, keep_text INTEGER NOT NULL DEFAULT 0,
 active INTEGER NOT NULL DEFAULT 0, skipped INTEGER NOT NULL DEFAULT 0, complete_rows INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS src_sid ON sources(sid,active);
CREATE INDEX IF NOT EXISTS src_public ON sources(session_key,active);
CREATE INDEX IF NOT EXISTS src_parent ON sources(parent,active);
CREATE INDEX IF NOT EXISTS src_payer ON sources(account,sid) WHERE account IS NOT NULL;
CREATE TABLE IF NOT EXISTS exchanges (
 src TEXT NOT NULL REFERENCES sources(src) ON DELETE CASCADE, id TEXT NOT NULL, native_turn TEXT,
 started REAL NOT NULL, ended REAL NOT NULL, status TEXT NOT NULL, prompt TEXT, final TEXT,
 words INTEGER NOT NULL DEFAULT 0, chars INTEGER NOT NULL DEFAULT 0, blocked INTEGER NOT NULL DEFAULT 0, model TEXT, effort TEXT, service_tier TEXT, speed TEXT,
 PRIMARY KEY(src,id));
CREATE INDEX IF NOT EXISTS exchange_id ON exchanges(id);
CREATE INDEX IF NOT EXISTS exchange_start ON exchanges(started,id);
CREATE INDEX IF NOT EXISTS exchange_turn ON exchanges(src,native_turn,started);
CREATE TABLE IF NOT EXISTS calls (
 src TEXT NOT NULL REFERENCES sources(src) ON DELETE CASCADE, exchange_id TEXT NOT NULL, call_id TEXT NOT NULL,
 model TEXT NOT NULL, timestamp REAL NOT NULL, input INTEGER NOT NULL, cache_read INTEGER NOT NULL,
 cache_write INTEGER NOT NULL, output INTEGER NOT NULL, reasoning INTEGER, cache_write_5m INTEGER,
 cache_write_1h INTEGER, root_turn TEXT, method TEXT NOT NULL, effort TEXT, service_tier TEXT, speed TEXT, PRIMARY KEY(src,call_id));
CREATE INDEX IF NOT EXISTS call_exchange ON calls(exchange_id,src,method);
CREATE INDEX IF NOT EXISTS call_root ON calls(root_turn,timestamp);
CREATE INDEX IF NOT EXISTS call_time ON calls(timestamp,src);
CREATE INDEX IF NOT EXISTS call_source_time ON calls(src,timestamp);
CREATE INDEX IF NOT EXISTS call_identity ON calls(call_id,src);
CREATE TABLE IF NOT EXISTS tools (
 src TEXT NOT NULL REFERENCES sources(src) ON DELETE CASCADE, exchange_id TEXT NOT NULL, tool_id TEXT NOT NULL,
 name TEXT NOT NULL, started REAL NOT NULL, ended REAL, status TEXT NOT NULL, PRIMARY KEY(src,tool_id));
CREATE INDEX IF NOT EXISTS tool_exchange ON tools(exchange_id,src);
CREATE INDEX IF NOT EXISTS tool_time ON tools(started,src);
CREATE TABLE IF NOT EXISTS billing_windows (
 session TEXT NOT NULL, account TEXT NOT NULL, start REAL NOT NULL, end REAL NOT NULL,
 CHECK (end>start), PRIMARY KEY(session,start,end,account));
CREATE INDEX IF NOT EXISTS billing_windows_payer ON billing_windows(account,session);
CREATE TABLE IF NOT EXISTS native_meter_segments (
 src TEXT NOT NULL REFERENCES sources(src) ON DELETE CASCADE, bucket TEXT NOT NULL,
 first_at REAL NOT NULL, last_at REAL NOT NULL, reset INTEGER NOT NULL, used REAL NOT NULL, plan TEXT,
 window_minutes INTEGER, PRIMARY KEY(src,bucket,first_at));
CREATE INDEX IF NOT EXISTS native_meter_recent ON native_meter_segments(last_at,src);
CREATE INDEX IF NOT EXISTS native_meter_first ON native_meter_segments(first_at,src);
CREATE INDEX IF NOT EXISTS native_meter_source_clock ON native_meter_segments(src,last_at);
CREATE VIEW IF NOT EXISTS trail_native_meters AS
 WITH points AS (
  SELECT src,bucket,first_at AS at,reset,used,plan,window_minutes FROM native_meter_segments
  UNION ALL SELECT src,bucket,last_at AS at,reset,used,plan,window_minutes FROM native_meter_segments WHERE last_at!=first_at)
 SELECT 'openai' AS provider,
 coalesce((SELECT w.account FROM billing_windows w WHERE w.session=s.sid AND w.start<=p.at AND p.at<w.end LIMIT 1),
          s.account) AS account,p.bucket,p.at,p.reset,p.used,p.plan,s.sid AS session_id,p.window_minutes
 FROM points p JOIN sources s ON p.src=s.src AND s.active=1;
CREATE VIEW IF NOT EXISTS trail_exchanges AS
 SELECT e.id,s.sid AS session_id,s.session_key,s.harness,s.kind,s.parent AS parent_session,e.native_turn,
 e.started,e.ended,e.status,e.words,e.chars,s.project,e.model,e.effort,e.service_tier,e.speed FROM exchanges e
 JOIN sources s ON s.src=e.src WHERE s.active=1 AND e.blocked=0;
CREATE VIEW IF NOT EXISTS trail_usage AS
 SELECT c.exchange_id,c.call_id,c.model,c.timestamp,
 coalesce((SELECT w.account FROM billing_windows w WHERE w.session=s.sid
           AND w.start<=c.timestamp AND w.end>c.timestamp LIMIT 1),s.account) AS account,c.input,c.cache_read,c.cache_write,c.output,
 c.reasoning,c.cache_write_5m,c.cache_write_1h,
 CASE s.harness WHEN 'codex' THEN 'openai' WHEN 'claude' THEN 'anthropic' WHEN 'antigravity' THEN 'google' END AS provider,
 c.root_turn,c.method,c.effort,c.service_tier,c.speed FROM calls c JOIN sources s ON s.src=c.src AND s.active=1
 JOIN exchanges e ON e.src=c.src AND e.id=c.exchange_id AND e.blocked=0
 WHERE (c.method NOT IN ('total_delta','last_call') OR NOT EXISTS
 (SELECT 1 FROM calls r WHERE r.exchange_id=c.exchange_id AND r.src=c.src AND r.method='receipt'))
 AND (c.method NOT IN ('receipt','message') OR NOT EXISTS (
 SELECT 1 FROM calls other JOIN sources os ON os.src=other.src AND os.active=1
 WHERE other.call_id=c.call_id AND other.src!=c.src AND
 (other.timestamp<c.timestamp OR (other.timestamp=c.timestamp AND other.src<c.src))));
CREATE VIEW IF NOT EXISTS trail_tools AS
 SELECT t.exchange_id,t.tool_id,t.name,t.started,t.ended,t.status FROM tools t
 JOIN sources s ON s.src=t.src AND s.active=1 JOIN exchanges e ON e.src=t.src AND e.id=t.exchange_id AND e.blocked=0;
"""


APPLICATION_ID = 0x54524C31


def migrate(db):
    db.execute("BEGIN IMMEDIATE")
    try:
        for table in ("calls", "exchanges"):
            columns = {r[1] for r in db.execute(f"PRAGMA table_info({table})")}
            if columns:
                for field in ("effort", "service_tier", "speed"):
                    if field not in columns:
                        db.execute(f"ALTER TABLE {table} ADD COLUMN {field} TEXT")
        db.execute("DROP VIEW IF EXISTS trail_usage")
        db.execute("DROP VIEW IF EXISTS trail_exchanges")
        for sql in SCHEMA.split(";"):
            if sql.strip():
                db.execute(sql)
        db.execute(f"PRAGMA application_id={APPLICATION_ID}")
        db.execute(f"PRAGMA user_version={VERSION}")
        db.commit()
    except BaseException:
        db.rollback()
        raise


def create_database(path):
    # Never expose an uninitialized destination or replace a concurrent creator.
    fd, stage = tempfile.mkstemp(prefix=".trail-init-", dir=path.parent)
    os.close(fd)
    try:
        fresh = sqlite3.connect(stage)
        try:
            migrate(fresh)
        finally:
            fresh.close()
        try:
            os.link(stage, path)
        except FileExistsError:
            pass
    finally:
        os.unlink(stage)


def open_db(path):
    """Recognize a Trail database before permitting any SQLite writes or chmod."""
    memory = str(path) == ":memory:"
    if not memory:
        path = Path(path).expanduser()
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        try:
            info = path.lstat()
        except FileNotFoundError:
            create_database(path)
            info = path.lstat()
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid():
            raise ValueError("Trail database must be an owner-controlled regular file")
        # Check the permanent header without opening an unrelated SQLite database,
        # which could otherwise recover its journal or create WAL sidecars.
        with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW), "rb") as handle:
            header = handle.read(100)
        if (
            len(header) != 100
            or not header.startswith(b"SQLite format 3\0")
            or int.from_bytes(header[68:72], "big") != APPLICATION_ID
        ):
            raise ValueError("Existing file is not a Trail database")
    db = sqlite3.connect(str(path), timeout=30)
    try:
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA foreign_keys=ON")
        version = db.execute("PRAGMA user_version").fetchone()[0]
        if not memory and (
            db.execute("PRAGMA application_id").fetchone()[0] != APPLICATION_ID
            or not 1 <= version <= VERSION
        ):
            raise ValueError("Unknown Trail database format")
        if not memory and info.st_mode & 0o077:
            os.chmod(path, 0o600)
        if memory:
            db.execute("PRAGMA temp_store=MEMORY")
        else:
            db.execute("PRAGMA journal_mode=WAL")
        if version < VERSION:
            migrate(db)
        return db
    except BaseException:
        db.close()
        raise


def account_key(provider, native_account_id):
    return hashlib.sha256((provider + ":" + native_account_id).encode()).hexdigest()


def default_roots():
    home = Path.home()
    roots = [("codex", home / ".codex" / d) for d in ("sessions", "archived_sessions")]
    roots.extend(
        [
            ("claude", home / ".claude/projects"),
            ("antigravity", home / ".gemini/antigravity-cli/brain"),
        ]
    )
    diocles = home / ".local/state/diocles"
    for harness, prefix, child in [
        ("codex", "codex", "home/sessions"),
        ("claude", "claude", "config/projects"),
    ]:
        for family in (prefix + "-profiles", prefix + "-personal"):
            directory = diocles / family
            if directory.is_dir():
                for profile in directory.iterdir():
                    if (
                        re.fullmatch(r"[a-f0-9]{64}", profile.name)
                        and not profile.is_symlink()
                    ):
                        roots.append((harness, profile / child))
                        if harness == "codex":
                            roots.append((harness, profile / "home/archived_sessions"))
    return roots


def discover(harness, root):
    root = Path(root).expanduser()
    if root.is_file():
        if not root.is_symlink() and root.suffix == ".jsonl":
            yield root
        return
    if not root.is_dir() or root.is_symlink():
        return
    if harness == "antigravity":
        for p in sorted(root.glob("*/.system_generated/logs/transcript.jsonl")):
            if not p.is_symlink() and not any(
                part.is_symlink() for part in p.parents if part.is_relative_to(root)
            ):
                yield p
        return
    for dirname, dirs, files in os.walk(root, followlinks=False):
        dirs[:] = sorted(
            d
            for d in dirs
            if d not in ("tool-results", "file-history", "debug", "memory")
            and not MAIL_PATH.search(d)
        )
        for f in sorted(files):
            if f.endswith(".jsonl") and f not in ("journal.jsonl", "history.jsonl"):
                path = Path(dirname) / f
                if not path.is_symlink() and not MAIL_PATH.search(f):
                    yield path


def native_agy(path):
    return path.parent.parent.parent.name if path.parent.name == "logs" else path.stem


def digest_at(f, start, length):
    f.seek(start)
    return hashlib.sha256(f.read(length)).hexdigest()


def verify_static_binding(db, sid, account):
    if sid and account:
        conflict = db.execute(
            "SELECT 1 FROM billing_windows WHERE session=? AND account!=? UNION ALL "
            "SELECT 1 FROM sources WHERE sid=? AND account IS NOT NULL AND account!=? LIMIT 1",
            (sid, account, sid, account),
        ).fetchone()
        if conflict:
            raise ValueError(
                "Source account conflicts with verified native session identity"
            )


def sync_file(
    db,
    harness,
    path,
    *,
    keep_text=False,
    account=None,
    project=None,
    rebuild=False,
    read_exchange=None,
):
    """Atomically advance a source cursor through full newline-terminated records."""
    path = Path(path)
    src = key(harness, str(path.absolute()))
    with path.open("rb") as f:
        info = os.fstat(f.fileno())
        if not stat.S_ISREG(info.st_mode):
            return "ignored", 0
        signature = (
            str(info.st_dev),
            str(info.st_ino),
            info.st_size,
            str(info.st_mtime_ns),
        )
        db.execute("BEGIN IMMEDIATE")
        try:
            previous = db.execute(
                "SELECT * FROM sources WHERE src=?", (src,)
            ).fetchone()
            if (
                previous
                and account
                and previous["account"]
                and account != previous["account"]
            ):
                raise ValueError("Conflicting account binding for an indexed source")
            if (
                previous
                and project
                and previous["project"]
                and project != previous["project"]
            ):
                raise ValueError("Conflicting project binding for an indexed source")
            prior_state = json.loads(previous["state"]) if previous else {}
            stored_revision = prior_state.get("parser_revision", 0)
            if stored_revision > PARSER_REVISION:
                raise ValueError(
                    "A newer Trail parser created this source cursor; update Trail before syncing"
                )
            enrich = bool(
                previous and keep_text and not prior_state.get("text_complete")
            )
            replay = rebuild or stored_revision != PARSER_REVISION or enrich
            previous_signature = (
                tuple(previous[x] for x in ("dev", "inode", "size", "mtime"))
                if previous
                else ()
            )
            if previous_signature == signature and not replay:
                if account or project:
                    verify_static_binding(db, previous["sid"], account)
                    db.execute(
                        "UPDATE sources SET account=coalesce(account,?), project=coalesce(project,?) WHERE src=?",
                        (account, project, src),
                    )
                db.commit()
                return "unchanged", 0
            cursor = previous["cursor"] if previous else 0
            resume = bool(
                previous
                and not replay
                and previous_signature[:2] == signature[:2]
                and cursor <= info.st_size
                and info.st_size >= previous["size"]
                and (previous["size"] != info.st_size or cursor < info.st_size)
                and previous["head"] == digest_at(f, 0, min(ANCHOR, cursor))
                and previous["anchor"]
                == digest_at(f, max(0, cursor - ANCHOR), min(cursor, ANCHOR))
            )
            old_sid = previous["sid"] if previous else None
            account = account or (previous["account"] if previous else None)
            project = project or (previous["project"] if previous else None)
            retained_text = {}
            if resume:
                state = prior_state
                skipped, rows = previous["skipped"], previous["complete_rows"]
            else:
                if previous and previous["keep_text"] and not keep_text:
                    # Re-run the current privacy filters only for text individually
                    # retained before the upgrade. Later private prompts stay absent.
                    retained_text = {
                        r[0]: (r[1], r[2])
                        for r in db.execute(
                            "SELECT id,prompt IS NOT NULL,final IS NOT NULL FROM exchanges WHERE src=? AND blocked=0 "
                            "AND (prompt IS NOT NULL OR final IS NOT NULL)",
                            (src,),
                        )
                    }
                db.execute("DELETE FROM sources WHERE src=?", (src,))
                db.execute(
                    "INSERT INTO sources(src,harness) VALUES(?,?)", (src, harness)
                )
                cursor, skipped, rows = 0, 0, 0
                state = {
                    "harness": harness,
                    "kind": "parent",
                    "worker_file": path.name.startswith("agent-")
                    or "subagents" in path.parts,
                    "mail_path": bool(MAIL_PATH.search(str(path.parent))),
                }
            if read_exchange is not None:
                if db.execute("PRAGMA database_list").fetchone()[2]:
                    raise ValueError(
                        "On-demand transcript text requires a memory-only database"
                    )
                retained_text = {eid: (True, True) for eid in read_exchange}
            dec = Decoder(db, src, state, keep_text, retained_text)
            if harness == "antigravity" and not state.get("sid"):
                native = native_agy(path)
                dec.meta(harness, native, public=native[:6])
            consume = getattr(dec, harness)
            start_cursor = cursor
            f.seek(cursor)
            while cursor < info.st_size:
                pos = cursor
                raw = f.readline(min(info.st_size - pos, LINE_LIMIT + 1))
                oversized = len(raw) > LINE_LIMIT
                if oversized:
                    while raw and not raw.endswith(b"\n") and f.tell() < info.st_size:
                        raw = f.readline(min(info.st_size - f.tell(), 1024 * 1024))
                if not raw.endswith(b"\n"):
                    break
                cursor = f.tell()
                if oversized:
                    skipped += 1
                    continue
                try:
                    row = json.loads(raw)
                except (ValueError, UnicodeDecodeError, RecursionError):
                    skipped += 1
                    continue
                if isinstance(row, dict):
                    consume(row, pos)
                    rows += 1
            state["parser_revision"] = PARSER_REVISION
            state["text_complete"] = bool(
                keep_text
                or (
                    resume
                    and cursor == start_cursor
                    and prior_state.get("text_complete")
                )
            )
            verify_static_binding(db, state.get("sid"), account)
            # Context upgrades are explicit; money/account identity never follows the filename.
            db.execute(
                """UPDATE sources SET sid=?,session_key=?,parent=?,kind=?,account=?,project=?,state=?,
                cursor=?,dev=?,inode=?,size=?,mtime=?,anchor=?,head=?,keep_text=?,skipped=?,complete_rows=?
                WHERE src=?""",
                (
                    state.get("sid"),
                    state.get("session_key"),
                    state.get("parent"),
                    state.get("kind"),
                    account,
                    project,
                    json.dumps(state, separators=(",", ":")),
                    cursor,
                    *signature,
                    digest_at(f, max(0, cursor - ANCHOR), min(ANCHOR, cursor)),
                    digest_at(f, 0, min(ANCHOR, cursor)),
                    int(
                        keep_text
                        or bool(retained_text)
                        or (resume and previous["keep_text"])
                    ),
                    skipped,
                    rows,
                    src,
                ),
            )
            for sid in {old_sid, state.get("sid")} - {None}:
                db.execute(
                    "UPDATE sources SET active=0 WHERE sid=? AND active!=0", (sid,)
                )
                db.execute(
                    """UPDATE sources SET active=1 WHERE src=(SELECT src FROM sources WHERE sid=?
                    ORDER BY complete_rows DESC,cursor DESC,keep_text DESC,src ASC LIMIT 1)""",
                    (sid,),
                )
            db.commit()
            return ("appended" if resume else "indexed"), cursor - start_cursor
        except BaseException:
            db.rollback()
            raise


def cmd_sync(args, db):
    provided = [
        (h, p)
        for h, arg in [("codex", "codex"), ("claude", "claude"), ("antigravity", "agy")]
        for p in getattr(args, arg, [])
    ]
    if (args.account or args.project) and len(provided) != 1:
        raise ValueError(
            "Account and project bindings require one explicit, verified transcript root"
        )
    if args.account and not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", args.account):
        raise ValueError("Use an opaque account label without email or path components")
    if args.project and not re.fullmatch(r"[A-Za-z0-9_-]{1,80}", args.project):
        raise ValueError("Project must be a public-safe short alias")
    for _, p in provided:
        if not Path(p).expanduser().exists():
            raise ValueError("Explicit transcript source does not exist")
    counts = {
        "indexed": 0,
        "appended": 0,
        "unchanged": 0,
        "ignored": 0,
        "unavailable": 0,
        "bytes_processed": 0,
    }
    seen = set()
    for h, root in provided or default_roots():
        for path in discover(h, root):
            source = (h, str(path.absolute()))
            if source in seen:
                continue
            seen.add(source)
            try:
                status, bytes_read = sync_file(
                    db,
                    h,
                    path,
                    keep_text=args.include_text,
                    account=args.account,
                    project=args.project,
                    rebuild=args.rebuild,
                )
            except (PermissionError, FileNotFoundError):
                counts["unavailable"] += 1
                continue
            counts[status] += 1
            counts["bytes_processed"] += bytes_read
    counts["skipped_records"] = db.execute(
        "SELECT coalesce(sum(skipped),0) FROM sources"
    ).fetchone()[0]
    print(json.dumps(counts, sort_keys=True))


def validate_date(value):
    return datetime.combine(
        date.fromisoformat(value), datetime.min.time(), tzinfo=timezone.utc
    ).timestamp()


def filters(args, alias="e"):
    where, params = [], []
    if getattr(args, "since", None):
        where.append(alias + ".started>=?")
        params.append(validate_date(args.since))
    if getattr(args, "until", None):
        where.append(alias + ".started<?")
        params.append(validate_date(args.until))
    if getattr(args, "project", None):
        where.append(alias + ".project=?")
        params.append(args.project)
    return (" WHERE " + " AND ".join(where) if where else "", params)


def public_model(value):
    # Unknown/custom model names can contain private fine-tune slugs or gateway aliases.
    from .pricing import catalog

    if any(value in models for models in catalog().values()):
        return value
    return "unknown"


def daily(db, args):
    where, params = filters(args)
    totals = {}

    def group(day, provider, model):
        k = (day, provider, public_model(model))
        return totals.setdefault(
            k,
            dict(
                day=day,
                provider=provider,
                model=k[2],
                exchanges=0,
                completed=0,
                calls=0,
                input=0,
                cache_read=0,
                cache_write=0,
                output=0,
                tool_calls=0,
                tool_ms=0,
                timed_tools=0,
            ),
        )

    selected = " FROM trail_exchanges e" + where
    for r in db.execute(
        """SELECT date(e.started,'unixepoch'), e.harness, e.model, count(*),
          sum(e.status='completed')"""
        + selected
        + " GROUP BY 1,2,3",
        params,
    ):
        g = group(*r[:3])
        g["exchanges"] += r[3]
        g["completed"] += r[4]
    for r in db.execute(
        """SELECT date(c.timestamp,'unixepoch'),e.harness,c.model,count(*),
           sum(c.input),sum(c.cache_read),sum(c.cache_write),sum(c.output)
           FROM trail_exchanges e JOIN trail_usage c ON c.exchange_id=e.id"""
        + where
        + " GROUP BY 1,2,3",
        params,
    ):
        g = group(*r[:3])
        for k, n in zip(
            ("calls", "input", "cache_read", "cache_write", "output"), r[3:]
        ):
            g[k] += n
    for r in db.execute(
        """SELECT date(t.started,'unixepoch'),e.harness,e.model,count(*),
           coalesce(round(sum((t.ended-t.started)*1000)),0),count(t.ended)
           FROM trail_exchanges e JOIN trail_tools t ON t.exchange_id=e.id"""
        + where
        + " GROUP BY 1,2,3",
        params,
    ):
        g = group(*r[:3])
        for k, n in zip(("tool_calls", "tool_ms", "timed_tools"), r[3:]):
            g[k] += int(n)
    return {
        "schema": "vapor-trail.buildlog.v1",
        "days": [v for _, v in sorted(totals.items())],
        "coverage": {
            "usage": "observed calls or cumulative deltas",
            "time": "UTC",
            "tool_ms": "sum of paired tool intervals",
            "scope": "selected local exchanges",
        },
    }


def exchange_detail(db, eid, include_text=False):
    row = db.execute("SELECT * FROM trail_exchanges WHERE id=?", (eid,)).fetchone()
    if not row:
        raise ValueError("Unknown exchange")
    if row["harness"] == "codex" and row["kind"] != "worker" and row["native_turn"]:
        segments = db.execute(
            """SELECT * FROM trail_exchanges WHERE session_id=? AND native_turn=?
            ORDER BY started,(SELECT min(rowid) FROM exchanges WHERE id=trail_exchanges.id)""",
            (row["session_id"], row["native_turn"]),
        ).fetchall()
    else:
        segments = [row]
    first, last = segments[0], segments[-1]
    ids = json.dumps([r["id"] for r in segments])
    result = dict(first)
    if eid != first["id"]:
        result["selected_exchange_id"] = eid
    result.update(
        ended=max(r["ended"] for r in segments),
        status=last["status"],
        words=sum(r["words"] for r in segments),
        chars=sum(r["chars"] for r in segments),
    )
    result["prompts"] = [
        dict(id=r["id"], started=r["started"], words=r["words"], chars=r["chars"])
        for r in segments
        if r["words"] > 0
    ]
    if include_text:
        content = {
            r["id"]: r
            for r in db.execute(
                """SELECT e.id,e.prompt,e.final FROM exchanges e
            JOIN sources s ON s.src=e.src WHERE e.id IN (SELECT value FROM json_each(?))
            AND s.active=1 AND e.blocked=0""",
                (ids,),
            )
        }
        for prompt in result["prompts"]:
            prompt["text"] = content[prompt["id"]]["prompt"]
        result["prompt"] = content[first["id"]]["prompt"]
        result["final"] = content[last["id"]]["final"]
    result["usage"] = [
        dict(r)
        for r in db.execute(
            """SELECT * FROM trail_usage
        WHERE exchange_id IN (SELECT value FROM json_each(?)) ORDER BY timestamp,call_id""",
            (ids,),
        )
    ]
    result["tools"] = [
        dict(r)
        for r in db.execute(
            """SELECT * FROM trail_tools
        WHERE exchange_id IN (SELECT value FROM json_each(?)) ORDER BY started,tool_id""",
            (ids,),
        )
    ]
    intervals = sorted(
        (tool["started"], tool["ended"])
        for tool in result["tools"]
        if tool["ended"] is not None
    )
    union = 0.0
    until = float("-inf")
    for start, end in intervals:
        union += max(0.0, end - max(start, until))
        until = max(until, end)
    result["timing"] = {
        "observed_elapsed_ms": round((result["ended"] - result["started"]) * 1000)
        if result["ended"] > result["started"] or result["status"] == "completed"
        else None,
        "summed_tool_ms": round(1000 * sum(end - start for start, end in intervals))
        if intervals
        else None,
        "overlapping_tool_union_ms": round(1000 * union) if intervals else None,
        "timed_tools": len(intervals),
        "total_tools": len(result["tools"]),
    }
    return result


def on_demand_text(db, record, source):
    harness = record["harness"]
    registered = {
        r[0]
        for r in db.execute(
            "SELECT src FROM sources WHERE sid=? AND harness=?",
            (record["session_id"], harness),
        )
    }
    if source is not None:
        paths = [Path(source).expanduser()]
    else:
        paths = (
            p for h, root in default_roots() if h == harness for p in discover(h, root)
        )
    for p in paths:
        if key(harness, str(p.absolute())) not in registered:
            continue
        if p.is_symlink() or not p.is_file():
            continue
        # Native adapters recheck the session ID, exchange ID, and mail exclusions.
        # Only this exchange's human prompt/final can enter the in-memory database.
        tmp = open_db(":memory:")
        try:
            ids = [p["id"] for p in record["prompts"]] or [record["id"]]
            sync_file(tmp, harness, p, read_exchange=ids)
            blocked = tmp.execute(
                "SELECT 1 FROM exchanges WHERE blocked=1 AND id IN (SELECT value FROM json_each(?))",
                (json.dumps(ids),),
            ).fetchone()
            if blocked:
                raise ValueError(
                    "The selected source is excluded by the transcript privacy filters"
                )
            hit = tmp.execute(
                "SELECT 1 FROM trail_exchanges WHERE id=? AND session_id=?",
                (record["id"], record["session_id"]),
            ).fetchone()
            if hit:
                detail = exchange_detail(tmp, record["id"], True)
                if [r["id"] for r in detail["prompts"]] != [
                    r["id"] for r in record["prompts"]
                ]:
                    raise ValueError(
                        "The source turn changed; sync the index before reading its text"
                    )
                return {k: detail[k] for k in ("prompt", "prompts", "final")}
        finally:
            tmp.close()
    if source is not None:
        raise ValueError(
            "The selected source does not match this indexed exchange, is unavailable, or is excluded"
        )
    return None


def cmd_show(args, db):
    if args.source and not args.include_text:
        raise ValueError("--source requires --include-text")
    record = exchange_detail(db, args.id, args.include_text)
    if args.include_text and (
        args.source
        or any(not p.get("text") for p in record["prompts"])
        or not record.get("final")
    ):
        text = on_demand_text(db, record, args.source)
        if text is not None:
            record.update(text)
            record["text_source"] = "on-demand"
        else:
            record["text_source"] = (
                "retained"
                if record.get("prompt") or record.get("final")
                else "unavailable"
            )
    elif args.include_text:
        record["text_source"] = "retained"
    print(json.dumps(record, ensure_ascii=False))


def cmd_list(args, db):
    if not 1 <= args.limit <= 1000:
        raise ValueError("Limit must be between 1 and 1000")
    where, params = filters(args)
    if args.after:
        boundary = db.execute(
            "SELECT started,id FROM trail_exchanges WHERE id=?", (args.after,)
        ).fetchone()
        if boundary is None:
            raise ValueError("Unknown pagination cursor")
        where += (" AND " if where else " WHERE ") + "(e.started,e.id)<(?,?)"
        params.extend(boundary)
    rows = db.execute(
        "SELECT e.* FROM trail_exchanges e"
        + where
        + " ORDER BY e.started DESC,e.id DESC LIMIT ?",
        params + [args.limit + 1],
    ).fetchall()
    print(
        json.dumps(
            {
                "exchanges": [dict(r) for r in rows[: args.limit]],
                "next": rows[args.limit - 1]["id"] if len(rows) > args.limit else None,
            }
        )
    )


def cmd_export(args, db):
    if args.scope and (
        args.format != "buildlog" or args.since or args.until or args.project
    ):
        raise ValueError(
            "A reviewed buildlog scope sets its own observation boundaries"
        )
    if args.include_text and args.format != "exchanges":
        raise ValueError("Text is available only in private exchanges export")
    if args.scope:
        from .buildlog import scoped_export

        with open(args.scope, encoding="utf8") as f:
            data = scoped_export(db, json.load(f))
    elif args.format == "buildlog":
        data = daily(db, args)
    else:
        data = None

    def write(f):
        if data is not None:
            json.dump(data, f, separators=(",", ":"), ensure_ascii=False)
            f.write("\n")
            return
        where, params = filters(args)
        emitted = set()
        for row in db.execute(
            "SELECT e.id,e.session_id,e.native_turn,e.harness,e.kind FROM trail_exchanges e"
            + where
            + " ORDER BY e.started,e.id",
            params,
        ):
            group = (
                (row["session_id"], row["native_turn"])
                if row["harness"] == "codex"
                and row["kind"] != "worker"
                and row["native_turn"]
                else None
            )
            if group in emitted:
                continue
            record = exchange_detail(db, row[0], args.include_text)
            if group:
                emitted.add(group)
                if "selected_exchange_id" in record:
                    # Date filters select turns by their first prompt.
                    root = db.execute(
                        "SELECT 1 FROM trail_exchanges e"
                        + where
                        + (" AND " if where else " WHERE ")
                        + "e.id=?",
                        params + [record["id"]],
                    ).fetchone()
                    if not root:
                        continue
                    record.pop("selected_exchange_id")
            record["schema"] = "vapor-trail.exchange.v1"
            f.write(
                json.dumps(record, ensure_ascii=False, separators=(",", ":")) + "\n"
            )

    if args.output:
        path = Path(args.output).expanduser()
        with tempfile.NamedTemporaryFile(
            mode="w", encoding="utf8", dir=path.parent, delete=False
        ) as f:
            scratch = f.name
            try:
                write(f)
                f.flush()
                os.fsync(f.fileno())
                f.close()
                os.replace(scratch, path)
            finally:
                if os.path.exists(scratch):
                    os.unlink(scratch)
    else:
        write(sys.stdout)


def bind_window(args, db):
    if not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", args.account) or not re.fullmatch(
        r"[A-Za-z0-9_-]{1,160}", args.session
    ):
        raise ValueError("Use a native session ID and an opaque account alias")
    if (
        not all(
            math.isfinite(t) and 0 <= t < 253402300800 for t in (args.start, args.end)
        )
        or args.end <= args.start
    ):
        raise ValueError("Invalid runner lease interval")
    harness = next(k for k, v in PROVIDERS.items() if v == args.provider)
    sid = session_key(harness, args.session)
    db.execute("BEGIN IMMEDIATE")
    try:
        conflict = db.execute(
            """SELECT 1 FROM billing_windows
            WHERE session=? AND start<? AND end>? AND account!=? LIMIT 1""",
            (sid, args.end, args.start, args.account),
        ).fetchone()
        static_conflict = db.execute(
            "SELECT 1 FROM sources WHERE sid=? AND account IS NOT NULL AND account!=?",
            (sid, args.account),
        ).fetchone()
        if conflict or static_conflict:
            raise ValueError("Conflicting verified account interval")
        db.execute(
            "INSERT OR IGNORE INTO billing_windows VALUES(?,?,?,?)",
            (sid, args.account, args.start, args.end),
        )
        db.commit()
    except BaseException:
        db.rollback()
        raise
    print(
        json.dumps(
            {"bound": True, "session_key": sid, "from": args.start, "until": args.end}
        )
    )


def register(subparsers):
    p = subparsers.add_parser(
        "bind-window", help="Bind one verified native session lease to its payer"
    )
    p.add_argument("--provider", choices=tuple(PROVIDERS.values()), required=True)
    p.add_argument("--session", required=True, help="native session ID")
    p.add_argument("--account", required=True, help="opaque verified payer key")
    p.add_argument(
        "--from", dest="start", type=float, required=True, help="inclusive Unix seconds"
    )
    p.add_argument(
        "--until", dest="end", type=float, required=True, help="exclusive Unix seconds"
    )
    p.set_defaults(func=bind_window)
    p = subparsers.add_parser(
        "sync", help="Incrementally index local native agent transcripts"
    )
    for name_ in ("codex", "claude", "agy"):
        p.add_argument("--" + name_, action="append", default=[], metavar="PATH")
    p.add_argument(
        "--rebuild",
        action="store_true",
        help="replay selected sources with the current parser",
    )
    p.add_argument(
        "--include-text",
        action="store_true",
        help="retain local human prompts and terminal answers for selected sources",
    )
    p.add_argument(
        "--account", help="explicit verified payer alias for a single private source"
    )
    p.add_argument("--project", help="explicit project alias for a single source")
    p.set_defaults(func=cmd_sync)
    p = subparsers.add_parser(
        "show", help="Show one exchange with per-call metering and tool timing"
    )
    p.add_argument("id")
    p.add_argument(
        "--include-text",
        action="store_true",
        help="read private prompt and final locally, without saving new text",
    )
    p.add_argument(
        "--source",
        help="native indexed transcript file, located automatically in standard roots otherwise",
    )
    p.set_defaults(func=cmd_show)
    for verb in ("list", "export"):
        p = subparsers.add_parser(
            verb,
            help="Page through indexed exchanges"
            if verb == "list"
            else "Export private exchanges or aggregate receipts",
        )
        p.add_argument("--since", metavar="YYYY-MM-DD")
        p.add_argument("--until", metavar="YYYY-MM-DD", help="exclusive UTC day")
        p.add_argument("--project")
        if verb == "list":
            p.add_argument("--limit", type=int, default=25)
            p.add_argument("--after", help="exclusive exchange cursor returned as next")
            p.set_defaults(func=cmd_list)
        else:
            p.add_argument(
                "--format", choices=["buildlog", "exchanges"], default="buildlog"
            )
            p.add_argument("--scope", help="strictly reviewed project capture manifest")
            p.add_argument(
                "--output", "-o", help="atomic destination; stdout if omitted"
            )
            p.add_argument(
                "--include-text",
                action="store_true",
                help="include opted-in private text for exchanges only",
            )
            p.set_defaults(func=cmd_export)
