#!/usr/bin/env python3
# Copyright (c) 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Test an extracted reader with synthetic records and a new profile."""

import base64
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile


def exercise(program, home):
    env = {name: os.environ[name] for name in ("PATH", "SYSTEMROOT", "WINDIR") if name in os.environ}
    env.update(USERPROFILE=str(home), APPDATA=str(home), LOCALAPPDATA=str(home), TEMP=str(home), TMP=str(home))
    if os.name != "nt":
        env["HOME"] = str(home)

    def run(*args, body=None, refuse=False):
        data = json.dumps(body).encode() if body is not None else b""
        result = subprocess.run([program, *args], env=env, cwd=home, input=data, capture_output=True, timeout=10)
        if refuse:
            assert result.returncode != 0 and not result.stdout, (args, result.returncode)
            return
        assert result.returncode == 0, (args, result.returncode, result.stderr)
        assert b"private-synthetic" not in result.stdout
        return json.loads(result.stdout)

    database = home / ".local" / "share" / "vapor-trail" / "trail.sqlite3"
    native = "12345678-4321-4000-8000-123456789abc"
    source = home / ".claude" / "projects" / "Studio" / (native + ".jsonl")
    source.parent.mkdir(parents=True)
    pdf = base64.b64encode(b"%PDF-1.7\n%%EOF\n").decode()
    parts = [
        {"type": "text", "text": "Public answer."},
        {"type": "text", "thought": True, "text": "private-synthetic"},
        {"inlineData": {"mimeType": "application/pdf", "data": pdf}, "caption": "Score"},
    ]
    with source.open("x", encoding="utf-8") as file:
        for i, role in enumerate(("user", "assistant")):
            message = dict(role=role, content="Show the score.")
            if i:
                message.update(content=parts, id="reply", model="claude-sonnet-4-6", stop_reason="end_turn")
            line = dict(type=role, timestamp=f"2026-12-17T12:00:0{i}.000Z", sessionId=native,
                        uuid="item" + str(i), message=message)
            file.write(json.dumps(line) + "\n")
    run("sync", "--claude", source)
    assert database.is_file()
    exchange, = run("list")["exchanges"]
    selected = dict(session_id=exchange["session_id"], exchange_id=exchange["id"])
    turn = run("summary-input", body=selected)
    segment, = turn["segments"]
    assert segment["final_reply"] == "Public answer." and pdf not in json.dumps(turn)
    media, = segment["attachments"]
    assert (media["kind"], media["label"]) == ("document", "Score")
    request = dict(selected, expected_revision=turn["source_revision"], attachment_id=media["id"])
    assert run("summary-attachment", body=request)["base64"] == pdf
    wrong = dict(request, expected_revision="0" * 64)
    assert run("summary-attachment", body=wrong)["action"] == "unavailable"
    with sqlite3.connect(database) as db:
        assert db.execute("SELECT prompt,final FROM exchanges").fetchall() == [(None, None)]
    db.close()
    replacement = source.with_suffix(".new")
    replacement.write_bytes(source.read_bytes())
    replacement.replace(source)
    assert run("summary-input", body=selected)["action"] == "unavailable"
    run("sync", "--claude", source)
    assert run("summary-input", body=selected)["action"] == "ready"
    if os.name == "nt":
        # Replacing a registered parent with a junction to the very same file
        # cannot grant discovery, replay, an explicit read, or an export.
        studio = source.parent
        original = home / "original"
        studio.rename(original)
        subprocess.run(["cmd.exe", "/d", "/c", "mklink", "/J", ".claude\\projects\\Studio", "original"],
                       env=env, cwd=home, check=True, stdout=subprocess.DEVNULL, timeout=10)
        try:
            assert run("sync")["unchanged"] == 0
            assert run("summary-input", body=selected)["action"] == "unavailable"
            run("sync", "--claude", source, refuse=True)
            run("export", "--format", "exchanges", "--output", studio / "out", refuse=True)
            assert not (original / "out").exists()
        finally:
            studio.rmdir()
            original.rename(studio)
        assert run("summary-input", body=selected)["action"] == "ready"
    source.rename(source.with_suffix(".gone"))
    assert run("summary-attachment", body=request)["action"] == "unavailable"

    if os.name == "nt":
        # A directory junction must not redirect a database write or native read.
        (home / "storage").mkdir()
        subprocess.run(["cmd.exe", "/d", "/c", "mklink", "/J", "alias", "storage"], env=env, cwd=home,
                       check=True, stdout=subprocess.DEVNULL, timeout=10)
        try:
            run("--db", home / "alias" / "store" / "trail.sqlite3", "list", refuse=True)
            assert not list((home / "storage").iterdir())
            (home / "storage" / "source.jsonl").write_bytes(source.with_suffix(".gone").read_bytes())
            run("sync", "--claude", home / "alias" / "source.jsonl", refuse=True)
        finally:
            (home / "alias").rmdir()

        # Reopening fails even if the database has valid bytes and the same name.
        # Use only our new disposable database for this permission change.
        subprocess.run(["icacls.exe", database, "/grant", "*S-1-1-0:(R)"], env=env, cwd=home,
                       check=True, stdout=subprocess.DEVNULL, timeout=10)
        run("list", refuse=True)
    print("Verified metadata-only sync, exact reply, separate PDF, stale revision, replacement, and withdrawal.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="trail reader ") as directory:
        exercise(Path(sys.argv[1]).resolve(strict=True), Path(directory))
