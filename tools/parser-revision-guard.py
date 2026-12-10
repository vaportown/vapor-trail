#!/usr/bin/env python3
# Copyright (c) 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Stop a release whose parser revision rose until someone names the Vapor release that reads it.

Trail stores `PARSER_REVISION` (in `src/index.rs`) with every source it indexes, and an
older Trail refuses a source that a newer revision indexed. Vapor bundles Trail, so a
release that raises the revision stops every older Vapor from syncing those sources.

The guard compares the revision in the working tree with its value at a release tag.
When it rose, `parser-revision.ack` must hold the new revision on its first line and,
on its second, the Vapor release that bundles a Trail able to read it, for example
`Vapor 0.8.0`. A revision that fell always fails.

    python3 -I tools/parser-revision-guard.py --since v0.2.1
    python3 -I tools/parser-revision-guard.py --self-test
"""

from __future__ import annotations

import argparse
from pathlib import Path
import re
import subprocess
import sys
import tempfile

SOURCE = "src/index.rs"
ACK = "parser-revision.ack"
REVISION = re.compile(r"^pub const PARSER_REVISION: i64 = (\d+);$", re.M)
VAPOR_RELEASE = re.compile(r"\bVapor v?\d+\.\d+(?:\.\d+)?\b")


def revision(text: str, where: str) -> int:
    found = REVISION.findall(text)
    if len(found) != 1:
        raise SystemExit(f"parser-revision-guard: expected one PARSER_REVISION in {where}")
    return int(found[0])


def check(repo: Path, since: str) -> str | None:
    """Return why the release must stop, or None when it may go ahead."""
    now = revision((repo / SOURCE).read_text(), SOURCE)
    shown = subprocess.run(["git", "-C", str(repo), "show", f"{since}:{SOURCE}"], capture_output=True, text=True)
    if shown.returncode != 0:
        return f"cannot read {SOURCE} at {since}: {shown.stderr.strip()}"
    before = revision(shown.stdout, f"{since}:{SOURCE}")
    if now == before:
        return None
    if now < before:
        return f"PARSER_REVISION fell from {before} at {since} to {now}; Trail never lowers it"
    ack = repo / ACK
    lines = ack.read_text().splitlines() if ack.is_file() else []
    if len(lines) < 2 or lines[0].strip() != str(now) or not VAPOR_RELEASE.search(lines[1]):
        return (
            f"PARSER_REVISION rose from {before} at {since} to {now}. Every older Trail, including the one "
            f"older Vapor releases bundle, refuses the sources this release indexes. Write {ACK} with {now} "
            "on the first line and the Vapor release that bundles a Trail able to read it on the second, "
            "for example `Vapor 0.8.0`."
        )
    return None


def self_test() -> None:
    """Exercise the guard on fixture repositories, without a release tag or an ack file here."""

    def git(repo: Path, *args: str) -> None:
        settings = ["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false", "-c", "init.defaultBranch=main"]
        subprocess.run(["git", *settings, "-C", str(repo), *args], check=True, capture_output=True)

    def write(repo: Path, rev: int | None = None, ack: str | None = None) -> None:
        if rev is not None:
            (repo / "src").mkdir(exist_ok=True)
            (repo / SOURCE).write_text(f"// Parser\npub const PARSER_REVISION: i64 = {rev};\n")
        if ack is not None:
            (repo / ACK).write_text(ack)

    cases = [
        ("unchanged", 4, None, True),
        ("rose without an ack", 5, None, False),
        ("rose with an ack", 5, "5\nVapor 0.8.0 bundles a Trail that reads it.\n", True),
        ("ack for another revision", 6, "5\nVapor 0.8.0\n", False),
        ("ack without a Vapor release", 5, "5\nthe next one\n", False),
        ("ack with one line", 5, "5\n", False),
        ("fell", 3, None, False),
    ]
    failures = []
    for name, rev, ack, passes in cases:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            git(repo, "init", "-q")
            git(repo, "config", "user.email", "guard@example.invalid")
            git(repo, "config", "user.name", "guard")
            write(repo, 4)
            git(repo, "add", ".")
            git(repo, "commit", "-qm", "release")
            git(repo, "tag", "v1.0.0")
            write(repo, rev, ack)
            outcome = check(repo, "v1.0.0")
            if (outcome is None) != passes:
                failures.append(f"{name}: {'passed' if outcome is None else outcome}")
    missing = check(Path(__file__).resolve().parent.parent, "refs/tags/no-such-release")
    if missing is None:
        failures.append("a missing release tag passed")
    if failures:
        raise SystemExit("parser-revision-guard self-test failed:\n" + "\n".join(failures))
    print(f"parser-revision-guard self-test: {len(cases) + 1} cases pass")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--since", help="the previous release tag")
    parser.add_argument("--self-test", action="store_true")
    options = parser.parse_args()
    if options.self_test:
        self_test()
        return
    if not options.since:
        parser.error("--since is required")
    reason = check(Path.cwd(), options.since)
    if reason:
        print(f"parser-revision-guard: {reason}", file=sys.stderr)
        raise SystemExit(1)
    print(f"parser-revision-guard: PARSER_REVISION may ship (compared with {options.since})")


if __name__ == "__main__":
    main()
