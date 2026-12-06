"""A compact local summary of activity, timing coverage and cost."""

from datetime import date, datetime, timezone
import json
import time

from .tasks import totals


def summary(db, since):
    row = db.execute(
        """SELECT count(*), count(distinct session_id),
                     sum(kind='parent'), sum(kind='worker'), sum(status='completed')
                     FROM trail_exchanges WHERE started>=?""",
        (since,),
    ).fetchone()
    statuses = {
        "exchanges": row[0],
        "sessions": row[1],
        "parent_exchanges": row[2] or 0,
        "worker_exchanges": row[3] or 0,
        "completed_exchanges": row[4] or 0,
    }
    # Exact union of exchange spans allows simultaneous agents to overlap.
    start, end, active = None, None, 0.0
    for span in db.execute(
        """SELECT started,ended FROM trail_exchanges WHERE started>=?
                          AND ended>started ORDER BY started,ended""",
        (since,),
    ):
        if start is None or span[0] > end:
            if start is not None:
                active += end - start
            start, end = span
        else:
            end = max(end, span[1])
    if start is not None:
        active += end - start
    result = totals(
        db.execute("SELECT * FROM trail_usage WHERE timestamp>=?", (since,))
    )
    result.update(statuses)
    result["exchange_span_hours"] = round(active / 3600, 3)
    result["since_utc"] = datetime.fromtimestamp(since, timezone.utc).isoformat()
    tools = db.execute(
        """SELECT count(*),sum(ended IS NOT NULL),sum(status='failed'),
                          sum(CASE WHEN ended>=started THEN ended-started ELSE 0 END)
                          FROM trail_tools WHERE started>=?""",
        (since,),
    ).fetchone()
    result["tools"] = dict(
        calls=tools[0],
        timed=tools[1] or 0,
        failed=tools[2] or 0,
        worker_hours=round((tools[3] or 0) / 3600, 3),
    )
    result["account_bound_calls"] = db.execute(
        "SELECT count(*) FROM trail_usage WHERE timestamp>=? AND account IS NOT NULL",
        (since,),
    ).fetchone()[0]
    return result


def display(a, db):
    since = (
        datetime.combine(
            date.fromisoformat(a.since), datetime.min.time(), tzinfo=timezone.utc
        ).timestamp()
        if a.since
        else time.time() - 7 * 86400
    )
    data = summary(db, since)
    if a.json:
        print(json.dumps(data))
        return
    print("Vapor Trail  ·  since " + data["since_utc"][:10])
    print(
        f"{data['exchanges']:,} exchanges in {data['sessions']:,} sessions · {data['exchange_span_hours']:,} hours covered by exchange spans"
    )
    print(
        f"{data['priced_fuel']:,.2f} fuel · {data['priced_calls']:,}/{data['calls']:,} metered calls priced · {data['account_bound_calls']:,} bound to a payer"
    )
    tool = data["tools"]
    print(
        f"{tool['calls']:,} tool calls · {tool['timed']:,} timed · {tool['failed']:,} reported failures"
    )
    for m in data["models"][:6]:
        print(
            f"  {m['provider']} / {m['model']}: {m['fuel']:,.2f} fuel ({m['priced_calls']:,}/{m['calls']:,} priced)"
        )


def register(sub):
    p = sub.add_parser(
        "status", help="show local activity, modeled fuel and measurement coverage"
    )
    p.add_argument("--since", help="inclusive UTC date, defaults to seven days ago")
    p.add_argument("--json", action="store_true")
    p.set_defaults(func=display)
