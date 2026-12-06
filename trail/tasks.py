"""Fuel reports, verified task outcomes, and empirical budget estimates."""

from collections import defaultdict
from datetime import datetime, timezone
from importlib import resources
import json

from .pricing import BASIS, fuel, price_call
from .quota import finite_number, quantile


def schema(db):
    db.executescript("""
        CREATE TABLE IF NOT EXISTS tasks (
            id TEXT PRIMARY KEY, kind TEXT NOT NULL, outcome TEXT NOT NULL,
            budget REAL, evidence TEXT);
        CREATE TABLE IF NOT EXISTS task_exchanges (
            exchange_id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id));
        CREATE INDEX IF NOT EXISTS by_task ON task_exchanges(task_id);
    """)


def totals(rows):
    grouped = {}
    for row in rows:
        key = (row["provider"], row["model"])
        item = grouped.setdefault(
            key,
            {
                "provider": key[0],
                "model": key[1],
                "calls": 0,
                "priced_calls": 0,
                "microfuel": 0,
                "input": 0,
                "cache_read": 0,
                "cache_write": 0,
                "output": 0,
            },
        )
        item["calls"] += 1
        for k in ("input", "cache_read", "cache_write", "output"):
            item[k] += row[k] or 0
        price = price_call(row)
        if price is not None:
            item["priced_calls"] += 1
            item["microfuel"] += price
    entries = sorted(grouped.values(), key=lambda g: -g["microfuel"])
    total = sum(i["microfuel"] for i in entries)
    for item in entries:
        item["fuel"] = fuel(item.pop("microfuel"))
    return {
        "basis": BASIS,
        "priced_fuel": fuel(total),
        "calls": sum(i["calls"] for i in entries),
        "priced_calls": sum(i["priced_calls"] for i in entries),
        "models": entries,
    }


def report(a, db):
    query = "SELECT u.* FROM trail_usage u"
    params = []
    where = []
    if a.task:
        query += " JOIN task_exchanges t ON t.exchange_id=u.exchange_id"
        where.append("t.task_id=?")
        params.append(a.task)
    for field in ("account", "exchange_id"):
        val = getattr(a, field, None)
        if val is not None:
            where.append("u." + field + "=?")
            params.append(val)
    if a.month:
        start = datetime.strptime(a.month, "%Y-%m").replace(tzinfo=timezone.utc)
        end = start.replace(
            year=start.year + (start.month == 12), month=start.month % 12 + 1
        )
        where.append("u.timestamp>=? AND u.timestamp<?")
        params.extend([start.timestamp(), end.timestamp()])
    if where:
        query += " WHERE " + " AND ".join(where)
    result = totals(db.execute(query, params))
    if a.fee is not None:
        if not (a.account and a.month and a.fee and not a.task and not a.exchange_id):
            raise ValueError(
                "subscription comparison requires a positive --fee, --month and --account"
            )
        result["observed_api_value_usd"] = round(result["priced_fuel"] / 100, 4)
        result["observed_value_per_fee"] = round(
            result["priced_fuel"] / (100 * a.fee), 3
        )
    if a.task:
        task = db.execute("SELECT * FROM tasks WHERE id=?", (a.task,)).fetchone()
        if task is None:
            raise ValueError("unknown task")
        result["task"] = dict(task)
        result["budget_remaining_after_priced_calls"] = (
            round(task["budget"] - result["priced_fuel"], 6)
            if task["budget"] is not None
            else None
        )
    print(json.dumps(result))


def assign(a, db):
    with db:
        db.execute("BEGIN IMMEDIATE")
        for exchange in a.exchange:
            if not db.execute(
                "SELECT 1 FROM trail_exchanges WHERE id=?", (exchange,)
            ).fetchone():
                raise ValueError("unknown exchange: " + exchange)
            owner = db.execute(
                "SELECT task_id FROM task_exchanges WHERE exchange_id=?", (exchange,)
            ).fetchone()
            if owner and owner[0] != a.id:
                raise ValueError("exchange already belongs to another task")
        old = db.execute("SELECT * FROM tasks WHERE id=?", (a.id,)).fetchone()
        if not old and not a.kind:
            raise ValueError("new tasks require --kind")
        db.execute(
            """INSERT INTO tasks VALUES(?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET
               kind=excluded.kind,outcome=excluded.outcome,budget=excluded.budget,evidence=excluded.evidence""",
            (
                a.id,
                a.kind or old["kind"],
                a.outcome or (old["outcome"] if old else "open"),
                a.budget if a.budget is not None else old["budget"] if old else None,
                a.evidence or (old["evidence"] if old else None),
            ),
        )
        db.executemany(
            "INSERT OR IGNORE INTO task_exchanges VALUES(?,?)",
            [(ex, a.id) for ex in a.exchange],
        )
    print(json.dumps({"task": a.id}))


def estimate(a, db):
    rows = db.execute(
        """SELECT t.id,t.outcome,x.exchange_id,u.* FROM tasks t
        LEFT JOIN task_exchanges x ON t.id=x.task_id LEFT JOIN trail_usage u ON u.exchange_id=x.exchange_id
        WHERE t.kind=? ORDER BY t.id""",
        (a.kind,),
    )
    tasks = {}
    for row in rows:
        if row["outcome"] == "open":
            continue
        item = tasks.setdefault(
            row["id"],
            {"outcome": row["outcome"], "models": set(), "fuel": 0, "missing": False},
        )
        item["models"].add(row["model"])
        price = price_call(row)
        if price is None:
            item["missing"] = True
        else:
            item["fuel"] += price
    groups = defaultdict(list)
    for task in tasks.values():
        if not task["missing"]:
            groups[tuple(sorted(task["models"]))].append(task)
    modes = []
    for models, cohort in groups.items():
        accepted = [t for t in cohort if t["outcome"] == "accepted"]
        costs = [fuel(t["fuel"]) for t in cohort]
        modes.append(
            {
                "models": models,
                "completed_tasks": len(cohort),
                "accepted": len(accepted),
                "observed_fuel_per_accepted_result": round(
                    sum(costs) / len(accepted), 3
                )
                if accepted
                else None,
                "historical_budget_p50": round(quantile(costs, 0.5), 3),
                "historical_budget_p90": round(quantile(costs, 0.9), 3),
                "within_budget_share": sum(c <= a.budget for c in costs) / len(costs)
                if a.budget is not None
                else None,
            }
        )
    print(
        json.dumps(
            {
                "kind": a.kind,
                "basis": BASIS,
                "cohorts": modes,
                "incomplete_tasks": sum(t["missing"] for t in tasks.values()),
            }
        )
    )


def register(sub):
    r = sub.add_parser(
        "fuel", help="report token classes, priced fuel, and pricing coverage"
    )
    r.add_argument("--account")
    r.add_argument("--exchange", dest="exchange_id")
    r.add_argument("--task")
    r.add_argument("--month", help="UTC calendar month, YYYY-MM")
    r.add_argument("--fee", type=finite_number, help="actual monthly fee in USD")
    r.set_defaults(func=report)
    t = sub.add_parser("task", help="group exchange receipts and record an outcome")
    t.add_argument("id")
    t.add_argument("--kind")
    t.add_argument("--exchange", action="append", default=[])
    t.add_argument("--budget", type=finite_number)
    t.add_argument("--outcome", choices=["open", "accepted", "failed", "abandoned"])
    t.add_argument("--evidence", help="private receipt, e.g. a merged PR URL")
    t.set_defaults(func=assign)
    e = sub.add_parser(
        "estimate", help="estimate task fuel and quality from observed outcomes"
    )
    e.add_argument("--kind", required=True)
    e.add_argument("--budget", type=finite_number)
    e.set_defaults(func=estimate)
    b = sub.add_parser("baseline", help="show dated public plan/model measurements")

    def baseline(a, db):
        benchmark = json.loads(
            resources.files("trail").joinpath("benchmarks.json").read_text()
        )
        print(json.dumps(benchmark))

    b.set_defaults(func=baseline)
