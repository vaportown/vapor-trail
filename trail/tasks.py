"""Fuel reports, verified task outcomes, and empirical budget estimates."""

from collections import defaultdict
from dataclasses import dataclass, field
from datetime import datetime, timezone
from importlib import resources
import json
from typing import Optional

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
        CREATE INDEX IF NOT EXISTS finished_task_kinds ON tasks(kind,id) WHERE outcome!='open';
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
    for column in ("account", "exchange_id"):
        val = getattr(a, column, None)
        if val is not None:
            where.append("u." + column + "=?")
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


TOKEN_CLASSES = ("input", "cache_read", "cache_write", "output")


@dataclass
class TaskSample:
    outcome: str
    exchanges: set = field(default_factory=set)
    models: set = field(default_factory=set)
    tokens: dict = field(default_factory=lambda: dict.fromkeys(TOKEN_CLASSES, 0))
    microfuel: int = 0
    unpriced: bool = False
    timed_exchanges: int = 0
    first: Optional[float] = None
    last: Optional[float] = None


def percentiles(values):
    if not values:
        return None
    return {
        key: round(quantile(values, q), 3) for key, q in (("p50", 0.5), ("p90", 0.9))
    }


def task_estimate(db, kind, limit=None):
    # Joining the full ledger views through a LEFT JOIN makes SQLite materialize the
    # entire private corpus, even for a kind with no tasks. Scope both reads by ID.
    tasks = {}
    owners = {}
    for row in db.execute(
        """SELECT t.id,t.outcome,x.exchange_id FROM tasks t
           LEFT JOIN task_exchanges x ON x.task_id=t.id
           WHERE t.kind=? AND t.outcome!='open' ORDER BY t.id""",
        (kind,),
    ):
        task_id, outcome, exchange_id = row
        if task_id not in tasks:
            tasks[task_id] = TaskSample(outcome)
        if exchange_id is not None:
            tasks[task_id].exchanges.add(exchange_id)
            owners[exchange_id] = tasks[task_id]

    exchange_ids = list(owners)
    measured = set()
    for start in range(0, len(exchange_ids), 400):
        batch = exchange_ids[start : start + 400]
        marks = ",".join("?" for _ in batch)
        for row in db.execute(
            f"""SELECT exchange_id,provider,model,input,cache_read,cache_write,output,
                cache_write_1h,method FROM trail_usage WHERE exchange_id IN ({marks})""",
            batch,
        ):
            exchange_id = row["exchange_id"]
            task = owners[exchange_id]
            measured.add(exchange_id)
            task.models.add(row["model"])
            for key in TOKEN_CLASSES:
                task.tokens[key] += row[key]
            cost = price_call(row)
            if cost is None:
                task.unpriced = True
            else:
                task.microfuel += cost
        # Every linked exchange needs an observed terminal boundary before reporting
        # the span for the task. The envelope includes any idle time between turns.
        for exchange_id, first, last, status in db.execute(
            f"""SELECT id,MIN(started),MAX(ended),MIN(status) FROM trail_exchanges
                WHERE id IN ({marks}) GROUP BY id HAVING COUNT(*)=1""",
            batch,
        ):
            if (
                status not in ("completed", "failed", "interrupted")
                or first is None
                or last is None
                or last <= first
            ):
                continue
            task = owners[exchange_id]
            task.timed_exchanges += 1
            task.first = first if task.first is None else min(task.first, first)
            task.last = last if task.last is None else max(task.last, last)

    groups = defaultdict(list)
    missing_usage = 0
    for task in tasks.values():
        if not task.exchanges or not task.exchanges.issubset(measured):
            missing_usage += 1
            continue
        groups[tuple(sorted(task.models))].append(task)

    cohorts = []
    unpriced_tasks = 0
    for models, cohort in sorted(groups.items()):
        costs = [fuel(task.microfuel) for task in cohort if not task.unpriced]
        accepted = sum(task.outcome == "accepted" for task in cohort)
        fully_priced = len(costs) == len(cohort)
        unpriced_tasks += len(cohort) - len(costs)
        budgets = percentiles(costs)
        spans = [
            task.last - task.first
            for task in cohort
            if task.timed_exchanges == len(task.exchanges)
        ]
        cohorts.append(
            {
                "models": models,
                "completed_tasks": len(cohort),
                "accepted": accepted,
                "observed_acceptance_share": accepted / len(cohort),
                "fully_priced_tasks": len(costs),
                "observed_fuel_per_accepted_result": round(sum(costs) / accepted, 3)
                if accepted and fully_priced
                else None,
                "historical_budget_p50": budgets["p50"] if budgets else None,
                "historical_budget_p90": budgets["p90"] if budgets else None,
                "tokens": {
                    key: percentiles([task.tokens[key] for task in cohort])
                    for key in TOKEN_CLASSES
                },
                "total_tokens": percentiles(
                    [sum(task.tokens.values()) for task in cohort]
                ),
                "observed_span_seconds": percentiles(spans),
                "timed_tasks": len(spans),
                "within_budget_share": sum(cost <= limit for cost in costs) / len(costs)
                if limit is not None and costs
                else None,
            }
        )
    return {
        "kind": kind,
        "basis": BASIS,
        "cohorts": cohorts,
        "outcomes_recorded": len(tasks),
        "accepted_outcomes": sum(task.outcome == "accepted" for task in tasks.values()),
        "tasks_missing_usage": missing_usage,
        "incomplete_tasks": missing_usage + unpriced_tasks,
    }


def estimate(a, db):
    # Keep task links, terminal timings and receipts from the same index snapshot.
    db.execute("BEGIN")
    result = task_estimate(db, a.kind, a.budget)
    print(json.dumps(result))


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
        "estimate",
        help="estimate task tokens, fuel, elapsed time, and acceptance from recorded outcomes",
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
