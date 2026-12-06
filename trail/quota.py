"""Read-only advice from timestamped provider quota meters."""

import argparse
from collections import defaultdict
import json
import math
import re
from statistics import median
import time

from . import plans
from . import calibration as mix_model
from .pricing import catalog, price_call, fuel, reference_rates

DAY = 86400
HISTORY = 28 * DAY


def schema(db):
    plans.schema(db)
    db.execute("""CREATE TABLE IF NOT EXISTS meters (
        provider TEXT NOT NULL, account TEXT NOT NULL, bucket TEXT NOT NULL,
        at INTEGER NOT NULL, reset INTEGER NOT NULL, used REAL NOT NULL,
        plan TEXT, PRIMARY KEY(account,provider,bucket,at))""")
    db.execute("CREATE INDEX IF NOT EXISTS meters_recent ON meters(account,at)")


def finite_number(value):
    try:
        number = float(value)
    except (TypeError, ValueError):
        raise argparse.ArgumentTypeError("expected a number")
    if not math.isfinite(number) or number < 0:
        raise argparse.ArgumentTypeError("expected a finite, nonnegative number")
    return number


def record(db, account, provider, bucket, used, reset, at, plan=None):
    if (
        not isinstance(account, str)
        or not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", account)
        or not isinstance(bucket, str)
        or not 0 < len(bucket) <= 160
        or type(used) not in (int, float)
        or not 0 <= used <= 100
        or type(at) is not int
        or type(reset) is not int
        or not 0 < at < reset
        or (plan is not None and (not isinstance(plan, str) or len(plan) > 128))
    ):
        raise ValueError(
            "meter needs an account, bucket, 0–100% usage, and a future reset at observation time"
        )
    values = (account, provider, bucket, at, reset, used, plan)
    db.execute(
        """INSERT OR IGNORE INTO meters(account,provider,bucket,at,reset,used,plan)
                      VALUES(?,?,?,?,?,?,?)""",
        values,
    )
    existing = db.execute(
        """SELECT reset,used,plan FROM meters
                             WHERE account=? AND provider=? AND bucket=? AND at=?""",
        values[:4],
    ).fetchone()
    if tuple(existing) != values[4:]:
        raise ValueError("different observations have the same meter timestamp")


def quantile(values, probability):
    ordered = sorted(values)
    index = (len(ordered) - 1) * probability
    lower = int(index)
    return ordered[lower] + (index - lower) * (
        ordered[math.ceil(index)] - ordered[lower]
    )


def interval_samples(readings, calls):
    """Non-overlapping complete spans; include flat readings until the meter moves."""
    first = None
    cursor = 0
    accumulated = 0
    missing = 0
    for current in readings:
        while cursor < len(calls) and calls[cursor][0] <= current["at"]:
            price = calls[cursor][1]
            if price is None:
                missing += 1
            else:
                accumulated += price
            cursor += 1
        if first is not None:
            elapsed = current["at"] - first["at"]
            delta = current["used"] - first["used"]
            boundary = (
                current["reset"] != first["reset"]
                or current["plan"] != first["plan"]
                or delta < 0
                or elapsed > DAY
            )
            if not boundary and delta < 2:
                continue
            if not boundary:
                yield (
                    delta,
                    elapsed,
                    fuel(accumulated),
                    missing,
                    first["at"],
                    current["at"],
                )
        first = current
        accumulated = missing = 0


def calibration(samples):
    points = [
        (delta, duration, spent)
        for delta, duration, spent, missing, _, _ in samples
        if spent > 0 and not missing
    ]
    ratios = [delta / spent for delta, _, spent in points]
    # Evaluate each prediction using only prior observations, at its original time.
    errors = []
    covered = 0
    for i in range(3, len(points)):
        delta, _, spent = points[i]
        prior = ratios[max(0, i - 30) : i]
        predicted = median(prior) * spent
        errors.append(abs(predicted - delta))
        covered += (
            quantile(prior, 0.1) * spent - 1
            <= delta
            <= quantile(prior, 0.9) * spent + 1
        )
    return ratios[-30:], {
        "spans": len(points),
        "held_out": len(errors),
        "mean_absolute_error_pp": round(sum(errors) / len(errors), 3)
        if errors
        else None,
        "interval_coverage": round(covered / len(errors), 3) if errors else None,
    }


def active_durations(spans, exchanges):
    """Intersect sorted observation spans with the union of measured account-bound exchange clocks."""
    merged = []
    for start, end in sorted(exchanges):
        if end <= start:
            continue
        if merged and start <= merged[-1][1]:
            merged[-1][1] = max(merged[-1][1], end)
        else:
            merged.append([start, end])
    i = 0
    rates = []
    for left, right, delta in spans:
        while i < len(merged) and merged[i][1] <= left:
            i += 1
        j = i
        active = 0
        while j < len(merged) and merged[j][0] < right:
            active += min(right, merged[j][1]) - max(left, merged[j][0])
            j += 1
        if active > 0:
            rates.append(delta * 3600 / active)
    return rates


def bucket_report(readings, calls, now, requested, model=None, mix=None, exchanges=()):
    last = readings[-1]
    applicable = []
    for row in reversed(readings):
        if row["plan"] != last["plan"]:
            break
        applicable.append(row)
    samples = list(interval_samples(reversed(applicable), calls))
    ratios, validation = calibration(samples)
    spans = [
        (left, right, delta)
        for delta, _, _, missing, left, right in samples
        if not missing
    ]
    learned = mix_model.learn(spans, calls) if spans else {}
    trend = [
        delta * 3600 / duration
        for delta, duration, _, _, _, _ in samples
        if duration > 0
    ]
    remaining = 100 - last["used"]
    hours = remaining / median(trend[-12:]) if trend else None
    stale = now - last["at"] > 3600 or now >= last["reset"]
    fit = "unknown"
    capacity = None
    unexplained = sum(d for d, _, f, missing, _, _ in samples if not f or missing)
    total_delta = sum(sample[0] for sample in samples)
    qualified = (
        validation["held_out"] >= 3
        and validation["interval_coverage"] >= 0.6
        and unexplained <= total_delta * 0.25
    )
    if not stale:
        if remaining <= 0:
            fit = "no"
        if len(ratios) >= 3 and not last["bucket"].startswith("group-"):
            capacity = [
                round(max(0, remaining - 1) / quantile(ratios, 0.9), 2),
                round((remaining + 1) / quantile(ratios, 0.1), 2),
            ]
            if requested is not None and qualified:
                fit = (
                    "yes"
                    if requested <= capacity[0]
                    else "no"
                    if requested > capacity[1]
                    else "unknown"
                )
                if remaining <= 0:
                    fit = "no"
    # Name-scoped meters can apply to only one family on a mixed account.
    # Avoid offering a family-specific fit until the provider scope is known.
    named = last["bucket"].startswith("group-")
    rates_active = active_durations(
        [
            (left, right, delta)
            for delta, _, spent, missing, left, right in samples
            if spent and not missing
        ],
        exchanges,
    )
    active_range = None
    if len(rates_active) >= 3 and not stale:
        active_range = [
            round(remaining / quantile(rates_active[-12:], p), 2) for p in (0.9, 0.1)
        ]
    estimate = None
    if qualified and not stale and not named and mix is not None and model in learned:
        fit_info = learned[model]
        estimate = mix_model.predict(fit_info["pp_per_million"], mix)
        if estimate is not None:
            error = 1 + fit_info["worst_held_out_error_pp"]
            fit = (
                "yes"
                if estimate + error <= remaining
                else "no"
                if estimate - error > remaining
                else "unknown"
            )
            if remaining == 0 and sum(mix):
                fit = "no"
    speeds = [delta * 3600 / duration for delta, duration, _, _, _, _ in samples]
    clock_range = None
    if not stale and len(speeds) >= 3:
        clock_range = [
            round(remaining / quantile(speeds[-12:], p), 2) for p in (0.9, 0.1)
        ]
    return {
        "provider": last["provider"],
        "bucket": last["bucket"],
        "plan": last["plan"],
        "observed_at": last["at"],
        "resets_at": last["reset"],
        "stale": stale,
        "used_percent": last["used"],
        "token_mix_estimate_pp": estimate,
        "model_calibration": {} if named else learned,
        "clock_hours_range": clock_range,
        "account_bound_active_hours_range": active_range,
        "remaining_percent_at_observation": remaining,
        "fuel_range_at_observation": capacity,
        "fit": fit,
        "hours_to_exhaustion_at_recent_clock_pace": round(hours, 2)
        if hours is not None and not stale
        else None,
        "reset_before_exhaustion_at_recent_pace": last["at"] + 3600 * hours
        >= last["reset"]
        if hours is not None and not stale
        else None,
        "unattributed_movement_pp": sum(
            d for d, _, f, missing, _, _ in samples if not f or missing
        ),
        "validation": validation,
    }


def meter_sources(db):
    fields = "provider,account,bucket,at,reset,used,plan"
    sources = "SELECT " + fields + ", 1 AS live FROM meters"
    if db.execute(
        "SELECT 1 FROM sqlite_master WHERE type='view' AND name='trail_native_meters'"
    ).fetchone():
        sources += (
            " UNION ALL SELECT " + fields + ", 0 AS live FROM trail_native_meters"
        )
    return sources


def accounts(args, db):
    rows = db.execute(
        "SELECT account,provider,bucket,plan,min(at) AS first_seen,max(at) AS last_seen,count(*) AS observations "
        "FROM ("
        + meter_sources(db)
        + ") GROUP BY account,provider,bucket,plan ORDER BY last_seen DESC"
    )
    print(json.dumps({"meters": [dict(row) for row in rows]}))


def forecast(
    db, account, requested=None, as_of=None, bucket=None, model=None, mix=None
):
    now = int(time.time()) if as_of is None else as_of
    sources = meter_sources(db)
    confirmations = plans.effective(db, sources, account, now)
    groups = defaultdict(list)
    # Native and daemon observations may report the same instant. Discard contradictions.
    moments = {}
    conflicts = set()
    latest = {}
    conflict_at = {}
    dated_plans = defaultdict(lambda: defaultdict(set))
    for row in db.execute(
        "SELECT * FROM ("
        + meter_sources(db)
        + ") WHERE account=? AND at BETWEEN ? AND ? ORDER BY at,live",
        (account, now - HISTORY, now),
    ):
        confirmation = confirmations.get(row["provider"])
        if confirmation and row["at"] < confirmation["at"]:
            continue
        if row["plan"]:
            dated_plans[row["provider"]][row["at"]].add(row["plan"])
        key = (row["provider"], row["bucket"], row["at"])
        previous = moments.get(key)
        if previous is not None:
            plan_conflict = (
                previous["plan"] and row["plan"] and previous["plan"] != row["plan"]
            )
            if plan_conflict or (previous["used"], previous["reset"]) != (
                row["used"],
                row["reset"],
            ):
                conflicts.add(key)
                conflict_at[key[:2]] = key[2]
        if previous is None or row["plan"] or not previous["plan"]:
            moments[key] = row
        latest[key[:2]] = key[2]
    for key, row in moments.items():
        if key[2] > conflict_at.get(key[:2], -1):
            groups[key[:2]].append(row)
    calls = defaultdict(list)
    active = defaultdict(list)
    if groups:
        target = """WITH owned_sources AS (
              SELECT src FROM sources WHERE account=?
              UNION SELECT s.src FROM billing_windows w JOIN sources s ON s.sid=w.session
                   WHERE w.account=? AND w.end>=? AND w.start<=?
            ) SELECT u.* FROM trail_usage u WHERE u.exchange_id IN
              (SELECT id FROM exchanges WHERE src IN (SELECT src FROM owned_sources))
              AND u.account=? AND u.timestamp BETWEEN ? AND ? ORDER BY u.timestamp"""
        exchange_bounds = {}
        for row in db.execute(
            target, (account, account, now - HISTORY, now, account, now - HISTORY, now)
        ):
            k = (row["provider"], row["exchange_id"])
            if k not in exchange_bounds:
                exchange_bounds[k] = [row["timestamp"], row["timestamp"]]
            else:
                exchange_bounds[k][1] = row["timestamp"]
            calls[row["provider"]].append(
                (
                    row["timestamp"],
                    price_call(row),
                    row["model"],
                    tuple(row[k] for k in mix_model.TOKEN_FIELDS),
                )
            )
        # Clamp to first/last verified receipt on this payer. A resumed thread can change payer.
        for (provider, _), bounds in exchange_bounds.items():
            active[provider].append(bounds)
    reports = [
        bucket_report(
            rows, calls[provider], now, requested, model, mix, active[provider]
        )
        for (provider, _), rows in groups.items()
    ]
    for (provider, name), at in latest.items():
        if (provider, name, at) in conflicts:
            reports.append(
                {
                    "provider": provider,
                    "bucket": name,
                    "observed_at": at,
                    "plan": None,
                    "used_percent": None,
                    "resets_at": None,
                    "fit": "unknown",
                    "conflicting_latest": True,
                    "stale": now - at > 3600,
                }
            )
    # A verified plan change can retire meters. Otherwise a missing refresh stays unknown.
    for entry in reports:
        observed = dated_plans[entry["provider"]]
        current = observed[max(observed)] if observed else set()
        ambiguous = len(current) > 1
        entry["conflicting_plan"] = ambiguous
        if ambiguous:
            entry["fit"] = "unknown"
            for key in (
                "hours_to_exhaustion_at_recent_clock_pace",
                "reset_before_exhaustion_at_recent_pace",
                "account_bound_active_hours_range",
                "clock_hours_range",
                "fuel_range_at_observation",
                "token_mix_estimate_pp",
            ):
                entry[key] = None
        entry["historical_plan"] = bool(
            entry["plan"] and current and not ambiguous and entry["plan"] not in current
        )
    if bucket is not None:
        reports = [entry for entry in reports if entry["bucket"] == bucket]
    for entry in reports:
        entry["model_scope"] = "shared"
        if not entry["bucket"].startswith("group-"):
            continue
        scope = "unknown"
        if (
            entry["provider"] == "anthropic"
            and entry["bucket"] == "group-fable-weekly"
            and model in catalog()["anthropic"]
        ):
            if model.startswith("claude-fable-"):
                scope = "applicable"
            elif model.startswith(("claude-opus-", "claude-sonnet-", "claude-haiku-")):
                scope = "inapplicable"
        entry["model_scope"] = scope
        if scope == "unknown" and bucket is None:
            entry["fit"] = "unknown"
    fits = [
        row["fit"]
        for row in reports
        if not row["historical_plan"] and row["model_scope"] != "inapplicable"
    ]
    fit = (
        "no"
        if "no" in fits
        else "yes"
        if fits and all(v == "yes" for v in fits)
        else "unknown"
    )
    providers = {row["provider"] for row in reports if not row["historical_plan"]}
    has_price = bool(model and len(providers) == 1 and reference_rates(next(iter(providers)), model))
    return {
        "account": account,
        "as_of": now,
        "plan_confirmations": confirmations,
        **plans.references(reports, confirmations, now, model),
        "conflicting_observations": len(conflicts),
        "requested_fuel": requested,
        "has_reference_price": has_price,
        "fit": fit,
        "buckets": reports,
        "scope": "observed buckets, prior workload mix, account-bound calls",
    }


def register(sub):
    plans.register(sub, meter_sources)
    sub.add_parser(
        "accounts",
        help="list observed plans, quota windows and unattributed native readings",
    ).set_defaults(func=accounts)
    meter = sub.add_parser("meter", help="record a provider quota observation")
    meter.add_argument("--account", required=True)
    meter.add_argument(
        "--provider", choices=["openai", "anthropic", "google"], required=True
    )
    meter.add_argument("--bucket", required=True)
    meter.add_argument("--used", type=finite_number, required=True)
    meter.add_argument("--reset", type=int, required=True)
    meter.add_argument("--at", type=int)
    meter.add_argument("--plan")

    def capture(args, db):
        record(
            db,
            args.account,
            args.provider,
            args.bucket,
            args.used,
            args.reset,
            int(time.time()) if args.at is None else args.at,
            args.plan,
        )
        print(json.dumps({"recorded": True}))

    meter.set_defaults(func=capture)
    p = sub.add_parser(
        "forecast", help="estimate quota runway and test a proposed budget"
    )
    p.add_argument("--account", required=True)
    p.add_argument("--fuel", type=finite_number)
    p.add_argument("--as-of", type=int)
    p.add_argument("--bucket")
    p.add_argument(
        "--model", help="exact model for public reference and calibrated token mixes"
    )
    p.add_argument(
        "--mix", nargs=4, type=int, metavar=("INPUT", "READ", "WRITE", "OUTPUT")
    )

    def emit(a, db):
        if a.mix and (not a.model or min(a.mix) < 0):
            raise ValueError("a token mix needs an exact model and nonnegative counts")
        print(
            json.dumps(
                forecast(db, a.account, a.fuel, a.as_of, a.bucket, a.model, a.mix)
            )
        )

    p.set_defaults(func=emit)
