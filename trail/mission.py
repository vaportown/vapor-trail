"""Price complete, wrapper-identified session families after a Mission pass exits."""
import json
from datetime import date, timedelta
from pathlib import Path
import re
import sys

from . import index
from .parser import key, session_key
from .pricing import price_call


DELEGATES = ("agent", "task", "spawn_agent", "fork_agent")
MAX_SOURCES = 4096


def delegated(db, src):
    return db.execute(
        "SELECT 1 FROM tools WHERE src=? AND lower(name) IN (?,?,?,?) LIMIT 1",
        (src, *DELEGATES),
    ).fetchone() is not None


def codex_workers(path, root):
    # Dispatch usually completes inside a dated Codex directory. A pass crossing
    # midnight also checks each intervening day. Never scan the full profile.
    directory = path.parent
    match = re.search(r"/sessions/(\d{4})/(\d{2})/(\d{2})$", str(directory))
    if match:
        first = date(*map(int, match.groups()))
        last = max(first, date.fromtimestamp(path.stat().st_mtime) + timedelta(days=1))
        if (last-first).days > 32:
            raise ValueError("Mission transcript spans more than 32 days")
        sessions = directory.parents[2]
        directories = [sessions / (first+timedelta(days=i)).strftime("%Y/%m/%d")
                       for i in range((last-first).days+1)]
    else:
        directories = [directory]

    children = {}
    count = 0
    for folder in directories:
        for candidate in index.discover("codex", folder):
            count += 1
            if count > 8192:
                raise ValueError("Mission worker discovery limit reached")
            if candidate == path or candidate.resolve() != candidate:
                continue
            with candidate.open("rb") as stream:
                raw = stream.readline(65537)
            if len(raw) > 65536:
                continue
            try:
                header = json.loads(raw)
            except (ValueError, UnicodeDecodeError):
                continue
            if not isinstance(header,dict) or header.get("type") != "session_meta":
                continue
            meta = header.get("payload")
            if not isinstance(meta,dict):
                continue
            ident, parent = meta.get("id"), meta.get("parent_thread_id")
            source = meta.get("source")
            spawned = source.get("subagent",{}) if isinstance(source,dict) else {}
            nested = spawned.get("thread_spawn",{}) if isinstance(spawned,dict) else {}
            if not parent and isinstance(nested,dict):
                parent = nested.get("parent_thread_id")
            if isinstance(ident,str) and isinstance(parent,str):
                children.setdefault(parent,[]).append((ident,candidate))
    queue, seen = [root], {root}
    while queue:
        for ident, candidate in children.get(queue.pop(),[]):
            yield candidate
            if ident not in seen:
                seen.add(ident)
                queue.append(ident)


def receipt(db, manifest):
    if not isinstance(manifest,dict):
        raise ValueError("Expected a Mission receipt object")
    roots = manifest["sources"]
    started = manifest["started_at_secs"]
    if not isinstance(roots, list) or not 1 <= len(roots) <= 128:
        raise ValueError("Expected 1 to 128 native session receipts")
    if type(started) is not int or not 0 <= started <= (1 << 63) - 1:
        raise ValueError("Invalid pass start")
    root_ids = set()
    refreshed = set()
    missing = {"microfuel": None}
    for root in roots:
        if not isinstance(root,dict):
            raise ValueError("Invalid Mission source")
        harness, ident, path = root["harness"], root["id"], Path(root["path"])
        if harness not in ("claude", "codex", "antigravity") or not isinstance(ident, str) or not 1 <= len(ident) <= 128:
            return missing
        if not path.is_absolute() or path.resolve() != path or not path.is_file() or path.suffix != ".jsonl":
            return missing
        if harness == "antigravity" and (
            path.name != "transcript.jsonl" or path.parent.name != "logs"
            or path.parent.parent.name != ".system_generated" or index.native_agy(path) != ident
        ):
            return missing
        index.sync_file(db, harness, path)
        source_key = key(harness,str(path))
        refreshed.add(source_key)
        original = db.execute(
            "SELECT sid,kind,skipped,size,cursor,active FROM sources WHERE src=?",
            (key(harness, str(path)),),
        ).fetchone()
        expected = session_key(harness, ident)
        if not original or not original["active"] or original["sid"] != expected or original["kind"] != "parent" or original["skipped"] or original["size"] != original["cursor"]:
            return missing
        root_ids.add(expected)
        if harness == "claude":
            # Claude places a session's worker transcripts beside its parent transcript.
            children = path.with_suffix("") / "subagents"
            if children.resolve() != children:
                return missing
            for worker in index.discover(harness, children):
                index.sync_file(db, harness, worker)
                refreshed.add(key(harness,str(worker)))
        if harness == "codex" and (delegated(db,source_key) or db.execute(
            "SELECT 1 FROM sources WHERE parent=? AND active=1 LIMIT 1",(expected,)
        ).fetchone()):
            for worker in codex_workers(path, ident):
                index.sync_file(db,harness,worker)
                refreshed.add(key(harness,str(worker)))

    db.execute("BEGIN")
    # Trail's normal indexer also discovers Codex workers by their native parent ID.
    # Explicit recursion excludes unrelated sessions on the same account or in the same cwd.
    family = list(db.execute(
        """WITH RECURSIVE family(sid) AS (
            SELECT value FROM json_each(?)
            UNION
            SELECT s.sid FROM sources s JOIN family f ON s.parent=f.sid
            WHERE s.kind='worker' AND s.active=1)
           SELECT s.sid,s.src,s.parent,s.skipped,s.cursor,s.size FROM family f
           JOIN sources s ON s.sid=f.sid AND s.active=1 LIMIT 4097""",
        (json.dumps(sorted(root_ids)),),
    ))
    if {r["src"] for r in family} != refreshed:
        return missing
    if len(family) > MAX_SOURCES or not root_ids.issubset({r["sid"] for r in family}):
        return missing
    ledger = json.dumps([r["src"] for r in family])
    if any(r["skipped"] or r["cursor"] != r["size"] for r in family):
        return missing
    exchanges = list(db.execute(
        """SELECT src,id,started,status,blocked FROM exchanges
           WHERE src IN (SELECT value FROM json_each(?))""", (ledger,)
    ))
    if not exchanges or {e["src"] for e in exchanges} != {r["src"] for r in family}:
        return missing
    if any(e["blocked"] or e["started"] < started or e["status"] in ("open","working") for e in exchanges):
        return missing
    known_children = {}
    for row in family:
        known_children[row["parent"]] = known_children.get(row["parent"], 0) + 1
    delegates = db.execute(
        """SELECT s.sid,count(*) FROM tools t JOIN sources s ON s.src=t.src
           WHERE t.src IN (SELECT value FROM json_each(?))
           AND lower(t.name) IN ('agent','task','spawn_agent','fork_agent')
           GROUP BY s.sid""", (ledger,)
    )
    if any(count > known_children.get(sid, 0) for sid, count in delegates):
        return missing
    rows = db.execute(
        """SELECT u.* FROM trail_usage u WHERE exchange_id IN
           (SELECT id FROM exchanges WHERE src IN (SELECT value FROM json_each(?)))""",
        (ledger,),
    )
    total = 0
    metered = set()
    for row in rows:
        price = price_call(row)
        if price is None:
            return missing
        total += price
        metered.add(row["exchange_id"])
    if metered != {e["id"] for e in exchanges} or not 0 < total <= (1 << 63) - 1:
        return missing
    return {"microfuel": total}


def command(_args, db):
    raw = sys.stdin.buffer.read(131073)
    if len(raw) > 131072:
        raise ValueError("Mission receipt exceeds 128 KiB")
    print(json.dumps(receipt(db, json.loads(raw))))


def register(sub):
    sub.add_parser("mission-receipt", help="price the native sessions from one Mission pass").set_defaults(func=command)
