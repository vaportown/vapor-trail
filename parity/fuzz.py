# Copyright (c) 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Seeded differential fuzzing of the Rust `trail` binary against the Trail 0.1 reference.

Each case writes synthetic Codex, Claude, and Antigravity transcripts built from the
parser's own field names, then mutates them: wrong JSON types, missing keys, garbage and
oversized lines, partial appends, rewrites, and token counts that cross pricing tiers.
Both implementations index the same files step by step into their own databases.
After every step the harness compares the return value or error, then every table.
Each case ends with random meter, binding, plan, task, and read commands, comparing the
printed output, exit status, and database again. Intended departures from 0.1 are
listed, justified, and proven in `parity/departures.py`.

Usage: python3 -I parity/fuzz.py REFERENCE_DIR TRAIL_BINARY [--cases N] [--seed S]
"""

import argparse
import contextlib
import io
import json
import os

os.environ["TRAIL_PARITY_HARNESS"] = "1"  # Enables the binary's hidden parity-call.
from pathlib import Path
import random
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from datetime import datetime, timedelta, timezone

parser = argparse.ArgumentParser()
parser.add_argument("reference", type=Path)
parser.add_argument("binary", type=Path)
parser.add_argument("--cases", type=int, default=40)
parser.add_argument("--seed", type=int, default=1)
options = parser.parse_args()
sys.path.insert(0, str(options.reference.resolve()))
sys.path.insert(0, str(Path(__file__).resolve().parent))
BINARY = str(options.binary.resolve())

from trail import cli, index, mission, parser as reference_parser  # noqa: E402
import departures  # noqa: E402

# The binary departs from 0.1 on purpose where `parity/departures.py` says so.
MODULES = {"index": index, "parser": reference_parser, "mission": mission, "sync_file": index.sync_file}
DEPARTURES, FAILED_DEPARTURES = departures.verify(MODULES, BINARY)
departures.install(MODULES)

CAUGHT = (OSError, ValueError, TypeError, KeyError, sqlite3.Error)
MODELS = {
    "codex": ["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1", "gpt-unknown"],
    "claude": ["claude-fable-5-2", "claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-x"],
    "antigravity": ["gemini-4-neon", "gemini-4-neon-medium", "gemini-4-carbon-medium", "gemini-made-up"],
}
WORDS = ("DONE MODEL PLANNER_RESPONSE USER_INPUT aborted agent agentId assistant cache_creation completed content "
         "created_at custom_tool_call cwd effort end_turn error event_msg failed final_answer function_call "
         "function_call_output id input_tokens interrupted isMeta isSidechain is_error message model name ordinal "
         "output_tokens payload phase rate_limits receipt response_item role session_meta sessionId source status "
         "step_index stop_reason subagent task_complete task_started text thread_id timestamp token_count "
         "token_usage_record tool_result tool_use turn_context turn_id type usage used_percent user user_message "
         "weekly window_minutes primary secondary resets_at plan_type limit_id").split()


def moment(rng, t):
    base = 1790856000 + t
    style = rng.random()
    if style < 0.8:
        frac = rng.choice(["", ".5", ".123", ".123456", ".123456789"])
        zone = rng.choice(["Z", "Z", "Z", "+00:00", "+05:30", "-08:00", ""])
        offset = {"+05:30": 19800, "-08:00": -28800}.get(zone, 0)
        local = datetime.fromtimestamp(base, timezone.utc) + timedelta(seconds=offset)
        return local.strftime("%Y-%m-%dT%H:%M:%S") + frac + zone
    if style < 0.9:
        return rng.choice([base, base + 0.25, str(base)])
    return rng.choice([None, "", "yesterday", "2026-13-40T99:99:99Z", True, [], {}])


def scalar(rng):
    return rng.choice([
        None, True, False, 0, 1, -1, 7, 2 ** 31, 2 ** 53 - 1, 0.5, -0.0, 1e300, 12.75,
        "", "x", rng.choice(WORDS), "é😀", "<USER_REQUEST>listen</USER_REQUEST>", "Subject: hi\nFrom: a@b.c",
        "   ", "e_" + "0" * 24,
    ])


def value(rng, depth=0):
    roll = rng.random()
    if depth > 2 or roll < 0.6:
        return scalar(rng)
    if roll < 0.8:
        return [value(rng, depth + 1) for _ in range(rng.randrange(3))]
    return {rng.choice(WORDS): value(rng, depth + 1) for _ in range(rng.randrange(3))}


def mutate(rng, record):
    """Replace, delete, or retype one nested field."""
    target = record
    for _ in range(rng.randrange(1, 4)):
        if isinstance(target, dict) and target:
            key = rng.choice(list(target))
            child = target[key]
            if isinstance(child, (dict, list)) and child and rng.random() < 0.6:
                target = child
                continue
            action = rng.random()
            if action < 0.3:
                del target[key]
            elif action < 0.8:
                target[key] = value(rng)
            else:
                target[rng.choice(WORDS)] = value(rng)
            return record
        if isinstance(target, list) and target:
            i = rng.randrange(len(target))
            if isinstance(target[i], (dict, list)) and rng.random() < 0.6:
                target = target[i]
                continue
            target[i] = value(rng)
            return record
        break
    return record


def tokens(rng):
    big = rng.random() < 0.15
    n = lambda: rng.choice([0, 0, 1, 15, 4000, 90_000]) if not big else rng.choice([150_000, 272_001, 300_000])
    return n, rng


def _mission(title, instructions, run="run-1"):
    context = '{"forum":"","goals":[],"prior_result":null}'
    return (f"Mission: {title}{departures.OWNER}{instructions}{departures.MISSION_CONTEXT}{context}"
            f"{departures.MISSION_RUN}{run}{departures.MISSION_END}")


def _rotation(reason, ending, note=""):
    return (f"{departures.ROTATION_OPEN}/w/app{departures.ROTATION_REASONS[reason]}{departures.ROTATION_BUNDLE}"
            f"/w/.vapor/h1.json{departures.ROTATION_READ}{departures.ROTATION_ENDINGS[ending]}{note}")


_HANDOFF = ("Continue this Vapor session in `/w/app` (handoff `agy-handoff-0123456789abcdef`, claude -> antigravity).\n"
            "Public handoff bundle: `/w/.vapor/h2.json`.\nInspect the workspace and continue from the current state.")

# Prompts that Vapor writes in every shape it has shipped, and a person's prompts that
# begin the same way, which count in full.
VAPOR_PROMPTS = [
    _rotation(0, 0), _rotation(1, 1), _rotation(1, 0, "\n\nNote: Staged transcript at `/w/t.jsonl`."),
    _HANDOFF, _HANDOFF + "\n\nRecent redacted screen output:\n$ make\nerror: fix this",
    departures.INTERRUPTED,
    _mission("Docs", "Fix stale links"), _mission("Docs\nand links", "Fix them"),
    _mission("Tidy\nOwner's instructions:\nkeep", "Fix them"),
    _mission("Tidy\nOwner's instructions:\nkeep it", "Tidy\nOwner's instructions:\nkeep it"),
    _mission("Docs", "Fix them", run="run 1"),
    "You are continuing an active coding session in my repo; please fix it",
    _rotation(1, 1) + " Then update the changelog.",
    _HANDOFF + " Then deploy.",
    "Mission: Docs\nOwner's instructions:\nFix them",
    "Mission: ship it today",
]


def codex_session(rng, thread, parent=None, models=MODELS["codex"]):
    t = rng.randrange(0, 5000)
    meta = {"id": thread, "cwd": rng.choice(["/w/app", "/w/other", None])}
    if parent:
        meta.update(rng.choice([
            {"parent_thread_id": parent, "thread_source": "subagent"},
            {"source": {"subagent": {"thread_spawn": {"parent_thread_id": parent}}}},
            {"parent_thread_id": parent, "thread_source": "subagent", "subagent_history_start_ordinal": 3},
        ]))
    rows = [{"timestamp": moment(rng, t), "type": "session_meta", "payload": meta}]
    total = [0, 0, 0]
    for turn_no in range(rng.randrange(1, 4)):
        turn = f"turn{turn_no}"
        model = rng.choice(models)
        t += rng.randrange(1, 40)
        ctx = {"turn_id": turn}
        if rng.random() >= 0.15:
            ctx["model"] = model
        if rng.random() < 0.4:
            ctx.update(effort=rng.choice(["low", "high", None]), service_tier=rng.choice(["priority", "flex", None]))
        rows.append({"timestamp": moment(rng, t), "type": "turn_context", "payload": ctx})
        if rng.random() < 0.3:
            rows.append({"timestamp": moment(rng, t), "type": "event_msg", "payload": {"type": "task_started", "turn_id": turn}})
        prompt = rng.choice(["Please test this feature", "fix it", "", "<USER_REQUEST>x</USER_REQUEST>", "a " * 50,
                             rng.choice(VAPOR_PROMPTS)])
        rows.append({"timestamp": moment(rng, t + 1), "type": "event_msg", "payload": {"type": "user_message", "message": prompt}})
        rows.append({"timestamp": moment(rng, t + 1), "type": "response_item",
                     "payload": {"type": "message", "role": "user", "content": prompt}})
        for c in range(rng.randrange(3)):
            call = f"c{turn_no}{c}"
            kind = rng.choice(["function_call", "custom_tool_call"])
            name = rng.choice(["shell", "spawn_agent", "apply_patch", "agent"])
            rows.append({"timestamp": moment(rng, t + 2), "type": "response_item",
                         "payload": {"type": kind, "call_id": call, "name": name, "arguments": "{}"}})
            if rng.random() < 0.8:
                rows.append({"timestamp": moment(rng, t + 3), "type": "response_item",
                             "payload": {"type": kind + "_output", "call_id": call, "output": "ok"}})
        if rng.random() < 0.2:
            # Another context for the same turn, which may name a different model.
            rows.append({"timestamp": moment(rng, t + 2), "type": "turn_context",
                         "payload": {"turn_id": turn, "model": rng.choice(models)}})
        n, _ = tokens(rng)
        usage = {"input_tokens": n(), "cached_input_tokens": n(), "output_tokens": n(),
                 "reasoning_output_tokens": n()}
        if rng.random() < 0.5:
            usage["cache_write_input_tokens"] = n()
        style = rng.random()
        if style < 0.5:
            receipt = {"thread_id": thread, "turn_id": turn, "root_turn_id": rng.choice([turn, "turn0"]),
                       "response_id": f"r{thread}{turn_no}{rng.randrange(3)}", "model": model, "usage": usage}
            if rng.random() < 0.5:
                del receipt["model"]  # Codex often leaves the model to the turn context.
                shape = rng.random()
                if shape < 0.15:
                    del receipt["turn_id"]
                elif shape < 0.3:
                    receipt["turn_id"] = rng.choice(["turn9", f"turn{max(turn_no - 1, 0)}"])
            rows.append({"timestamp": moment(rng, t + 3), "type": "token_usage_record", "payload": receipt})
        else:
            for k, key in enumerate(["input_tokens", "cached_input_tokens", "output_tokens"]):
                total[k] += usage[key] if rng.random() < 0.9 else -usage[key]
            info = {"total_token_usage": dict(zip(["input_tokens", "cached_input_tokens", "output_tokens"], total))}
            if style < 0.75:
                info["last_token_usage"] = usage
            payload = {"type": "token_count", "info": info}
            if rng.random() < 0.5:
                payload["rate_limits"] = {
                    "primary": {"used_percent": rng.choice([3.5, 40, 99.9]), "window_minutes": 300,
                                "resets_at": 1790856000 + rng.randrange(1000, 20000)},
                    "secondary": {"used_percent": rng.choice([10, 55.5]), "window_minutes": 10080,
                                  "resets_at": 1790856000 + rng.randrange(20000, 600000)},
                    "plan_type": rng.choice(["pro", "plus", None]), "limit_id": rng.choice(["codex", None, "codex_bengalfox"])}
            rows.append({"timestamp": moment(rng, t + 3), "type": "event_msg", "payload": payload})
        end = rng.choice(["task_complete", "turn_aborted", None])
        rows.append({"timestamp": moment(rng, t + 5), "type": "response_item", "payload": {
            "type": "message", "role": "assistant", "phase": rng.choice(["final_answer", "commentary"]),
            "content": [{"type": "output_text", "text": "Verified result."}]}})
        if end:
            rows.append({"timestamp": moment(rng, t + 6), "type": "event_msg",
                         "payload": {"type": end, "turn_id": turn, "last_agent_message": "done"}})
        t += 10
    return rows


def workload(rng, thread, base_t, turns, model="gpt-6.2-sol"):
    """One long, account-bound Codex session whose meter moves with its priced cost."""
    rows = [{"timestamp": moment_exact(base_t), "type": "session_meta", "payload": {"id": thread, "cwd": "/w/app"}}]
    meters, used = [], rng.uniform(0, 10)
    rate = rng.uniform(0.2, 3.0)  # Percentage points per fuel.
    mixes = []
    for i in range(turns):
        t = base_t + 60 * (i + 1)
        turn = f"w{i}"
        fresh, read, out = rng.choice([1, 3, 8]) * 100_000, rng.choice([0, 2, 5]) * 100_000, rng.choice([1, 2, 6]) * 10_000
        rows.append({"timestamp": moment_exact(t), "type": "turn_context", "payload": {"turn_id": turn, "model": model}})
        rows.append({"timestamp": moment_exact(t + 1), "type": "event_msg", "payload": {"type": "user_message", "message": "go"}})
        rows.append({"timestamp": moment_exact(t + 2), "type": "token_usage_record", "payload": {
            "thread_id": thread, "turn_id": turn, "root_turn_id": turn, "response_id": f"wr{i}", "model": model,
            "usage": {"input_tokens": fresh + read, "cached_input_tokens": read, "output_tokens": out}}})
        rows.append({"timestamp": moment_exact(t + 3), "type": "event_msg", "payload": {"type": "task_complete", "turn_id": turn}})
        mixes.append((fresh, read, out))
        cost = (fresh * 1.25 + read * 0.125 + out * 10) / 1e6 * 100  # Approximate fuel for the meter only.
        used = min(100.0, used + cost * rate * rng.uniform(0.8, 1.2) / 100)
        meters.append({"account": "acctA", "provider": "openai", "bucket": "weekly", "used": round(used, 3),
                       "reset": 1790856000 + 900000, "at": 1790856000 + t + 30, "plan": "pro"})
    return rows, meters


def moment_exact(t):
    return datetime.fromtimestamp(1790856000 + t, timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def claude_session(rng, sid, models=MODELS["claude"]):
    t = rng.randrange(0, 5000)
    rows = []
    uid = 0
    side = rng.random() < 0.3

    def item(kind, msg, **extra):
        nonlocal uid, t
        uid += 1
        t += rng.randrange(0, 5)
        row = {"type": kind, "timestamp": moment(rng, t), "uuid": f"u{uid}", "sessionId": sid, "message": msg}
        if side:
            row.update(isSidechain=True, agentId="agent1")
        row.update(extra)
        return row

    for turn in range(rng.randrange(1, 4)):
        rows.append(item("user", {"role": "user", "content": rng.choice(
            ["fix the bug", "Subject: x\nFrom: a@b.c", [{"type": "text", "text": "hi"}], rng.choice(VAPOR_PROMPTS)])}))
        model = rng.choice(models)
        n, _ = tokens(rng)
        usage = {"input_tokens": n(), "cache_creation_input_tokens": n(), "cache_read_input_tokens": n(), "output_tokens": n()}
        if rng.random() < 0.5:
            usage["cache_creation"] = {"ephemeral_5m_input_tokens": rng.choice([0, 2]), "ephemeral_1h_input_tokens": rng.choice([0, 4, 10 ** 6])}
        rid = f"r{turn}{rng.randrange(2)}"
        for step in range(rng.randrange(1, 3)):
            content = [{"type": "tool_use", "id": f"x{turn}{step}", "name": rng.choice(["Read", "Task", "Agent", "Bash"]), "input": {}}]
            rows.append(item("assistant", {"id": rid, "model": model, "usage": usage, "content": content},
                             requestId=f"q{turn}{step}"))
            rows.append(item("user", {"role": "user", "content": [{"type": "tool_result", "tool_use_id": f"x{turn}{step}",
                                                                       "content": "ok", "is_error": rng.random() < 0.2}]}))
        rows.append(item("assistant", {"id": rid, "model": model, "usage": dict(usage, output_tokens=usage["output_tokens"] + 5),
                                       "stop_reason": rng.choice(["end_turn", "tool_use", None]),
                                       "content": [{"type": "text", "text": "done"}]}))
    return rows


def claude_worker(rng, sid, agent, models=MODELS["claude"]):
    """A Claude Code worker transcript that often ends by handing back through a tool."""
    t = rng.randrange(0, 5000)
    rows = []

    def item(kind, msg, i):
        return {"type": kind, "timestamp": moment(rng, t + i), "uuid": f"{agent}u{i}", "sessionId": sid,
                "isSidechain": True, "agentId": agent, "message": msg}

    n, _ = tokens(rng)
    usage = {"input_tokens": n(), "cache_read_input_tokens": n(), "output_tokens": n()}
    rows.append(item("user", {"role": "user", "content": "Draft one section"}, 0))
    if rng.random() < 0.4:
        rows.append(item("assistant", {"id": f"{agent}m0", "model": rng.choice(models), "usage": usage,
                                       "stop_reason": "end_turn", "content": [{"type": "text", "text": "First draft."}]}, 1))
    name = rng.choice(["SubagentHandback", "StructuredOutput", "Bash"])
    text = [{"type": "text", "text": "Handing back."}] if rng.random() < 0.5 else []
    rows.append(item("assistant", {"id": f"{agent}m1", "model": rng.choice(models), "usage": usage,
                                   "stop_reason": rng.choice(["tool_use", "end_turn", None]),
                                   "content": text + [{"type": "tool_use", "id": f"{agent}h", "name": name, "input": {}}]}, 2))
    if rng.random() < 0.2:
        for row in rows:
            if row["type"] == "assistant":
                del row["message"]["id"]  # Rows with no message key, which never match each other.
    after = rng.random()
    if after < 0.3:
        rows.append(item("user", {"role": "user", "content": [{"type": "tool_result", "tool_use_id": f"{agent}h",
                                                               "content": "ok", "is_error": rng.random() < 0.5}]}, 3))
    elif after < 0.5:
        rows.append(item("assistant", {"id": rng.choice([f"{agent}m1", f"{agent}m2", None]), "model": rng.choice(models),
                                       "usage": usage, "stop_reason": rng.choice(["tool_use", "end_turn"]),
                                       "content": [{"type": "text", "text": "More."}]}, 4))
    return rows


def agy_session(rng):
    rows = []
    for step in range(1, rng.randrange(2, 8)):
        if step == 1 or rng.random() < 0.2:
            rows.append({"type": "USER_INPUT", "step_index": step, "created_at": moment(rng, step),
                         "content": "<USER_REQUEST>listen</USER_REQUEST>"})
        else:
            rows.append({"type": "PLANNER_RESPONSE", "source": "MODEL", "step_index": step, "created_at": moment(rng, step),
                         "model": rng.choice(MODELS["antigravity"]), "input_tokens": rng.choice([42, 0, 300_000]),
                         "cache_read_tokens": rng.choice([0, 7]), "output_tokens": rng.choice([6, 0]),
                         "phase": rng.choice(["final_answer", None]), "content": "done",
                         "status": rng.choice(["DONE", None, "error"])})
    return rows


def encode(rng, rows):
    lines = []
    for r in rows:
        if rng.random() < 0.12:
            r = mutate(rng, json.loads(json.dumps(r)))
        line = json.dumps(r, ensure_ascii=rng.random() < 0.5).encode()
        roll = rng.random()
        if roll < 0.02:
            line = b"{not json"
        elif roll < 0.03:
            line = b"[1, 2]"
        elif roll < 0.035:
            line = b"   "
        elif roll < 0.04:
            line = line + b" " * 70000  # Over the bounded line length.
        lines.append(line + b"\n")
        if rng.random() < 0.03:
            lines.append(lines[-1])  # Duplicate record.
    return lines


def dump_conn(conn):
    out = [("pragma", conn.execute("PRAGMA user_version").fetchone()[0], conn.execute("PRAGMA application_id").fetchone()[0])]
    out += [tuple(r) for r in conn.execute(
        "SELECT type,name,sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_autoindex%' ORDER BY type,name")]
    for (name,) in list(conn.execute("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")):
        out += [(name,) + tuple((type(v).__name__, v) for v in r)
                for r in conn.execute(f'SELECT rowid,* FROM "{name}" ORDER BY rowid')]
    return out


def dump_file(path):
    conn = sqlite3.connect(path)
    try:
        return dump_conn(conn)
    finally:
        conn.close()


report = {"cases": 0, "steps": 0, "commands": 0, "mismatches": [], "error_text": 0, "python_crashes": []}
coverage = {"sync_errors": 0, "command_errors": 0, "usage_errors": 0, "forecast_spans": 0, "forecast_fit_yes_no": 0,
            "calibrated_models": 0, "priced_calls": 0, "task_cohorts": 0, "receipt_reasons": {}}
report["coverage"] = coverage


def observe(argv, code, out):
    if code == 1:
        coverage["command_errors"] += 1
    elif code == 2:
        coverage["usage_errors"] += 1
    if code != 0 or argv[0] not in ("forecast", "fuel", "estimate"):
        return
    data = json.loads(out)
    if argv[0] == "forecast":
        for b in data.get("buckets", []):
            coverage["forecast_spans"] += (b.get("validation") or {}).get("spans") or 0
            coverage["forecast_fit_yes_no"] += b.get("fit") in ("yes", "no")
            coverage["calibrated_models"] += len(b.get("model_calibration") or {})
    if argv[0] == "fuel":
        coverage["priced_calls"] += data.get("priced_calls", 0)
    if argv[0] == "estimate":
        coverage["task_cohorts"] += len(data.get("cohorts", []))


def compare(case, label, python, rust):
    if python == rust:
        return
    if python.get("error") is not None and rust.get("error") is not None and \
            {k: v for k, v in python.items() if k != "error"} == {k: v for k, v in rust.items() if k != "error"}:
        report["error_text"] += 1
        return
    diff = {}
    for k in set(python) | set(rust):
        a, b = python.get(k), rust.get(k)
        if a != b:
            if isinstance(a, list) and isinstance(b, list):
                first = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
                diff[k] = {"index": first, "python": a[first] if first < len(a) else None,
                           "rust": b[first] if first < len(b) else None}
            else:
                diff[k] = (a, b)
    report["mismatches"].append({"case": case, "step": label, "difference": repr(diff)[:3000]})


def rust(argv, stdin=b""):
    proc = subprocess.run([BINARY, *argv], input=stdin, capture_output=True)
    err = proc.stderr.decode(errors="replace").strip()
    return proc.returncode, proc.stdout.decode(errors="replace"), err[len("trail: "):] if err.startswith("trail: ") else err


def python_cli(argv, stdin=b""):
    out, err = io.StringIO(), io.StringIO()
    saved = sys.stdin
    sys.stdin = io.TextIOWrapper(io.BytesIO(stdin))
    try:
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                code = cli.main(argv)
            except SystemExit as e:
                code = e.code
    except Exception as exc:  # A reference crash outside its handled exception types.
        return None, out.getvalue(), f"{type(exc).__name__}: {exc}"
    finally:
        sys.stdin = saved
    e = err.getvalue().strip()
    return code, out.getvalue(), e[len("trail: "):] if e.startswith("trail: ") else e


def run_case(case, root):
    rng = random.Random(options.seed * 100003 + case)
    py_db, rs_db = root / "py.sqlite3", root / "rs.sqlite3"
    conn = index.open_db(py_db)
    conn.close()
    shutil.copyfile(py_db, rs_db)
    os.chmod(rs_db, 0o600)
    files = []
    threads = [f"t{case}x{i}" for i in range(3)]
    for i, thread in enumerate(threads):
        parent = threads[0] if i and rng.random() < 0.5 else None
        files.append(("codex", root / f"rollout-{thread}.jsonl", encode(rng, codex_session(rng, thread, parent))))
    for i in range(rng.randrange(1, 3)):
        files.append(("claude", root / f"claude-{i}.jsonl", encode(rng, claude_session(rng, f"sid{case}{i}"))))
        workers = rng.randrange(3)
        if not workers and rng.random() < 0.3:
            # A workers folder behind a link, which a Mission receipt refuses before reading the session.
            (root / f"linked-{i}").mkdir()
            (root / f"claude-{i}").mkdir()
            (root / f"claude-{i}" / "subagents").symlink_to(root / f"linked-{i}")
        for w in range(workers):
            worker = root / f"claude-{i}" / "subagents" / f"agent-w{w}.jsonl"
            worker.parent.mkdir(parents=True, exist_ok=True)
            files.append(("claude", worker, encode(rng, claude_worker(rng, f"sid{case}{i}", f"w{w}"))))
    work_meters = []
    if rng.random() < 0.6:
        rows, work_meters = workload(rng, f"work{case}", 6000, rng.randrange(12, 45))
        files.append(("codex", root / f"rollout-work{case}.jsonl", [json.dumps(r).encode() + b"\n" for r in rows]))
    if rng.random() < 0.5:
        agy = root / "brain" / f"a{case}" / ".system_generated" / "logs" / "transcript.jsonl"
        agy.parent.mkdir(parents=True)
        files.append(("antigravity", agy, encode(rng, agy_session(rng))))
    py = index.open_db(py_db)
    try:
        for harness, path, lines in files:
            cut = rng.randrange(len(lines) + 1)
            chunks = [lines[:cut], lines[cut:]]
            if rng.random() < 0.3 and chunks[1]:
                # Leave a partial record at the end of the first write.
                tail = chunks[1][0]
                split = rng.randrange(1, len(tail))
                chunks = [chunks[0] + [tail[:split]], [tail[split:]] + chunks[1][1:]]
            if rng.random() < 0.1:
                chunks.append([b"rewritten\n"])  # Truncate and replace the file.
            for step, chunk in enumerate(chunks):
                mode = "wb" if step == 0 or chunk == [b"rewritten\n"] else "ab"
                with path.open(mode) as f:
                    f.writelines(chunk)
                opts = dict(keep_text=rng.random() < 0.3, rebuild=rng.random() < 0.1)
                if rng.random() < 0.1:
                    opts["project"] = rng.choice(["app", "Bad Alias", "x" * 90])
                if rng.random() < 0.1:
                    opts["account"] = rng.choice(["acct", "-bad"])
                try:
                    result = {"ok": list(index.sync_file(py, harness, path, **opts))}
                except CAUGHT as exc:
                    result = {"error": str(exc)}
                    coverage["sync_errors"] += 1
                    py.rollback()
                except Exception as exc:
                    report["python_crashes"].append({"case": case, "step": f"sync {path.name}", "error": f"{type(exc).__name__}: {exc}"})
                    return
                result["db"] = dump_conn(py)
                code, out, err = rust(["--db", str(rs_db), "parity-call", "sync_file"],
                                      json.dumps(dict(harness=harness, path=str(path), **opts)).encode())
                other = {"ok": json.loads(out)} if code == 0 else {"error": err, "code": code} if code != 1 else {"error": err}
                other["db"] = dump_file(rs_db)
                report["steps"] += 1
                compare(case, f"sync {path.name}#{step} {opts}", result, other)
    finally:
        py.close()

    def command(argv, stdin=b""):
        expected = departures.expected_receipt(MODULES, py_db, stdin) if argv[0] == "mission-receipt" else None
        code, out, err = python_cli(["--db", str(py_db), *argv], stdin)
        if code is None:
            report["python_crashes"].append({"case": case, "step": argv, "error": err})
            return
        rcode, rout, rerr = rust(["--db", str(rs_db), *argv], stdin)
        if argv[0] == "mission-receipt" and rcode == 0:
            reasons = coverage["receipt_reasons"]
            reason = json.loads(rout).get("reason", "settled")
            reasons[reason] = reasons.get(reason, 0) + 1
        rout = departures.normalize_receipt(rout, expected)
        a = {"code": code, "out": out, "db": dump_file(py_db)}
        b = {"code": rcode, "out": rout, "db": dump_file(rs_db)}
        if code == 1:
            a["error"] = err
        if rcode == 1:
            b["error"] = rerr
        if code == 2:
            a.pop("out"), b.pop("out")
        report["commands"] += 1
        observe(argv, code, out)
        compare(case, " ".join(argv), a, b)

    # Mission receipts over the indexed sessions, each with the reason the reference port expects.
    for harness, path, _ in files:
        if path.parent == root and rng.random() < 0.7:
            ident = path.stem[len("rollout-"):] if harness == "codex" else f"sid{case}{path.stem.split('-')[-1]}"
            if harness == "antigravity":
                continue
            started = rng.choice([0, 0, 1790856000 + 2500, 1900000000])
            manifest = {"started_at_secs": started, "sources": [{"harness": harness, "id": ident, "path": str(path)}]}
            command(["mission-receipt"], json.dumps(manifest).encode())
    base = 1790856000
    accounts = ["acctA", "acctB"]
    for t in threads:
        if rng.random() < 0.6:
            command(["bind-window", "--provider", "openai", "--session", t, "--account", rng.choice(accounts),
                     "--from", str(base - rng.randrange(0, 100)), "--until", str(base + rng.randrange(0, 90000))])
    if work_meters:
        command(["bind-window", "--provider", "openai", "--session", f"work{case}", "--account", "acctA",
                 "--from", str(base), "--until", str(base + 200000)])
        command(["meter-batch"], json.dumps(work_meters).encode())
        last = work_meters[-1]["at"]
        for extra in ([], ["--fuel", "1"], ["--fuel", "30"], ["--fuel", "500"],
                      ["--model", "gpt-6.2-sol", "--mix", "300000", "100000", "0", "20000"],
                      ["--model", "gpt-6.2-sol", "--mix", "9000000", "0", "0", "900000"], ["--model", "gpt-6.2-sol"]):
            command(["forecast", "--account", "acctA", "--as-of", str(last + rng.randrange(1, 3000))] + extra)
    meters = []
    reset = base + 20000
    used = 0.0
    for i in range(rng.randrange(0, 40)):
        at = base + i * rng.choice([30, 300, 900])
        used = min(100, used + rng.choice([0, 0, 1.5, 2, 4, 7]))
        if rng.random() < 0.05:
            used, reset = 0.0, reset + 10080 * 60
        meters.append({"account": rng.choice(accounts), "provider": rng.choice(["openai", "openai", "anthropic"]),
                       "bucket": rng.choice(["weekly", "weekly", "session", "group-fable-weekly"]),
                       "used": used, "reset": reset, "at": at, "plan": rng.choice(["pro", "pro", "Claude Ultra", None])})
    if meters and rng.random() < 0.15:
        meters[rng.randrange(len(meters))] = mutate(rng, dict(meters[0]))
    for start in range(0, len(meters), 15):
        command(["meter-batch"], json.dumps(meters[start:start + 15]).encode())
    if rng.random() < 0.4:
        command(["plan", "--account", "acctA", "--provider", rng.choice(["openai", "anthropic"]),
                 "--sku", rng.choice(["ChatGPT Pro 200", "Claude Ultra", "Custom"]), "--at", str(base + rng.randrange(-100, 3000))])
    code, out, _ = rust(["--db", str(rs_db), "list", "--limit", "1000"])
    exchanges = [e["id"] for e in json.loads(out)["exchanges"]] if code == 0 else []
    for e in exchanges[:6]:
        command(["show", e])
        command(["fuel", "--exchange", e])
    if exchanges:
        for k in range(rng.randrange(1, 4)):
            linked = rng.sample(exchanges, min(len(exchanges), rng.randrange(1, 4)))
            argv = ["task", f"task{k}", "--kind", rng.choice(["feature", "bug"]), "--outcome",
                    rng.choice(["accepted", "failed", "open", "abandoned"])]
            for e in linked:
                argv += ["--exchange", e]
            if rng.random() < 0.5:
                argv += ["--budget", rng.choice(["0", "1.5", "40"])]
            command(argv)
        command(["estimate", "--kind", "feature", "--budget", "3"])
        command(["fuel", "--task", "task0"])
    for account in accounts:
        for as_of in (base + 1000, base + 12000, base + 40000):
            argv = ["forecast", "--account", account, "--as-of", str(as_of)]
            argv += rng.choice([[], ["--fuel", "2"], ["--fuel", "50", "--model", "gpt-6.2-sol"],
                                ["--model", "claude-fable-5-2", "--mix", "1000", "20000", "300", "4000"],
                                ["--bucket", "weekly"], ["--model", "claude-opus-5-5"]])
            command(argv)
        command(["fuel", "--account", account, "--month", "2026-10", "--fee", "200"])
    for argv in (["status", "--json", "--since", "2026-09-01"], ["status", "--since", "2026-09-01"], ["accounts"],
                 ["list", "--limit", str(rng.randrange(1, 5))], ["export", "--format", "exchanges"],
                 ["export", "--format", "exchanges", "--include-text"], ["fuel", "--month", "2026-10"], ["fuel"]):
        command(argv)
    report["cases"] += 1


def main():
    for case in range(options.cases):
        # Resolved, so Mission receipts accept the transcript paths.
        root = Path(tempfile.mkdtemp(prefix="trail-fuzz-")).resolve()
        try:
            run_case(case, root)
        finally:
            shutil.rmtree(root, ignore_errors=True)
    report["departures"] = [dict(d, applied=departures.applied[d["id"]]) for d in DEPARTURES]
    print(json.dumps(report, indent=2, default=repr))
    return 1 if report["mismatches"] or FAILED_DEPARTURES or not report["cases"] else 0


if __name__ == "__main__":
    raise SystemExit(main())
