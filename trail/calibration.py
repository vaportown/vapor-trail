"""Estimate per-token meter weights only when observed token mixes distinguish them."""

from collections import defaultdict
from statistics import median

TOKEN_FIELDS = ("input", "cache_read", "cache_write", "output")


def independent(columns):
    """Reject effectively collinear token mixes before estimating individual prices."""
    basis = []
    for column in columns:
        residual = list(column)
        for unit in basis:
            projection = sum(a * b for a, b in zip(residual, unit))
            residual = [a - projection * b for a, b in zip(residual, unit)]
        norm = sum(a * a for a in residual) ** 0.5
        original = sum(a * a for a in column) ** 0.5
        if norm < 0.05 * original:
            return False
        basis.append([a / norm for a in residual])
    return True


def coefficients(samples):
    active = [k for k in range(4) if any(row[0][k] for row in samples)]
    if not active:
        return None
    columns = [[float(row[0][k]) / 1_000_000 for row in samples] for k in active]
    if not independent(columns):
        return None
    residuals = [s[1] for s in samples]
    weights = [0.0] * len(columns)
    for _ in range(120):
        change = 0.0
        for i, col in enumerate(columns):
            old = weights[i]
            weights[i] = max(
                0.0,
                old
                + sum(x * y for x, y in zip(col, residuals)) / sum(x * x for x in col),
            )
            delta = weights[i] - old
            residuals = [y - delta * x for x, y in zip(col, residuals)]
            change = max(change, abs(delta) / max(1.0, old))
        if change < 0.00001:
            break
    return {TOKEN_FIELDS[k]: value for k, value in zip(active, weights)}


def predict(weights, mix):
    if any(mix[i] and k not in weights for i, k in enumerate(TOKEN_FIELDS)):
        return None
    return sum(n * weights.get(k, 0.0) / 1_000_000 for n, k in zip(mix, TOKEN_FIELDS))


def learn(observations, calls):
    """Single-model spans only; final third held out vs the simpler fuel-rate estimate."""
    groups = defaultdict(list)
    cursor = 0
    for left, right, delta in observations:
        while cursor < len(calls) and calls[cursor][0] <= left:
            cursor += 1
        included = []
        while cursor < len(calls) and calls[cursor][0] <= right:
            included.append(calls[cursor])
            cursor += 1
        if not included or any(r[1] is None for r in included):
            continue
        models = {r[2] for r in included}
        total = sum(r[1] for r in included) / 1_000_000
        if len(models) != 1 or not total:
            continue
        mix = [sum(r[3][k] for r in included) for k in range(4)]
        groups[models.pop()].append((mix, delta, total))
    result = {}
    for model, samples in groups.items():
        samples = samples[-60:]
        if len(samples) < 12:
            continue
        cut = len(samples) * 2 // 3
        train, test = samples[:cut], samples[cut:]
        weights = coefficients(train)
        if weights is None:
            continue
        prior = median(y / cost for _, y, cost in train)
        errors, naive = [], []
        for mix, target, cost in test:
            prediction = predict(weights, mix)
            if prediction is None:
                break
            errors.append(abs(target - prediction))
            naive.append(abs(target - prior * cost))
        if len(errors) != len(test) or sum(errors) > sum(naive) + 1e-8:
            continue
        final = coefficients(samples)
        if final is not None:
            result[model] = {
                "pp_per_million": final,
                "spans": len(samples),
                "held_out": len(test),
                "mae_pp": sum(errors) / len(test),
                "simple_mae_pp": sum(naive) / len(test),
                "worst_held_out_error_pp": max(errors),
            }
    return result
