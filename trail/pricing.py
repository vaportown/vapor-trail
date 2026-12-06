"""Immutable standard-service text-token reference prices. One fuel = USD 0.01."""

from decimal import Decimal, ROUND_HALF_UP
from functools import lru_cache
from importlib import resources
import json

BASIS = "models.dev/2026-12-06/standard-text-v1"
SCALE = 1_000_000


@lru_cache(maxsize=1)
def catalog():
    with resources.files("trail").joinpath("rates.json").open() as handle:
        return json.load(handle, parse_float=Decimal)["providers"]


def reference_rates(provider, model):
    """Look up the native model ID under the same pricing basis used for receipts."""
    # Antigravity reports the effort setting in its model ID. Keep the original on the receipt.
    if provider == "google" and model in (
        "gemini-4-neon-medium",
        "gemini-4-carbon-medium",
    ):
        model = model.removesuffix("-medium")
    return catalog().get(provider, {}).get(model)


def price_call(row):
    """Return integer microfuel for one request, or None for incomplete evidence.

    Count mutually exclusive tokens only. A reference price uses standard service,
    independently of the account's private plan, priority mode or actual invoice.
    """
    data = dict(row)
    provider = data.get("provider")
    model = data.get("model")
    base = reference_rates(provider, model)
    if not base:
        return None
    counts = {}
    for key in ("input", "cache_read", "cache_write", "output"):
        n = data.get(key)
        if not isinstance(n, int) or n < 0:
            return None
        counts[key] = n
    rates = dict(base)
    context = sum(counts[key] for key in ("input", "cache_read", "cache_write"))
    for tier in sorted(base.get("tiers", []), key=lambda t: t["tier"].get("size", 0)):
        threshold = tier["tier"]
        if threshold.get("type") == "context" and context > threshold["size"]:
            if data.get("method") == "total_delta":
                return None
            rates.update(tier)
    if not base.get("tiers") and context > 200_000:
        if base.get("context_over_200k") and data.get("method") == "total_delta":
            return None
        rates.update(base.get("context_over_200k", {}))
    if any(n and rates.get(key) is None for key, n in counts.items()):
        return None
    cost = sum(n * Decimal(rates.get(key, 0)) for key, n in counts.items())
    # Long writes replace the short write rate. Cache TTL defaults form part of the basis.
    long_writes = data.get("cache_write_1h") or 0
    writes_12h = data.get("cache_write_12h") or 0
    if (
        min(long_writes, writes_12h) < 0
        or long_writes + writes_12h > counts["cache_write"]
    ):
        return None
    if long_writes:
        if provider != "anthropic":
            return None
        cost += long_writes * (
            2 * Decimal(rates["input"]) - Decimal(rates["cache_write"])
        )
    if writes_12h:
        if provider != "openai":
            return None
        cost += writes_12h * Decimal(rates["cache_write"])
    # (USD per million tokens) * tokens * (100 fuel/USD) * (1M microfuel/fuel) / 1M.
    return int((100 * cost).to_integral_value(rounding=ROUND_HALF_UP))


def fuel(microfuel):
    return round(microfuel / SCALE, 6)
