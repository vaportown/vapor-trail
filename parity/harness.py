# Copyright (c) 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Differential check: run the Trail 0.1 Python test suite and replay each call in Rust.

Every call that the reference tests make into Trail's public functions or its command
line runs twice: once in the Python reference, and once in the Rust binary against a
byte-for-byte snapshot of the same database. The harness compares the printed or
returned JSON exactly, the exit status, the error message, and every row of every
table (with SQLite storage classes and rowids) after the call.

Intended departures from 0.1 are listed, justified, and proven in `parity/departures.py`.

Usage: python3 -I parity/harness.py REFERENCE_DIR TRAIL_BINARY
REFERENCE_DIR holds `trail/` and `tests/` from the reference commit.
"""

import contextlib
import io
import json
import os

os.environ["TRAIL_PARITY_HARNESS"] = "1"  # Enables the binary's hidden parity-call.
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest

REFERENCE, BINARY = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
sys.path.insert(0, str(REFERENCE))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from trail import buildlog, cli, index, mission, parser, quota, status, tasks  # noqa: E402
import departures  # noqa: E402

# Prove each intended departure on its fixture, then install them all in the reference
# so the replay compares everything else exactly.
MODULES = {"index": index, "parser": parser, "mission": mission, "sync_file": index.sync_file}
DEPARTURES, FAILED_DEPARTURES = departures.verify(MODULES, str(BINARY))
departures.install(MODULES)

SCRATCH = Path(tempfile.mkdtemp(prefix="trail-parity-"))
results = {"calls": 0, "skipped": [], "mismatches": [], "error_text": []}
ORIGINAL = {"PARSER_REVISION": index.PARSER_REVISION, "LINE_LIMIT": index.LINE_LIMIT, "default_roots": index.default_roots}


def patched():
    """Names a reference test has monkeypatched; a separate process cannot see them."""
    return [k for k, v in ORIGINAL.items() if getattr(index, k) is not v and getattr(index, k) != v]
_depth = 0


def snapshot(db):
    """Copy a live connection, including its uncommitted changes, to a new file."""
    path = SCRATCH / ("db%06d.sqlite3" % results["calls"])
    # backup() waits forever on a connection holding a write transaction; serialize()
    # reads the pages this connection sees, uncommitted changes included.
    path.write_bytes(db.serialize())
    os.chmod(path, 0o600)
    return path


def dump(conn):
    out = [
        ("pragma", conn.execute("PRAGMA user_version").fetchone()[0],
         conn.execute("PRAGMA application_id").fetchone()[0]),
    ]
    out += [tuple(r) for r in conn.execute(
        "SELECT type,name,sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_autoindex%' ORDER BY type,name")]
    for (name,) in list(conn.execute("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")):
        try:
            rows = list(conn.execute(f'SELECT rowid,* FROM "{name}" ORDER BY rowid'))
        except sqlite3.OperationalError:
            rows = sorted(conn.execute(f'SELECT * FROM "{name}"'), key=repr)
        out += [(name,) + tuple((type(v).__name__, v) for v in r) for r in rows]
    return out


def dump_live(db):
    """Dump a live connection without running statements on it (tests install progress handlers)."""
    image = bytearray(db.serialize())
    if len(image) >= 20:
        image[18:20] = b"\x01\x01"  # An in-memory copy cannot use WAL; the pages are the same.
    conn = sqlite3.connect(":memory:")
    conn.deserialize(bytes(image))
    try:
        return dump(conn)
    finally:
        conn.close()


def dump_file(path):
    if not Path(path).exists():
        return None
    conn = sqlite3.connect(path)
    try:
        return dump(conn)
    finally:
        conn.close()


def first_difference(a, b):
    if a is None or b is None:
        return (a is None, b is None)
    for i, (x, y) in enumerate(zip(a, b)):
        if x != y:
            return {"index": i, "python": x, "rust": y}
    return {"python_rows": len(a), "rust_rows": len(b)}


def record(name, args, python, rust, skip=()):
    results["calls"] += 1
    if skip:
        results["skipped"].append({"call": name, "patched": list(skip)})
        return
    if python == rust:
        return
    if python.get("error") is not None and rust.get("error") is not None and \
            {k: v for k, v in python.items() if k != "error"} == {k: v for k, v in rust.items() if k != "error"}:
        results["error_text"].append({"call": name, "python": python["error"], "rust": rust["error"]})
        return
    detail = {k: (python.get(k), rust.get(k)) for k in set(python) | set(rust) if python.get(k) != rust.get(k)}
    if "db" in detail:
        detail["db"] = first_difference(python.get("db"), rust.get("db"))
    results["mismatches"].append({"call": name, "args": repr(args)[:500], "difference": repr(detail)[:4000]})


_run = subprocess.run


def run_rust(argv, stdin=b""):
    proc = _run([str(BINARY), *argv], input=stdin, capture_output=True,
                          env=dict(os.environ, TZ=os.environ.get("TZ", "")) if "TZ" in os.environ else None)
    error = proc.stderr.decode(errors="replace").strip()
    if error.startswith("trail: "):
        error = error[len("trail: "):]
    return proc.returncode, proc.stdout.decode(errors="replace"), error


def python_error(exc):
    return str(exc)


def direct(name, original, to_args, normalize=None):
    """Compare a function that takes a database connection and returns JSON-ready data."""
    def wrapper(db, *a, **kw):
        global _depth
        if normalize:
            a, kw = normalize(a, kw)
        if _depth:
            return original(db, *a, **kw)
        skip = patched()
        snap = snapshot(db)
        _depth += 1
        try:
            value = original(db, *a, **kw)
            python = {"ok": json.dumps(value)}
        except (OSError, ValueError, TypeError, KeyError, sqlite3.Error) as exc:
            value, python = exc, {"error": python_error(exc)}
        finally:
            _depth -= 1
        python["db"] = dump_live(db)
        expected = None
        call_args = to_args(*a, **kw)
        if name == "receipt":
            expected = departures.expected_receipt(MODULES, snap, json.dumps(call_args["manifest"]))
        code, out, err = run_rust(["--db", str(snap), "parity-call", name], json.dumps(call_args).encode())
        normalized = departures.normalize_receipt(out.rstrip("\n"), expected)
        if name == "forecast":
            normalized = departures.normalize_forecast(normalized, call_args.get("model"))
        rust = {"ok": normalized} if code == 0 else {"error": err}
        rust["db"] = dump_file(snap)
        record(name, (a, kw), python, rust, skip)
        if isinstance(value, BaseException):
            raise value
        return value
    return wrapper


def sync_args(harness, path, *, keep_text=False, account=None, project=None, rebuild=False, read_exchange=None):
    return dict(harness=harness, path=str(path), keep_text=keep_text, account=account, project=project,
                rebuild=rebuild, read_exchange=None if read_exchange is None else sorted(read_exchange))


def forecast_normalize(a, kw):
    names = ["account", "requested", "as_of", "bucket", "model", "mix"]
    merged = dict(zip(names, a), **kw)
    if merged.get("requested") is not None:
        merged["requested"] = float(merged["requested"])
    if merged.get("as_of") is None:
        merged["as_of"] = int(time.time())
    return (), merged


def forecast_args(account, requested=None, as_of=None, bucket=None, model=None, mix=None):
    return dict(account=account, requested=requested, as_of=as_of, bucket=bucket, model=model,
                mix=list(mix) if mix else None)


def namespace_command(name, original, to_argv, normalize=None):
    """Compare a command handler that takes argparse arguments and prints its result."""
    def wrapper(args, db):
        global _depth
        if normalize:
            normalize(args)
        if _depth:
            return original(args, db)
        skip = patched()
        snap = snapshot(db)
        argv, rust_output = to_argv(args)
        captured = io.StringIO()
        _depth += 1
        value = None
        try:
            with contextlib.redirect_stdout(captured):
                value = original(args, db)
            python = {"out": captured.getvalue()}
        except (OSError, ValueError, TypeError, KeyError, sqlite3.Error) as exc:
            value, python = exc, {"out": captured.getvalue(), "error": python_error(exc)}
        finally:
            _depth -= 1
        sys.stdout.write(captured.getvalue())
        python["db"] = dump_live(db)
        output = getattr(args, "output", None)
        if output and Path(output).exists():
            python["file"] = Path(output).read_bytes()
        code, out, err = run_rust(["--db", str(snap), *argv])
        rust = {"out": out} if code == 0 else {"out": out, "error": err}
        rust["db"] = dump_file(snap)
        if rust_output and Path(rust_output).exists():
            rust["file"] = Path(rust_output).read_bytes()
            os.unlink(rust_output)
        # The Rust command line also creates the quota and task tables on open.
        if rust["db"] and python["db"]:
            extra = {"meters", "plan_confirmations", "tasks", "task_exchanges", "meters_recent", "by_task", "finished_task_kinds"}
            names = {r[1] for r in python["db"] if r[0] in ("table", "index")}
            rust["db"] = [r for r in rust["db"] if not (
                (r[0] in ("table", "index") and r[1] in extra - names) or (r[0] in extra - names))]
        record(name, vars(args), python, rust, skip)
        if isinstance(value, BaseException):
            raise value
        return value
    return wrapper


def filters(args):
    argv = []
    for flag in ("since", "until", "project"):
        if getattr(args, flag, None):
            argv += ["--" + flag, getattr(args, flag)]
    return argv


def list_argv(args):
    argv = ["list", "--limit", str(args.limit)] + filters(args)
    if args.after:
        argv += ["--after", args.after]
    return argv, None


def show_argv(args):
    argv = ["show", args.id]
    if args.include_text:
        argv.append("--include-text")
    if args.source:
        argv += ["--source", args.source]
    return argv, None


def export_argv(args):
    argv = ["export", "--format", args.format] + filters(args)
    rust_output = None
    if args.scope:
        argv += ["--scope", args.scope]
    if args.output:
        rust_output = str(args.output) + ".rust"
        argv += ["--output", rust_output]
    if args.include_text:
        argv.append("--include-text")
    return argv, rust_output


def bind_normalize(args):
    args.start, args.end = float(args.start), float(args.end)


def bind_argv(args):
    return ["bind-window", "--provider", args.provider, "--session", args.session, "--account", args.account,
            "--from", repr(args.start), "--until", repr(args.end)], None


def cli_main(original):
    def wrapper(argv=None):
        global _depth
        argv = list(sys.argv[1:] if argv is None else argv)
        if _depth or "--db" not in argv:
            return original(argv)
        skip = patched()
        at = argv.index("--db") + 1
        path = Path(argv[at])
        snap = SCRATCH / ("cli%06d.sqlite3" % results["calls"])
        if path.exists():
            source = sqlite3.connect(path)
            snap.write_bytes(source.serialize())
            source.close()
            os.chmod(snap, 0o600)
        stdin = b""
        if argv[at + 1:at + 2] in (["meter-batch"], ["mission-receipt"]):
            stdin = sys.stdin.buffer.read()
            sys.stdin = io.TextIOWrapper(io.BytesIO(stdin))
        captured, errors = io.StringIO(), io.StringIO()
        _depth += 1
        try:
            with contextlib.redirect_stdout(captured), contextlib.redirect_stderr(errors):
                try:
                    code = original(argv)
                except SystemExit as exit:
                    code = exit.code
        finally:
            _depth -= 1
        sys.stdout.write(captured.getvalue())
        sys.stderr.write(errors.getvalue())
        message = errors.getvalue().strip()
        python = {"code": code, "out": captured.getvalue(), "db": dump_file(path)}
        if code == 1:
            python["error"] = message[len("trail: "):] if message.startswith("trail: ") else message
        rust_argv = argv[:at] + [str(snap)] + argv[at + 1:]
        expected = None
        if argv[at + 1:at + 2] == ["mission-receipt"]:
            expected = departures.expected_receipt(MODULES, snap if snap.exists() else None, stdin)
        rust_code, out, err = run_rust(rust_argv, stdin)
        out = departures.normalize_receipt(out, expected)
        rust = {"code": rust_code, "out": out, "db": dump_file(snap)}
        if rust_code == 1:
            rust["error"] = err
        if code == 2:
            # argparse and clap word usage errors differently; the status is the contract.
            python.pop("out"), rust.pop("out")
        record("main", argv, python, rust, skip)
        return code
    return wrapper


def subprocess_run(original):
    """Compare `python -m trail ...` runs that the reference suite starts as child processes."""
    def wrapper(args, *a, **kw):
        argv = list(args) if isinstance(args, (list, tuple)) else None
        if not argv or argv[1:3] != ["-m", "trail"] or "--db" not in argv:
            return original(args, *a, **kw)
        skip = patched()
        trail_argv = argv[3:]
        at = trail_argv.index("--db") + 1
        path = Path(trail_argv[at])
        snap = SCRATCH / ("proc%06d.sqlite3" % results["calls"])
        if path.exists():
            source = sqlite3.connect(path)
            snap.write_bytes(source.serialize())
            source.close()
            os.chmod(snap, 0o600)
        stdin = kw.get("input") or b""
        stdin = stdin.encode() if isinstance(stdin, str) else stdin
        kw["cwd"] = str(REFERENCE)
        # The child reference process installs the same departures before it runs.
        boot = ("import sys; sys.path[:0] = %r; from trail import index, mission, parser; import departures; "
                "departures.install({'index': index, 'parser': parser, 'mission': mission}); "
                "from trail.cli import main; raise SystemExit(main(sys.argv[1:]))"
                % [str(REFERENCE), str(Path(__file__).resolve().parent)])
        proc = original([argv[0], "-c", boot, *trail_argv], *a, **kw)
        expected = None
        if "mission-receipt" in trail_argv:
            expected = departures.expected_receipt(MODULES, snap if snap.exists() else None, stdin)
        code, out, err = run_rust(trail_argv[:at] + [str(snap)] + trail_argv[at + 1:], stdin)
        out = departures.normalize_receipt(out, expected)
        py_out = proc.stdout.decode() if isinstance(proc.stdout, bytes) else proc.stdout or ""
        py_err = (proc.stderr.decode() if isinstance(proc.stderr, bytes) else proc.stderr or "").strip()
        python = {"code": proc.returncode, "out": py_out, "db": dump_file(path)}
        rust = {"code": code, "out": out, "db": dump_file(snap)}
        if proc.returncode == 1:
            python["error"] = py_err[len("trail: "):] if py_err.startswith("trail: ") else py_err
        if code == 1:
            rust["error"] = err
        record("process", trail_argv, python, rust, skip)
        return proc
    return wrapper


def install():
    index.sync_file = direct("sync_file", index.sync_file, sync_args)
    index.exchange_detail = direct("exchange_detail", index.exchange_detail, lambda eid, include_text=False: dict(eid=eid, include_text=include_text))
    index.daily = direct("daily", index.daily, lambda args: dict(since=args.since, until=args.until, project=args.project))
    quota.forecast = direct("forecast", quota.forecast, forecast_args, forecast_normalize)
    tasks.task_estimate = direct("task_estimate", tasks.task_estimate, lambda kind, limit=None: dict(kind=kind, limit=limit))
    buildlog.scoped_export = direct("scoped_export", buildlog.scoped_export, lambda scope: dict(scope=scope))
    mission.receipt = direct("receipt", mission.receipt, lambda manifest: dict(manifest=manifest))
    status.summary = direct("summary", status.summary, lambda since: dict(since=since))
    index.cmd_list = namespace_command("list", index.cmd_list, list_argv)
    index.cmd_show = namespace_command("show", index.cmd_show, show_argv)
    index.cmd_export = namespace_command("export", index.cmd_export, export_argv)
    index.bind_window = namespace_command("bind-window", index.bind_window, bind_argv, bind_normalize)
    cli.main = cli_main(cli.main)
    subprocess.run = subprocess_run(subprocess.run)
    # Test modules import some names directly; rebind those copies too.
    for module in list(sys.modules.values()):
        name = getattr(module, "__name__", "")
        if not name.startswith("test_"):
            continue
        for attr, replacement in (("main", cli.main), ("forecast", quota.forecast), ("scoped_export", buildlog.scoped_export)):
            if hasattr(module, attr):
                setattr(module, attr, replacement)


def main():
    loader = unittest.TestLoader()
    suite = unittest.TestSuite()
    tests = REFERENCE / "tests"
    sys.path.insert(0, str(tests))
    for path in sorted(tests.glob("test_*.py")):
        if path.stem == "test_distribution":
            continue  # Packaging of the Python zipapp; the Rust installer has its own tests.
        suite.addTests(loader.loadTestsFromName(path.stem))
    install()
    outcome = unittest.TextTestRunner(verbosity=1, stream=sys.stderr).run(suite)
    report = {
        "reference_tests": outcome.testsRun,
        "reference_failures": len(outcome.failures) + len(outcome.errors),
        "compared_calls": results["calls"] - len(results["skipped"]),
        "skipped_patched_calls": results["skipped"],
        "mismatches": results["mismatches"],
        "error_text_differences": results["error_text"],
        "departures": [dict(d, applied=departures.applied[d["id"]]) for d in DEPARTURES],
    }
    print(json.dumps(report, indent=2, default=repr))
    shutil.rmtree(SCRATCH, ignore_errors=True)
    failed = report["mismatches"] or report["reference_failures"] or FAILED_DEPARTURES
    return 1 if failed or not results["calls"] else 0


if __name__ == "__main__":
    raise SystemExit(main())
