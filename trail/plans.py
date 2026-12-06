"""Dated plan confirmations and published full-utilization reference scenarios."""

from datetime import date, timezone, datetime
from importlib import resources
import json
import re
import time


def benchmarks():
    return json.loads(resources.files("trail").joinpath("benchmarks.json").read_text())


def schema(db):
    db.execute("""CREATE TABLE IF NOT EXISTS plan_confirmations (
        account TEXT NOT NULL, provider TEXT NOT NULL, at INTEGER NOT NULL,
        sku TEXT NOT NULL, observed_plan TEXT, PRIMARY KEY(account,provider,at))""")


def observed_plans(db, sources, account, provider, start, end):
    return db.execute(
        "SELECT at,plan FROM (" + sources + ") WHERE account=? AND provider=? "
        "AND at BETWEEN ? AND ? AND plan IS NOT NULL AND plan!='' GROUP BY at,plan ORDER BY at DESC",
        (account, provider, start, end),
    )


# Only these broad families can be refined into the dated benchmark SKU.
# Other names stay available as raw meter observations.
BENCHMARK_FAMILIES = {
    ("openai", "ChatGPT Pro 200"): {"pro", "chatgpt pro"},
    ("anthropic", "Claude Ultra"): {"ultra", "claude ultra"},
    ("google", "Google AI Ultra 20x"): {"ultra", "google ai ultra"},
}


def confirm(db, sources, account, provider, sku, at):
    if (
        not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", account)
        or at <= 0
        or not sku
        or len(sku) > 128
        or not sku.isprintable()
        or sku.strip() != sku
    ):
        raise ValueError(
            "expected a payer alias, printable subscription SKU and positive effective timestamp"
        )
    existing = db.execute(
        "SELECT sku,observed_plan FROM plan_confirmations WHERE account=? AND provider=? AND at=?",
        (account, provider, at),
    ).fetchone()
    if existing:
        if existing["sku"] != sku:
            raise ValueError(
                "different confirmed plans have the same effective timestamp"
            )
        return
    rows = observed_plans(db, sources, account, provider, 0, at)
    first = next(rows, None)
    anchor = first["plan"] if first else None
    if first:
        for row in rows:
            if row["at"] != first["at"]:
                break
            if row["plan"] != anchor:
                raise ValueError(
                    "conflicting provider plan observations at confirmation"
                )
    known = {r["plan"] for r in benchmarks()["rows"] if r["provider"] == provider}
    if anchor in known and sku != anchor:
        raise ValueError("confirmation conflicts with the exact provider-reported plan")
    families = BENCHMARK_FAMILIES.get((provider, sku))
    if (
        families is not None
        and anchor
        and anchor.casefold() != sku.casefold()
        and anchor.casefold() not in families
    ):
        raise ValueError("reported plan family does not match the benchmark SKU")
    db.execute(
        "INSERT INTO plan_confirmations VALUES(?,?,?,?,?)",
        (account, provider, at, sku, anchor),
    )


def effective(db, sources, account, now):
    confirmations = {}
    providers = db.execute(
        "SELECT provider,MAX(at) FROM plan_confirmations WHERE account=? AND at<=? GROUP BY provider",
        (account, now),
    )
    for provider, at in providers:
        row = db.execute(
            "SELECT sku,observed_plan FROM plan_confirmations WHERE account=? AND provider=? AND at=?",
            (account, provider, at),
        ).fetchone()
        compatible = {
            row["sku"].casefold(),
            *BENCHMARK_FAMILIES.get((provider, row["sku"]), ()),
        }
        if row["observed_plan"]:
            compatible.add(row["observed_plan"].casefold())
        changes = observed_plans(db, sources, account, provider, at, now)
        confirmations[provider] = {
            "sku": row["sku"],
            "at": at,
            "observed_plan_at_confirmation": row["observed_plan"],
            "status": "superseded"
            if any(r["plan"].casefold() not in compatible for r in changes)
            else "confirmed",
        }
    return confirmations


def references(reports, confirmations, now, model):
    study = benchmarks()
    observed_day = datetime.fromtimestamp(now, timezone.utc).date()
    selected = []
    scenarios = []
    for item in reports:
        provider = item["provider"]
        confirmation = confirmations.get(provider)
        observed = item["plan"]
        confirmed = (
            confirmation
            and confirmation["status"] == "confirmed"
            and item["observed_at"] >= confirmation["at"]
        )
        item["effective_plan"] = confirmation["sku"] if confirmed else observed
        item["plan_source"] = (
            "owner_confirmed"
            if confirmed
            else "meter_observation"
            if observed
            else None
        )
        if (
            date.fromisoformat(study["date"]) > observed_day
            or item["historical_plan"]
            or item.get("conflicting_latest")
            or item["conflicting_plan"]
        ):
            continue
        for row in study["rows"]:
            if (
                row["provider"] != provider
                or row["plan"] != item["effective_plan"]
                or (model and row["model"] != model)
            ):
                continue
            if row not in selected:
                selected.append(row)
            if item["bucket"] != "weekly" or item["stale"] or "weekly_share_cap" in row:
                continue
            full_week = row["monthly_api_usd"] * 100 * 7 / (365.25 / 12)
            scenarios.append(
                {
                    "provider": provider,
                    "plan": row["plan"],
                    "model": row["model"],
                    "bucket": "weekly",
                    "full_week_fuel": round(full_week, 2),
                    "remaining_week_fuel": round(
                        full_week * item["remaining_percent_at_observation"] / 100, 2
                    ),
                    "meter_observed_at": item["observed_at"],
                }
            )
    return {
        "published_benchmarks": selected,
        "benchmark_date": study["date"],
        "benchmark_source": study["source"],
        "benchmark_assumption": study["assumption"],
        "reference_scenarios": scenarios,
    }


def register(sub, sources):
    p = sub.add_parser(
        "plan", help="confirm a subscription SKU for a payer as of a date"
    )
    p.add_argument("--account", required=True)
    p.add_argument(
        "--provider", choices=["openai", "anthropic", "google"], required=True
    )
    p.add_argument("--sku", required=True)
    p.add_argument(
        "--at", type=int, help="effective UTC Unix timestamp, defaults to now"
    )

    def run(args, db):
        with db:
            db.execute("BEGIN IMMEDIATE")
            confirm(
                db,
                sources(db),
                args.account,
                args.provider,
                args.sku,
                int(time.time()) if args.at is None else args.at,
            )
        print(json.dumps({"confirmed": True}))

    p.set_defaults(func=run)
