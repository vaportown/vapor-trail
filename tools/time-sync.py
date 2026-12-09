#!/usr/bin/env python3
"""Time a first `trail sync` over a generated set of Claude Code transcripts.

CI runs this against the glibc and the musl release binaries, so the logs show how the two
builds compare on the same work. It prints the binary size and the median of several runs,
each into a new database. It is a measurement, not a limit: nothing fails on the time.

Usage: python3 -I tools/time-sync.py BINARY [--sessions N] [--turns N] [--runs N]
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time


def session(index: int, turns: int) -> str:
    rows = []
    sid = f"timing-{index}"
    for turn in range(turns):
        moment = f"2026-12-01T{turn // 60 % 24:02d}:{turn % 60:02d}:00Z"
        rows.append({"type": "user", "timestamp": moment, "uuid": f"u{turn}", "sessionId": sid,
                     "message": {"role": "user", "content": f"fix bug {turn}"}})
        for step in range(3):
            usage = {"input_tokens": 1000 + turn, "cache_creation_input_tokens": 2000,
                     "cache_read_input_tokens": 40000 + step, "output_tokens": 300}
            rows.append({"type": "assistant", "timestamp": moment, "uuid": f"a{turn}-{step}", "sessionId": sid,
                         "requestId": f"q{turn}-{step}",
                         "message": {"id": f"r{turn}", "model": "claude-opus-5-5", "usage": usage,
                                     "content": [{"type": "tool_use", "id": f"x{turn}-{step}", "name": "Bash", "input": {}}]}})
            rows.append({"type": "user", "timestamp": moment, "uuid": f"t{turn}-{step}", "sessionId": sid,
                         "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": f"x{turn}-{step}",
                                                                  "content": "ok", "is_error": False}]}})
        rows.append({"type": "assistant", "timestamp": moment, "uuid": f"f{turn}", "sessionId": sid, "requestId": f"q{turn}-end",
                     "message": {"id": f"r{turn}", "model": "claude-opus-5-5", "stop_reason": "end_turn",
                                 "usage": {"input_tokens": 10, "cache_creation_input_tokens": 0,
                                           "cache_read_input_tokens": 50000, "output_tokens": 500},
                                 "content": [{"type": "text", "text": "done"}]}})
    return "".join(json.dumps(row) + "\n" for row in rows)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--sessions", type=int, default=200)
    parser.add_argument("--turns", type=int, default=40)
    parser.add_argument("--runs", type=int, default=5)
    args = parser.parse_args()
    binary = str(args.binary.resolve())

    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch)
        source = root / "claude" / "project"
        source.mkdir(parents=True)
        for index in range(args.sessions):
            (source / f"session-{index}.jsonl").write_text(session(index, args.turns), encoding="utf-8")
        size = sum(path.stat().st_size for path in source.iterdir())
        env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": str(root / "home")}
        times = []
        for run in range(args.runs):
            db = root / f"run-{run}.sqlite3"
            start = time.perf_counter()
            done = subprocess.run([binary, "--db", str(db), "sync", "--claude", str(root / "claude")],
                                  env=env, capture_output=True, check=True)
            times.append(time.perf_counter() - start)
            indexed = json.loads(done.stdout)["indexed"]
            if indexed != args.sessions:
                raise SystemExit(f"indexed {indexed} of {args.sessions} transcripts")

    print(f"binary: {args.binary} ({args.binary.stat().st_size} bytes)")
    print(f"first sync of {args.sessions} transcripts ({size} bytes): "
          f"median {statistics.median(times) * 1000:.0f} ms, runs {', '.join(f'{t * 1000:.0f}' for t in times)} ms")


if __name__ == "__main__":
    main()
