#!/usr/bin/env python3
# Copyright (c) 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Replay corrections and exclusions against a packaged Trail in a disposable profile."""

from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile


SESSION = "0b5e7c1d-8f4a-4c2e-9a71-3d6f2b8e4c10"


def turn(index, units=1, reply="Done."):
    def row(role, **body):
        return (json.dumps({
            "type": role, "uuid": f"{role}-{index}", "sessionId": SESSION,
            "timestamp": f"2026-10-01T12:00:0{index}.000Z", "message": dict(role=role, **body),
        }) + "\n").encode()

    return row("user", content="Draft a section") + row(
        "assistant", id=f"answer-{index}", model="claude-fable-5", stop_reason="end_turn",
        usage={"input_tokens": units * 200000, "output_tokens": 20000},
        content=[{"type": "text", "text": reply}])


def exercise(binary, home):
    env = {key: os.environ[key] for key in ("PATH", "SYSTEMROOT", "WINDIR") if key in os.environ}
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_DATA_HOME", "XDG_CACHE_HOME"):
        env[key] = str(home)
    source = home / (SESSION + ".jsonl")
    # On Windows the database folder must have the private access list Trail
    # creates. Let the first command create it inside the temporary profile.
    folder = home / "private"
    database = folder / "index.sqlite3"
    manifest = json.dumps({"started_at_secs": 0, "sources": [
        {"harness": "claude", "id": SESSION, "path": str(source)},
    ]}).encode()
    observations = {}

    def run(*args, body=b""):
        result = subprocess.run([binary, "--db", database, *args], cwd=home, env=env, input=body,
                                capture_output=True, timeout=15)
        if result.returncode:
            raise ValueError(f"{args[0]} exited {result.returncode}: {result.stderr.decode(errors='replace')}")
        return json.loads(result.stdout)

    def record(step, actual, expected):
        if step in observations or json.dumps(actual) != json.dumps(expected):
            raise ValueError(f"{step}: expected {expected}, got {actual}")
        observations[step] = actual

    # spec[verify trail.content.retain-opt-in]
    def sync(step, *flags):
        run("sync", "--claude", source, *flags)
        with closing(sqlite3.connect(database)) as db:
            flags = db.execute("SELECT blocked,prompt IS NULL,final IS NULL FROM exchanges").fetchall()
            visible = db.execute("SELECT count(*) FROM trail_usage").fetchone()[0]
        record(step, [flags, visible], [[(1, 1, 1)], 0])

    # spec[verify trail.settle.final]
    # spec[ref mission.fuel.stop]
    def read(step, expected):
        for name, options, field, other in [
            ("live", ["--live"], "observed_microfuel", "microfuel"),
            ("final", [], "microfuel", "observed_microfuel"),
        ]:
            result = run("mission-receipt", *options, body=manifest)
            if other in result or field not in result:
                raise ValueError(f"{step}: wrong receipt fields {list(result)}")
            wanted = [None, expected] if isinstance(expected, str) else [expected, None]
            record(f"{step}/{name}", [result[field], result.get("reason")], wanted)

    # spec[verify fuel.turn.recorded]
    def turns(step, expected):
        with closing(sqlite3.connect(database)) as db:
            ids = db.execute("SELECT id FROM exchanges ORDER BY started,rowid").fetchall()
        reports = [run("turn-fuel", ident) for ident, in ids]
        record(f"{step}/turns", [[r["granularity"], r["microfuel"]] for r in reports],
               [["turn", amount * 1_000_000] for amount in expected])

    # The two edge records keep the edit outside both cursor anchors. At
    # $10/M input and $50/M output, each unedited call costs 300 fuel.
    def history(units):
        return turn(1) + turn(2, units) + turn(3)

    def correct(contents):
        stamp = source.stat()
        source.write_bytes(contents)
        os.utime(source, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
        changed = source.stat()
        if (stamp.st_size, stamp.st_mtime_ns) != (changed.st_size, changed.st_mtime_ns):
            raise ValueError("could not reproduce a correction with unchanged metadata")

    source.write_bytes(history(1))
    read("initial", 900_000_000)
    turns("initial", [300, 300, 300])
    correct(history(2))
    read("corrected", 1_100_000_000)
    turns("corrected", [300, 500, 300])
    appended = history(1) + turn(4)
    source.write_bytes(appended)
    read("corrected-and-appended", 1_200_000_000)
    turns("corrected-and-appended", [300, 300, 300, 300])
    source.write_bytes(appended[:-1] + b" ")
    read("partial", "incomplete_source")
    source.write_bytes(appended)
    read("restored", 1_200_000_000)
    turns("restored", [300, 300, 300, 300])
    # Shift 200 fuel between interior turns. Neither the total nor the
    # cursor anchors can distinguish these histories.
    correct(history(2) + turn(4))
    read("second", 1_400_000_000)
    turns("second", [300, 500, 300, 300])
    correct(turn(1) + turn(2) + turn(3, 2) + turn(4))
    read("third", 1_400_000_000)
    turns("third", [300, 300, 500, 300])

    source.write_bytes(turn(1, reply="Subject: sample"))
    database = folder / "metadata.sqlite3"
    sync("fresh")
    database = folder / "retained.sqlite3"
    sync("opt-in", "--include-text")
    stamp = source.stat()
    os.utime(source, ns=(stamp.st_atime_ns, stamp.st_mtime_ns + 2_000_000_000))
    sync("replayed")
    read("excluded", "blocked_exchange")
    sync("rebuilt", "--rebuild")
    read("excluded-after-rebuild", "blocked_exchange")
    return observations


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        results = exercise(Path(sys.argv[1]).resolve(), Path(folder).resolve())
        for step, result in sorted(results.items()):
            print(json.dumps([step, result], separators=(",", ":")))
