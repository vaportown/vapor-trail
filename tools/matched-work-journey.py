#!/usr/bin/env python3
# Copyright (c) 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""Exercise the published Trail interface with generated data and a private index."""
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import sys
import tempfile
from collections import Counter


def encode(value):
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False, sort_keys=True).encode()


def digest(value):
    return hashlib.sha256(encode(value)).hexdigest()


def records(case):
    return [
        {"name": ["north", "café", "βeta", "south"][(i + case) % 4],
         "active": (i + case) % 5 != 0, "amount": (11 * i - 9 * case) % 53 - 17}
        for i in range(240 + 13 * case)
    ]


def oracle(data):
    with sqlite3.connect(":memory:") as db:
        db.execute("CREATE TABLE events(name TEXT COLLATE BINARY, active INT, amount INT)")
        db.executemany("INSERT INTO events VALUES (:name,:active,:amount)", data)
        return digest(list(db.execute(
            "SELECT name,SUM(amount) FROM events WHERE active GROUP BY name ORDER BY name"
        )))


def worker():
    data, fault = json.load(sys.stdin)
    sums = Counter()
    for event in data:
        if event["active"]:
            sums[event["name"]] += event["amount"]
        if fault == "interrupt":
            os.kill(os.getpid(), signal.SIGTERM)
    if fault == "fail":
        sums["north"] += 1
    sys.stdout.buffer.write(encode(sorted(sums.items())))
    return 1 if fault == "fail" else 0


def execute(args):
    data, fault, environment = args
    with tempfile.TemporaryFile() as request, tempfile.TemporaryFile() as output:
        request.write(encode([data, fault]))
        request.seek(0)
        proc = subprocess.Popen([sys.executable, "-I", __file__, "--worker"], stdin=request,
                                stdout=output, env=environment)
        _, status, usage = os.wait4(proc.pid, 0)
        proc.returncode = os.waitstatus_to_exitcode(status)
        expected = {"interrupt": -signal.SIGTERM, "fail": 1, None: 0}
        assert proc.returncode == expected[fault]
        output.seek(0)
        rows = [] if fault == "interrupt" else json.load(output)
        return rows, round((usage.ru_stime + usage.ru_utime) * 1_000_000)


def synthetic_transcript(path, attempt, metered, outcome):
    def event(kind, payload):
        return {"type": kind, "payload": payload, "timestamp": "2026-01-01T00:00:00Z"}
    events = [
        event("session_meta", {"id": attempt}),
        event("turn_context", {"turn_id": attempt, "model": "gpt-6.2-sol"}),
        event("event_msg", {"type": "user_message", "message": "Summarize the generated events."}),
    ]
    if metered:
        events.append(event("token_usage_record", {
            "response_id": attempt, "thread_id": attempt, "turn_id": attempt, "root_turn_id": attempt,
            "model": "gpt-6.2-sol", "usage": {"input_tokens": 1000, "cached_input_tokens": 200, "output_tokens": 100},
        }))
    events.append(event("event_msg", {"type": "turn_aborted" if outcome == "interrupted" else "task_complete",
                                      "turn_id": attempt, "last_agent_message": "Calculated the partial result."}))
    path.write_bytes(b"\n".join(encode(row) for row in events) + b"\n")


def journey(binary, home):
    env = {"HOME": str(home), "TMPDIR": str(home), "PATH": "/usr/bin:/bin", "LANG": "C"}
    base = [binary, "--db", str(home / "trail.sqlite3")]

    def cli(*args, body=None, success=True):
        result = subprocess.run(base + list(args), input=encode(body) if body is not None else b"",
                                capture_output=True, env=env, timeout=15)
        assert (result.returncode == 0) == success, (args, result.stderr.decode())
        if not success:
            return result.stderr.decode()
        return json.loads(result.stdout) if result.stdout.strip() else None

    assert not (home / "trail.sqlite3").exists()
    cli("work-comparison", "show", "absent", success=False)
    assert not (home / "trail.sqlite3").exists()
    data = [records(i) for i in range(4)]
    criterion = digest("UTF-8 sorted active group sums; SQLite oracle; version 1")
    manifest = {"version": 1, "id": "event-rollup", "host": "fixture-host", "criterion_sha256": criterion,
                "solo_config_sha256": digest("one process"), "delegated_config_sha256": digest("two process shards"),
                "cases": []}
    for number, events in enumerate(data):
        case_id = f"case-{number}"
        case = {"id": case_id, "input_sha256": digest(events), "expected_sha256": oracle(events)}
        for arm in ("solo", "delegated"):
            task = f"{arm}-{case_id}"
            cli("task", task, "--kind", "event-rollup")
            case[arm] = {"task": task, "turn": f"origin-{task}", "mission": f"mission-{arm}"}
        manifest["cases"].append(case)
    ingest = lambda **kw: cli("work-comparison", "import", body={"manifest": manifest, **kw})
    show = lambda: cli("work-comparison", "show", manifest["id"])
    ingest()
    assert show()["solo"]["sample"]["unjudged"] == 4

    attempts, seals, judgments = [], [], []
    transcripts = home / "transcripts"
    transcripts.mkdir()
    for arm, size in (("solo", 1), ("delegated", 2)):
        for number, (case, events) in enumerate(zip(manifest["cases"], data)):
            task = case[arm]["task"]
            case_attempts = []
            shards = Counter()
            groups = []
            if number == 1:
                groups.append([(0, 1, "interrupt")])
            groups.append([(i, 2 if number == 1 and i == 0 else 1, "fail" if number == 2 and i == 0 else None)
                           for i in range(size)])
            for group in groups:
                jobs = [(events[i::size], fault, env) for i, _, fault in group]
                with concurrent.futures.ThreadPoolExecutor(max_workers=len(jobs)) as pool:
                    for (index, serial, fault), (rows, cpu_us) in zip(group, pool.map(execute, jobs)):
                        shards.update(dict(rows))
                        identity = f"{task}-worker-{index}-attempt-{serial}"
                        outcome = {"interrupt": "interrupted", "fail": "failed", None: "completed"}[fault]
                        attempt = {"id": identity, "task": task, "step": ["aggregate", f"shard-{index}"],
                                   "pass": "mission-" + digest([task, serial])[:32], "outcome": outcome, "cpu_us": cpu_us}
                        attempts.append(attempt)
                        case_attempts.append(identity)
                        synthetic_transcript(transcripts / f"{identity}.jsonl", identity,
                                             not (arm == "delegated" and number == 3 and index == 1), outcome)
            seals.append({"task": task, "attempts": case_attempts})
            if number != 3:
                judgments.append({"task": task, "criterion_sha256": criterion, "input_sha256": case["input_sha256"],
                                  "output_sha256": digest(sorted(shards.items()))})

    # Index the native synthetic receipts and use only the CLI's ordinary exchange and task identifiers.
    for attempt in attempts:
        identity = attempt["id"]
        cli("sync", "--codex", str(transcripts / f"{identity}.jsonl"), "--project", identity)
        [exchange] = cli("list", "--project", identity)["exchanges"]
        attempt["exchange"] = exchange["id"]
        cli("task", attempt["task"], "--exchange", attempt["exchange"])
    for percentage, when in ((30, 100), (35, 110)):
        cli("meter", "--account", "fixture-payer", "--provider", "openai", "--bucket", "short",
            "--used", str(percentage), "--at", str(when), "--reset", "200")
    windows = [{"arm": "solo", "provider": "openai", "bucket": "short", "account": "fixture-payer",
                "start_at": 100, "end_at": 110}]
    # Rejected fields and enum values must stay out of CLI diagnostics.
    sentinel = "private-rejected-field-or-value"
    for rejected in ({"manifest": manifest, sentinel: 17},
                     {"manifest": manifest, "attempts": [dict(attempts[0], outcome=sentinel)]}):
        error = cli("work-comparison", "import", body=rejected, success=False)
        assert sentinel not in error and "invalid comparison batch at line" in error
    cli("work-comparison", "import", body={"manifest": manifest, "attempts": [
        dict(attempts[0], **{"pass": "not-a-mission-run"})]}, success=False)
    # Two simultaneous deliveries can race after a transfer. Each runs a fresh CLI process.
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        futures = [pool.submit(ingest, attempts=attempts[:1]) for _ in range(2)]
        assert all(f.result()["attempts"] == 1 for f in futures)
    ingest(attempts=list(reversed(attempts)), seals=seals, judgments=judgments, meter_windows=windows)
    report = show()
    ingest(attempts=attempts, seals=seals, judgments=judgments, meter_windows=windows)
    assert show() == report
    for arm, count, priced in (("solo", 5, 5), ("delegated", 9, 8)):
        result = report[arm]
        assert result["sample"] == {"matched": 4, "inventory_closed": 4, "confirmed_success": 2, "failed": 1,
                                    "unjudged": 1, "confirmed_share_of_all": 0.5, "judged": 3, "success_share_of_judged": 2/3}
        assert result["execution_host"]["timed_attempts"] == count and result["execution_host"]["total_worker_cpu_us"] > 0
        price = result["estimated_api_equivalent"]
        assert price["attempts"] == count and price["fully_priced_attempts"] == priced, result
        assert price["known_microfuel"] > 0 and price["final_fuel_per_success"] is None
        assert (price["fuel_per_confirmed_success"] is not None) == (arm == "solo")
        receipts = [a for c in result["cases"] for a in c["attempts"]]
        interrupted = [a for a in receipts if a["receipt"]["outcome"] == "interrupted"]
        failed = [a for a in receipts if a["receipt"]["outcome"] == "failed"]
        assert len(interrupted) == len(failed) == 1
        assert all(a["usage"]["known_microfuel"] > 0 for a in interrupted + failed)
        assert result["subscription"]["attributable_usage_pp"] is None
    assert report["solo"]["subscription"]["account_window"]["observed_change_pp"] == 5
    assert report["delegated"]["subscription"]["account_window"] is None

    conflict = dict(attempts[0], task=attempts[-1]["task"])
    cli("work-comparison", "import", body={"manifest": manifest, "attempts": [conflict]}, success=False)
    assert show() == report
    linked_directory = home / "directory-alias"
    linked_directory.symlink_to(home, target_is_directory=True)
    base[-1] = str(linked_directory / "trail.sqlite3")
    assert show() == report
    final_link = home / "file-alias"
    final_link.symlink_to(home / "trail.sqlite3")
    base[-1] = str(final_link)
    cli("work-comparison", "show", manifest["id"], success=False)
    return report


if __name__ == "__main__":
    if sys.argv[1:] == ["--worker"]:
        sys.exit(worker())
    with tempfile.TemporaryDirectory(prefix="trail-work-comparison-") as scratch:
        print(json.dumps(journey(str(Path(sys.argv[1]).resolve()), Path(scratch)), indent=2))
