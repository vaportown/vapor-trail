#!/usr/bin/env python3
# Copyright (c) 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Exercise the commands shared by Unix and Windows in an empty profile."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def check(binary, home):
    env = {name: os.environ[name] for name in ("PATH", "SYSTEMROOT", "WINDIR") if name in os.environ}
    for name in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_DATA_HOME", "XDG_CACHE_HOME"):
        env[name] = str(home)
    env["TRAIL_DB"] = str(home / "forbidden.sqlite3")

    def run(*args, data=None, code=0):
        body = b"" if data is None else json.dumps(data).encode()
        result = subprocess.run([binary, *args], cwd=home, env=env, input=body, capture_output=True, timeout=10)
        assert result.returncode == code, (args, result.returncode, result.stderr)
        if code:
            assert not result.stdout and b"private test" not in result.stderr
            return None
        return result.stdout

    assert run("--version").startswith(b"vapor-trail ")
    assert b"MIT License" in run("licenses")
    # spec[verify summary.chapter.same-call]
    # One host result supplies the turn, chapter decision and running summary.
    first = dict(turn=1, revision=1, previous_revision=0, starts_chapter=True,
                 turn_summary="First result", chapter_summary="Read the plan")
    second = dict(first, turn=2, previous_revision=1, starts_chapter=False,
                  turn_summary="Second result", chapter_summary="Read and verified the plan")
    page = dict(finished_turns=2, digests=[first, second])
    assert json.loads(run("--db", ":memory:", "chapters", data=page))["latest_turn"]["turn"] == 2
    expanded = json.loads(run("chapters", "--expand", "1", data=page))
    assert expanded["latest_turn"] is None
    assert expanded["chapters"][0]["summary"] == second["chapter_summary"]
    assert expanded["chapters"][0]["turns"] == [
        {"turn": 1, "summary": "First result"}, {"turn": 2, "summary": "Second result"}
    ]

    # A correction changes all three fields together, even if the older
    # revision arrives last. An incomplete correction must emit no text.
    corrected = dict(second, revision=2, starts_chapter=True,
                     turn_summary="Drafted the announcement", chapter_summary="Prepared release notes")
    revised = dict(page, digests=[first, corrected, second])
    reader = json.loads(run("chapters", "--expand", "2", data=revised))
    assert reader["chapters"] == [
        {"first_turn": 1, "last_turn": 1, "summary": first["chapter_summary"]},
        {"first_turn": 2, "last_turn": 2, "summary": corrected["chapter_summary"],
         "turns": [{"turn": 2, "summary": corrected["turn_summary"]}]},
    ]
    for field in ("turn_summary", "starts_chapter", "chapter_summary"):
        partial = corrected.copy()
        del partial[field]
        run("chapters", data=dict(page, digests=[dict(first, turn_summary="private test"), partial, second]), code=1)

    first["revision"] = 2
    stale = json.loads(run("chapters", data=page))
    assert stale["pending_from"] == 2 and stale["latest_turn"]["turn"] == 1
    first.update(exchange_id="private test")
    run("chapters", data=page, code=1)
    run("--db", ":memory:", "chapters", data=page, code=1)

    report = dict(provider="anthropic", model="claude-sonnet-4-6", input=1000, output=100, cache_read=0, cache_write=0)
    assert json.loads(run("helper-receipt", data=report))["microfuel"] == 450000
    assert json.loads(run("helper-receipt", data=dict(report, model="unknown")))["microfuel"] is None
    run("helper-receipt", data=dict(report, input="private test"), code=1)
    batch = [report, dict(report, model="unknown"), dict(report, cache_write=30, cache_write_1h=10)]
    assert json.loads(run("helper-receipt", "--batch", data=batch)) == [
        json.loads(run("helper-receipt", data=item)) for item in batch
    ]
    run("helper-receipt", "--batch", data=[report, dict(report, input="private test")], code=1)
    if os.name == "nt":
        for command in ("install", "refresh-prices"):
            run(command, code=2)
    assert not list(home.iterdir()), "The command wrote to the isolated profile"
    print("Verified chapter expansion, stale and unverified input, and priced and unpriced receipts.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        check(Path(sys.argv[1]).resolve(strict=True), Path(directory))
