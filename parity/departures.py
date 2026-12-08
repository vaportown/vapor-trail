"""Intended departures of the Rust binary from the Trail 0.1 reference.

Each departure below fixes a metering defect that the port copied from 0.1. The parity
tools install them into the Python reference before replaying its tests or fuzzing, so
every other call still compares byte for byte. A departure either patches the reference
to behave as the binary now does on purpose, or names an output difference that the
comparison accepts.

`verify` proves each entry with its own fixture: the binary must differ from the plain
reference, and must match the reference once every departure is installed. A departure
that no longer changes anything, or that stops explaining the difference, fails the run.
"""

import json
import re
import sqlite3
import subprocess
import tempfile
from collections import Counter
from pathlib import Path

PARSER_REVISION = 5  # src/index.rs PARSER_REVISION
HANDBACK_TOOLS = ("SubagentHandback", "StructuredOutput")  # src/parser.rs HANDBACK_TOOLS
VAPOR_PROMPT = re.compile(  # The two openings src/parser.rs adds to INJECTED.
    r"^(?:You are continuing an active coding session in |Mission: [^\n]*\nOwner's instructions:\n)", re.I)
REASONS = frozenset({  # src/mission.rs Unsettled
    "unsupported_source", "session_mismatch", "incomplete_source", "family_mismatch", "missing_worker",
    "no_exchanges", "blocked_exchange", "exchange_before_start", "open_exchange", "unpriced_call",
    "unmetered_exchange", "fuel_out_of_range",
})
applied = Counter()


def _revision(modules):
    index = modules["index"]
    before = index.PARSER_REVISION
    index.PARSER_REVISION = PARSER_REVISION
    return lambda: setattr(index, "PARSER_REVISION", before)


def _codex_receipt_model(modules):
    parser = modules["parser"]
    original = parser.Decoder.codex

    def turn_model(self, turn):
        current = self.s.get("turn")
        if turn is None or not current or current == turn:
            model = self.s.get("model")
            if isinstance(model, str) and model and model != "unknown":
                return model
        queries = []
        if turn is not None:
            queries.append(("SELECT model FROM exchanges WHERE src=? AND native_turn=? AND typeof(model)='text' "
                            "AND model!='unknown' ORDER BY started DESC, rowid DESC LIMIT 1", (self.source, turn)))
        queries.append(("SELECT model FROM exchanges WHERE src=? AND typeof(model)='text' AND model!='unknown' "
                        "ORDER BY started DESC, rowid DESC LIMIT 1", (self.source,)))
        for sql, args in queries:
            hit = self.db.execute(sql, args).fetchone()
            if hit:
                return hit[0]
        return "unknown"

    def codex(self, row, offset):
        p = parser.obj(row.get("payload"))
        if row.get("type") == "token_usage_record" and parser.name(p.get("model")) == "unknown":
            turn = parser.key(p["turn_id"]) if p.get("turn_id") else None
            model = turn_model(self, turn)
            if model != "unknown":
                row = dict(row, payload=dict(p, model=model))
                if p.get("response_id"):
                    applied["codex-receipt-model"] += 1
        return original(self, row, offset)

    parser.Decoder.codex = codex
    return lambda: setattr(parser.Decoder, "codex", original)


def _claude_worker_handback(modules):
    parser = modules["parser"]
    original = parser.Decoder.claude

    def claude(self, row, offset):
        msg = row.get("message")
        worker = row.get("isSidechain") is True or bool(row.get("agentId"))
        if row.get("type") == "assistant" and worker and isinstance(msg, dict):
            blocks = msg.get("content")
            handback = isinstance(blocks, list) and any(
                isinstance(b, dict) and b.get("type") == "tool_use" and isinstance(b.get("name"), str)
                and b["name"] in HANDBACK_TOOLS for b in blocks)
            if handback and msg.get("stop_reason") not in ("end_turn", "stop_sequence"):
                row = dict(row, message=dict(msg, stop_reason="end_turn"))
                applied["claude-worker-handback"] += 1
        return original(self, row, offset)

    parser.Decoder.claude = claude
    return lambda: setattr(parser.Decoder, "claude", original)


def _vapor_prompts(modules):
    parser = modules["parser"]
    original = parser.human

    def human(value):
        text = original(value)
        if text and VAPOR_PROMPT.search(text):
            applied["vapor-prompts"] += 1
            return ""
        return text

    parser.human = human
    return lambda: setattr(parser, "human", original)


def normalize_receipt(text):
    """Accept the `reason` beside a null Mission receipt; 0.1 printed `{"microfuel": null}`."""
    try:
        value = json.loads(text)
    except ValueError:
        return text
    if isinstance(value, dict) and list(value) == ["microfuel", "reason"] and value["microfuel"] is None \
            and value["reason"] in REASONS:
        applied["receipt-reason"] += 1
        return json.dumps({"microfuel": None}) + ("\n" if text.endswith("\n") else "")
    return text


def _moment(i):
    return "2026-10-01T12:00:%02d.000Z" % i


def _codex(kind, payload, i):
    return {"timestamp": _moment(i), "type": kind, "payload": payload}


def _claude(kind, i, message, agent=None):
    row = {"type": kind, "timestamp": _moment(i), "uuid": "u%d" % i, "sessionId": "s-fixture", "message": message}
    if agent:
        row.update(isSidechain=True, agentId=agent)
    return row


def _reply(ident, stop, content):
    return {"id": ident, "model": "claude-opus-5-5", "stop_reason": stop, "content": content,
            "usage": {"input_tokens": 1200, "cache_read_input_tokens": 9000, "output_tokens": 450}}


def _model_less_codex():
    receipt = {"thread_id": "fixture", "turn_id": "t1", "response_id": "r1",
               "usage": {"input_tokens": 5000, "cached_input_tokens": 4000, "output_tokens": 300}}
    return [_codex("session_meta", {"id": "fixture"}, 0),
            _codex("turn_context", {"turn_id": "t1", "model": "gpt-6.2-sol"}, 1),
            _codex("event_msg", {"type": "user_message", "message": "Rename the config loader"}, 2),
            _codex("token_usage_record", receipt, 3),
            _codex("event_msg", {"type": "task_complete", "turn_id": "t1"}, 4)]


DONE = [{"type": "text", "text": "Done."}]
# id, why, install (None for an output difference), fixture files [(harness, path, rows)]
DEPARTURES = [
    ("parser-revision-5",
     "Raising PARSER_REVISION makes existing databases re-read their sources with the fixed decoder; "
     "sources.state records revision 5, the schema version stays 5.",
     _revision, [("codex", "rollout-fixture.jsonl", _model_less_codex()[:3])]),
    ("codex-receipt-model",
     "A Codex token_usage_record without a model takes its turn's model (the turn context, that turn's "
     "exchange, or the session's latest), so its usage is priced; 0.1 stored it as unknown.",
     _codex_receipt_model, [("codex", "rollout-fixture.jsonl", _model_less_codex())]),
    ("claude-worker-handback",
     "A Claude Code worker that calls SubagentHandback or StructuredOutput has given its final answer, so "
     "its exchange completes; 0.1 left it open and the Mission receipt null.",
     _claude_worker_handback,
     [("claude", "s-fixture/subagents/agent-w1.jsonl", [
         _claude("user", 1, {"role": "user", "content": "Draft one section"}, "w1"),
         _claude("assistant", 2, _reply("m1", "tool_use", [
             {"type": "tool_use", "id": "h1", "name": "SubagentHandback", "input": {}}]), "w1")])]),
    ("vapor-prompts",
     "Vapor's continuation prompt and Mission pass prompt are injected text, not a person's prompt; "
     "0.1 counted their words.",
     _vapor_prompts,
     [("claude", "s-fixture.jsonl", [
         _claude("user", 1, {"role": "user", "content": "Mission: Keep the docs current\nOwner's instructions:\nFix links"}),
         _claude("assistant", 2, _reply("m1", "end_turn", DONE))]),
      ("codex", "rollout-continue.jsonl", [
          _codex("session_meta", {"id": "continue"}, 0),
          _codex("event_msg", {"type": "user_message", "message":
                               "You are continuing an active coding session in `/w/app` after an automatic rotation."}, 1)])]),
    ("receipt-reason",
     "A null Mission receipt names its cause in a new `reason` field; Vapor reads only `microfuel`.",
     None,
     [("claude", "s-fixture.jsonl", [
         _claude("user", 1, {"role": "user", "content": "Write the release notes"}),
         _claude("assistant", 2, _reply("m1", "tool_use", DONE))])]),
]


def install(modules, skip=None):
    """Install every departure except `skip`; returns a function that removes them."""
    undo = [entry[2](modules) for entry in DEPARTURES if entry[2] and entry[0] != skip]
    return lambda: [u() for u in reversed(undo)]


def _dump(path):
    conn = sqlite3.connect(path)
    try:
        out = [("pragma", conn.execute("PRAGMA user_version").fetchone()[0])]
        for (name,) in list(conn.execute("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")):
            out += [(name,) + tuple((type(v).__name__, v) for v in r)
                    for r in conn.execute(f'SELECT rowid,* FROM "{name}" ORDER BY rowid')]
        return out
    finally:
        conn.close()


def _run(modules, binary, files, skip, receipt):
    """Index `files` in the reference (with departures, less `skip`) and in the binary."""
    index, mission = modules["index"], modules["mission"]
    root = Path(tempfile.mkdtemp(prefix="trail-departure-")).resolve()
    paths = []
    for harness, name, rows in files:
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("".join(json.dumps(r) + "\n" for r in rows))
        paths.append((harness, path))
    py_db, rs_db = root / "py.sqlite3", root / "rs.sqlite3"
    index.open_db(py_db).close()
    rs_db.write_bytes(py_db.read_bytes())
    undo = install(modules, skip)
    try:
        conn = index.open_db(py_db)
        try:
            if receipt:
                manifest = {"started_at_secs": 0, "sources": [
                    {"harness": h, "id": "s-fixture", "path": str(p)} for h, p in paths]}
                python = json.dumps(mission.receipt(conn, manifest))
                conn.rollback()
            else:
                for harness, path in paths:
                    index.sync_file(conn, harness, path)
                conn.commit()
                python = None
        finally:
            conn.close()
    finally:
        undo()
    rust = None
    if receipt:
        proc = subprocess.run([binary, "--db", str(rs_db), "parity-call", "receipt"],
                              input=json.dumps({"manifest": manifest}).encode(), capture_output=True)
        rust = proc.stdout.decode().rstrip("\n")
    else:
        for harness, path in paths:
            subprocess.run([binary, "--db", str(rs_db), "parity-call", "sync_file"], check=True, capture_output=True,
                           input=json.dumps(dict(harness=harness, path=str(path))).encode())
    result = (python, rust) if receipt else (_dump(py_db), _dump(rs_db))
    for p in sorted(root.rglob("*"), reverse=True):
        p.unlink() if p.is_file() else p.rmdir()
    root.rmdir()
    return result


def verify(modules, binary):
    """Check every departure against its fixture; returns (report, failures)."""
    report, failures = [], []
    for ident, why, patch, files in DEPARTURES:
        receipt = patch is None
        with_all = _run(modules, binary, files, None, receipt)
        without = _run(modules, binary, files, ident, receipt)
        if receipt:
            python, rust = with_all
            shown = python != rust and normalize_receipt(rust) == python
        else:
            shown = with_all[0] == with_all[1] and without[0] != without[1]
        report.append({"id": ident, "why": why, "fixture_shows_departure": shown})
        if not shown:
            failures.append(ident)
    applied.clear()
    return report, failures
