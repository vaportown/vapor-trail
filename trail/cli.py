import argparse
import json
import os
from pathlib import Path
import sqlite3
import sys

from . import mission
from . import __version__, index, quota, status, tasks


def database_path():
    if os.getenv("TRAIL_DB"):
        return Path(os.environ["TRAIL_DB"]).expanduser()
    data = Path(os.environ.get("XDG_DATA_HOME", str(Path.home() / ".local/share")))
    return data / "vapor-trail" / "trail.sqlite3"


def batch(a, db):
    payload = sys.stdin.buffer.read(1_048_577)
    if len(payload) > 1_048_576:
        raise ValueError("meter batch exceeds 1 MiB")
    rows = json.loads(payload)
    if not isinstance(rows, list) or len(rows) > 4096:
        raise ValueError("expected an array of at most 4096 meter observations")
    # Validate and commit the entire refresh together.
    db.execute("SAVEPOINT meter_batch")
    try:
        for r in rows:
            if not isinstance(r, dict) or r.get("provider") not in (
                "openai",
                "anthropic",
                "google",
            ):
                raise ValueError("unknown provider")
            quota.record(
                db,
                r["account"],
                r["provider"],
                r["bucket"],
                r["used"],
                r["reset"],
                r["at"],
                r.get("plan"),
            )
    except BaseException:
        db.execute("ROLLBACK TO meter_batch")
        db.execute("RELEASE meter_batch")
        raise
    db.execute("RELEASE meter_batch")
    print(json.dumps({"recorded": len(rows)}))


def main(argv=None):
    parser = argparse.ArgumentParser(
        prog="trail", description="Local transcripts, model fuel and account forecasts"
    )
    parser.add_argument(
        "--version", action="version", version="vapor-trail " + __version__
    )
    parser.add_argument("--db", type=Path, default=database_path())
    sub = parser.add_subparsers(dest="command", required=True)
    index.register(sub)
    quota.register(sub)
    tasks.register(sub)
    mission.register(sub)
    status.register(sub)
    sub.add_parser(
        "meter-batch", help="record a JSON array of account observations from stdin"
    ).set_defaults(func=batch)
    if argv is None:
        argv = sys.argv[1:]
    args = parser.parse_args(argv or ["status"])
    os.umask(0o077)
    db = None
    try:
        db = index.open_db(args.db)
        quota.schema(db)
        tasks.schema(db)
        result = args.func(args, db)
        db.commit()
        return result if isinstance(result, int) else 0
    except (OSError, ValueError, TypeError, KeyError, sqlite3.Error) as exc:
        print("trail: " + str(exc), file=sys.stderr)
        return 1
    finally:
        if db is not None:
            db.close()
