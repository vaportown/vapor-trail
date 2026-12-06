"""Export measurements for an explicit Buildlog publication scope.

The feed contains only pre-existing public event keys and numeric measurements.
This adapter never selects conversation text, tool names, paths, or arguments.
"""

import json
import math
import re

from .pricing import BASIS, price_call


SCOPE = "vapor-trail.buildlog.scope.v1"
FORMAT = "vapor-trail.buildlog.scoped.v1"
MAX_SAFE = 2**53 - 1


def _strict_keys(value, keys):
    if not isinstance(value, dict) or value.keys() != set(keys):
        raise ValueError("Unexpected Buildlog scope fields.")


def _integer(value):
    return type(value) is int and 0 <= value <= MAX_SAFE


def _rows(db, sql, values):
    cursor = db.execute(sql, (json.dumps(list(values)),))
    names = [field[0] for field in cursor.description]
    for row in cursor:
        yield dict(zip(names, row))


def _ms(timestamp):
    if not isinstance(timestamp, (int, float)) or not math.isfinite(timestamp):
        return None
    # Native logs can have microsecond precision, the public clock uses milliseconds.
    return round(timestamp * 1_000_000) // 1000


def _read_scope(scope):
    _strict_keys(scope, ("schema", "eventsSha256", "events"))
    if scope["schema"] != SCOPE or not re.fullmatch(r"[a-f0-9]{64}", str(scope["eventsSha256"])):
        raise ValueError("Invalid Buildlog scope version or digest.")
    if not isinstance(scope["events"], list):
        raise ValueError("Invalid Buildlog event list.")
    boundaries = {}
    identities = set()
    for event in scope["events"]:
        _strict_keys(event, ("id", "provider", "sessionKey", "startMs", "endMs"))
        session, start, end = event["sessionKey"], event["startMs"], event["endMs"]
        provider = event["provider"]
        expected = {"codex": r"codex:[a-f0-9]{24}", "claude": r"claude:[a-f0-9]{24}", "antigravity": r"[a-f0-9]{6}"}.get(provider)
        if (not expected or not isinstance(session, str) or not re.fullmatch(expected, session)
                or not _integer(start) or not _integer(end) or end < start
                or not isinstance(event["id"], str)
                or not re.fullmatch(re.escape(f"{session}:{start}") + r"(?::[0-9]+)?", event["id"])):
            raise ValueError("Invalid public Buildlog turn boundary.")
        boundary = (provider, session, start)
        if boundary in boundaries or event["id"] in identities:
            raise ValueError("Ambiguous Buildlog turn boundary.")
        boundaries[boundary] = event
        identities.add(event["id"])
    return boundaries


def _admitted_events(db, scope):
    _strict_keys(scope, ("schema", "project", "exchangeIds"))
    project, ids = scope["project"], scope["exchangeIds"]
    if not isinstance(project, str) or not re.fullmatch(r"[a-z][a-z0-9-]{0,79}", project):
        raise ValueError("Invalid reviewed project alias.")
    if (not isinstance(ids, list) or not 1 <= len(ids) <= 1000
            or any(not isinstance(i, str) or not re.fullmatch(r"e_[a-f0-9]{24}", i) for i in ids)
            or len(set(ids)) != len(ids)):
        raise ValueError("Supply unique, reviewed Trail exchange IDs.")
    rows = _rows(db, """
        SELECT id, harness, session_key, started, ended, words, chars, kind, status, project
        FROM trail_exchanges WHERE id IN (SELECT value FROM json_each(?))
    """, ids)
    tools = {row["id"]: row["calls"] for row in _rows(db, """
        SELECT e.id, COUNT(t.tool_id) AS calls FROM trail_exchanges e
        JOIN trail_tools t ON t.exchange_id=e.id AND t.started BETWEEN e.started AND e.ended
        WHERE e.id IN (SELECT value FROM json_each(?)) GROUP BY e.id
    """, ids)}
    events = []
    seen = set()
    for row in rows:
        started, ended = _ms(row["started"]), _ms(row["ended"])
        if (row["project"] != project or row["kind"] != "parent"
                or row["status"] != "completed" or started is None or ended is None or ended < started
                or not _integer(row["words"]) or not _integer(row["chars"]) or row["words"] < 1):
            raise ValueError("Only completed parent exchanges bound to the selected project may be admitted.")
        event_id = f'{row["session_key"]}:{started}'
        if event_id in seen:
            raise ValueError("Ambiguous reviewed exchange identity.")
        seen.add(event_id)
        events.append(dict(id=event_id, provider=row["harness"], sessionKey=row["session_key"], startMs=started, endMs=ended,
                           words=row["words"], chars=row["chars"], toolCalls=tools.get(row["id"], 0)))
    if len(events) != len(ids):
        raise ValueError("A selected exchange is missing or ambiguous.")
    events.sort(key=lambda row: (row["startMs"], row["id"]))
    _read_scope(dict(schema=SCOPE, eventsSha256="0"*64,
                     events=[{k:v for k,v in e.items() if k not in ("words","chars","toolCalls")} for e in events]))
    return {"schema": "vapor-trail.buildlog.admitted.v1", "events": events}


def scoped_export(db, scope):

    db.execute("SAVEPOINT buildlog_capture")
    try:
        if isinstance(scope, dict) and scope.get("schema") == "vapor-trail.buildlog.admission.v1":
            return _admitted_events(db, scope)
        return _export_snapshot(db, scope, _read_scope(scope))
    finally:
        db.execute("RELEASE buildlog_capture")


def _export_snapshot(db, scope, boundaries):
    receipts = {}
    parent_exchanges = {}
    root_turns = {}
    repeated_roots = set()
    session_ids = {}
    session_keys = {session for _, session, _ in boundaries}
    cutoff = max((event["endMs"] for event in boundaries.values()), default=0)
    parents = _rows(db, """
        SELECT id, session_id, session_key, harness, native_turn, started
        FROM trail_exchanges WHERE kind='parent'
        AND session_key IN (SELECT value FROM json_each(?))
    """, session_keys)
    for parent in parents:
        session = parent["session_key"]
        if session_ids.setdefault(session, parent["session_id"]) != parent["session_id"]:
            raise ValueError("Ambiguous Buildlog session identity.")
        start = _ms(parent["started"])
        event = boundaries.get((parent["harness"], session, start))
        if parent["native_turn"]:
            key = (parent["session_id"], parent["native_turn"])
            if key in root_turns:
                repeated_roots.add(key)
            root_turns[key] = event
        if not event:
            continue
        event_id = event["id"]
        if event_id in receipts:
            raise ValueError("More than one source exchange matches a reviewed turn.")
        parent_exchanges[parent["id"]] = event
        receipts[event_id] = dict(promptId=event_id, calls=0, workerCalls=0, pricedCalls=0, microfuel=None,
                                  toolCalls=0, timedTools=0, toolMs=0, tokenRecords=0,
                                  inputTokens=0, cachedInputTokens=0, outputTokens=0)

    # A direct worker link requires BOTH a matching parent session and a matching
    # root turn on the usage record. Timing/nearby launches alone cannot admit it.
    root_turns = {k: event for k, event in root_turns.items() if event is not None and k not in repeated_roots}
    workers = _rows(db, """
        SELECT id, parent_session FROM trail_exchanges WHERE kind='worker'
        AND parent_session IN (SELECT value FROM json_each(?))
    """, {session for session, _ in root_turns})
    worker_parent = {row["id"]: row["parent_session"] for row in workers}
    available = {field[1] for field in db.execute("PRAGMA table_info(trail_usage)")}
    columns = ["exchange_id", "model", "timestamp", "input", "cache_read", "cache_write", "output",
               "provider", "root_turn", "method", "cache_write_1h"]
    if "cache_write_12h" in available:
        columns.append("cache_write_12h")
    usage = _rows(db, f"""
        SELECT {", ".join(columns)} FROM trail_usage
        WHERE exchange_id IN (SELECT value FROM json_each(?))
    """, [*parent_exchanges, *worker_parent])
    for row in usage:
        exchange = row["exchange_id"]
        parent = parent_exchanges.get(exchange)
        worker = parent is None
        event = parent if parent else root_turns.get((worker_parent.get(exchange), row["root_turn"]))
        stamp = _ms(row["timestamp"])
        if event is None or stamp is None or not event["startMs"] <= stamp <= (cutoff if worker else event["endMs"]):
            continue
        result = receipts[event["id"]]
        result["calls"] += 1
        result["workerCalls"] += int(worker)
        buckets = [row.get(name) for name in ("input", "cache_read", "cache_write", "output")]
        if all(_integer(value) for value in buckets):
            fresh, cached, written, output = buckets
            result["tokenRecords"] += 1
            result["inputTokens"] += fresh + cached + written
            result["cachedInputTokens"] += cached
            result["outputTokens"] += output
        fuel = price_call(row)
        if fuel is not None:
            if not _integer(fuel):
                raise ValueError("Invalid fuel price.")
            result["pricedCalls"] += 1
            result["microfuel"] = (result["microfuel"] or 0) + fuel
            if not _integer(result["microfuel"]):
                raise ValueError("Fuel exceeds the public integer range.")

    tools = _rows(db, """
        SELECT exchange_id, started, ended FROM trail_tools
        WHERE exchange_id IN (SELECT value FROM json_each(?))
    """, parent_exchanges)
    for tool in tools:
        event = parent_exchanges[tool["exchange_id"]]
        started, ended = _ms(tool["started"]), _ms(tool["ended"])
        if started is None or not event["startMs"] <= started <= event["endMs"]:
            continue
        result = receipts[event["id"]]
        result["toolCalls"] += 1
        if ended is not None and started <= ended <= event["endMs"]:
            result["timedTools"] += 1
            result["toolMs"] += ended - started
    return {"schema": FORMAT, "eventsSha256": scope["eventsSha256"], "basis": BASIS,
            "receipts": [receipts[event["id"]] for event in scope["events"] if event["id"] in receipts]}
