// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Immutable standard-service text-token reference prices. One fuel = USD 0.01.

use crate::py;
use serde_json::{Map, Value};
use std::sync::LazyLock;

pub const BASIS: &str = "models.dev/2026-12-06/standard-text-v1";
pub const SCALE: i64 = 1_000_000;
/// Rates are exact decimals with at most 12 fractional digits in this fixed point.
const RATE_SCALE: i128 = 1_000_000_000_000;

pub const RATES_JSON: &str = include_str!("../data/rates.json");
pub const BENCHMARKS_JSON: &str = include_str!("../data/benchmarks.json");

static RATES: LazyLock<Map<String, Value>> = LazyLock::new(|| {
    let document: Value = serde_json::from_str(RATES_JSON).expect("bundled rates.json");
    document["providers"].as_object().cloned().expect("providers")
});

/// Provider name to a map of model name to its rate entry.
pub fn catalog() -> &'static Map<String, Value> {
    &RATES
}

pub fn benchmarks() -> Value {
    serde_json::from_str(BENCHMARKS_JSON).expect("bundled benchmarks.json")
}

/// Look up the native model ID under the same pricing basis used for receipts.
pub fn reference_rates(provider: Option<&str>, model: Option<&str>) -> Option<&'static Map<String, Value>> {
    let provider = provider?;
    let mut model = model?;
    // Antigravity reports the effort setting in its model ID. Keep the original on the receipt.
    if provider == "google" && matches!(model, "gemini-4-neon-medium" | "gemini-4-carbon-medium") {
        model = model.strip_suffix("-medium").unwrap_or(model);
    }
    catalog().get(provider)?.as_object()?.get(model)?.as_object()
}

/// A JSON rate as an exact fixed-point decimal, as Python's `Decimal` reads it.
fn decimal(v: &Value) -> Option<i128> {
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                return Some(i128::from(i) * RATE_SCALE);
            }
            // The bundled table spells each float with Python's shortest repr.
            let text = py::float_repr(n.as_f64()?);
            parse_decimal(&text)
        }
        _ => None,
    }
}

fn parse_decimal(text: &str) -> Option<i128> {
    let (mantissa, exponent) = match text.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i32>().ok()?),
        None => (text, 0),
    };
    let negative = mantissa.starts_with('-');
    let mantissa = mantissa.trim_start_matches(['-', '+']);
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    let mut value: i128 = digits.parse().ok()?;
    let mut scale = exponent - fraction.len() as i32 + 12;
    while scale > 0 {
        value = value.checked_mul(10)?;
        scale -= 1;
    }
    while scale < 0 {
        if value % 10 != 0 {
            return None;
        }
        value /= 10;
        scale += 1;
    }
    Some(if negative { -value } else { value })
}

fn get_rate(rates: &Map<String, Value>, k: &str) -> Option<i128> {
    match rates.get(k) {
        None => Some(0),
        Some(v) => decimal(v),
    }
}

/// Integer microfuel for one request, or `None` for incomplete evidence.
///
/// Count mutually exclusive tokens only. A reference price uses standard service,
/// independently of the account's private plan, priority mode, or actual invoice.
pub(crate) fn report_price(row: &Map<String, Value>) -> Option<i128> {
    let provider = row.get("provider").and_then(Value::as_str);
    let model = row.get("model").and_then(Value::as_str);
    let base = reference_rates(provider, model)?;
    if base.is_empty() {
        return None;
    }
    let mut counts = [0i64; 4];
    const KEYS: [&str; 4] = ["input", "cache_read", "cache_write", "output"];
    for (i, k) in KEYS.iter().enumerate() {
        let n = row.get(*k)?;
        if !py::is_int(n) && !n.is_boolean() {
            return None;
        }
        let n = n.as_i64().or_else(|| n.as_bool().map(i64::from))?;
        if n < 0 {
            return None;
        }
        counts[i] = n;
    }
    let method = row.get("method").and_then(Value::as_str);
    let mut rates = base.clone();
    let context: i128 = counts[..3].iter().copied().map(i128::from).sum();
    let mut tiers: Vec<&Value> = base
        .get("tiers")
        .and_then(Value::as_array)
        .map(|t| t.iter().collect())
        .unwrap_or_default();
    let size = |t: &Value| t.get("tier").and_then(|x| x.get("size")).and_then(Value::as_i64).unwrap_or(0);
    tiers.sort_by_key(|t| size(t));
    for tier in &tiers {
        let threshold = tier.get("tier");
        let is_context = threshold.and_then(|t| t.get("type")).and_then(Value::as_str) == Some("context");
        if is_context && context > i128::from(threshold.and_then(|t| t.get("size")).and_then(Value::as_i64)?) {
            if method == Some("total_delta") {
                return None;
            }
            if let Some(entries) = tier.as_object() {
                rates.extend(entries.clone());
            }
        }
    }
    let has_tiers = base.get("tiers").is_some_and(py::truthy);
    if !has_tiers && context > 200_000 {
        let over = base.get("context_over_200k");
        if py::truthy_opt(over) && method == Some("total_delta") {
            return None;
        }
        if let Some(Value::Object(entries)) = over {
            rates.extend(entries.clone());
        }
    }
    for (k, n) in KEYS.iter().zip(counts) {
        if n != 0 && rates.get(*k).is_none_or(Value::is_null) {
            return None;
        }
    }
    let mut cost: i128 = 0;
    for (k, n) in KEYS.iter().zip(counts) {
        cost += i128::from(n) * get_rate(&rates, k)?;
    }
    // Long writes replace the short write rate. Cache TTL defaults form part of the basis.
    let whole = |k: &str| -> i64 {
        match row.get(k) {
            Some(v) if py::truthy(v) => v.as_i64().unwrap_or(0),
            _ => 0,
        }
    };
    let long_writes = whole("cache_write_1h");
    let writes_12h = whole("cache_write_12h");
    if long_writes.min(writes_12h) < 0 || long_writes.checked_add(writes_12h)? > counts[2] {
        return None;
    }
    if long_writes != 0 {
        if provider != Some("anthropic") {
            return None;
        }
        cost += i128::from(long_writes) * (2 * decimal(rates.get("input")?)? - decimal(rates.get("cache_write")?)?);
    }
    if writes_12h != 0 {
        if provider != Some("openai") {
            return None;
        }
        cost += i128::from(writes_12h) * decimal(rates.get("cache_write")?)?;
    }
    // (USD per million tokens) * tokens * (100 fuel/USD) * (1M microfuel/fuel) / 1M,
    // rounded half away from zero like Decimal's ROUND_HALF_UP.
    let scaled = cost * 100;
    let quotient = scaled / RATE_SCALE;
    let remainder = (scaled % RATE_SCALE).abs();
    let rounded = if remainder * 2 >= RATE_SCALE {
        quotient + scaled.signum()
    } else {
        quotient
    };
    Some(rounded)
}

/// A receipt has room for a signed 64-bit microfuel amount. Reports can exceed it.
pub fn price_call(row: &Map<String, Value>) -> Option<i64> {
    let rounded = report_price(row)?;
    i64::try_from(rounded).ok()
}

/// Price one helper envelope's normalized text-token counts. The companion
/// computes a quote only. A host settles a run from the process it started.
pub fn helper_receipt(input: impl std::io::Read, mut out: impl std::io::Write) -> crate::error::Result<()> {
    use crate::error::{value, Error};
    use serde::{Deserialize, Serialize};
    use std::io::Read;
    #[derive(Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct Counts {
        provider: String,
        model: String,
        input: u32,
        cache_read: u32,
        cache_write: u32,
        output: u32,
        cache_write_1h: Option<u32>,
    }
    let mut bytes = Vec::new();
    input.take(2049).read_to_end(&mut bytes)?;
    if bytes.len() > 2048 {
        return value("Helper receipt exceeds 2 KiB");
    }
    let counts: Counts = serde_json::from_slice(&bytes).map_err(|_| Error::Value("Invalid helper usage report".into()))?;
    if !matches!(counts.provider.as_str(), "anthropic" | "openai" | "google")
        || counts.model.is_empty()
        || counts.model.len() > 128
        || !counts
            .model
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b':'))
        || counts.cache_write_1h.unwrap_or(0) > counts.cache_write
    {
        return value("Invalid helper usage report");
    }
    let nonzero = counts.input != 0 || counts.cache_read != 0 || counts.cache_write != 0 || counts.output != 0;
    let mut row = serde_json::to_value(counts)?;
    // A provider envelope can aggregate more than one request in a turn.
    // The ordinary meter also withholds a price if totals cross a tier.
    row["method"] = Value::from("total_delta");
    let amount = nonzero.then(|| price_call(row.as_object().unwrap())).flatten();
    let receipt = match amount {
        Some(microfuel) => serde_json::json!({"microfuel":microfuel,"basis":BASIS}),
        None => serde_json::json!({"microfuel":null,"reason":if nonzero {"unpriced_call"}else{"no_usage"}}),
    };
    serde_json::to_writer(&mut out, &receipt)?;
    writeln!(out)?;
    Ok(())
}

/// Microfuel as Fuel, rounded to six decimal places.
pub fn fuel(microfuel: i64) -> f64 {
    report_fuel(i128::from(microfuel))
}

pub(crate) fn report_fuel(microfuel: i128) -> f64 {
    if microfuel.unsigned_abs() <= 1 << f64::MANTISSA_DIGITS {
        py::round_to(microfuel as f64 / SCALE as f64, 6)
    } else {
        // Python divides two integers before rounding to f64. Casting a large numerator
        // first can lose a bit, so parse the exact decimal quotient in one conversion.
        let scaled = format!("{microfuel}e-6").parse().expect("decimal microfuel");
        py::round_to(scaled, 6)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_conversion_rounds_once_across_numeric_boundaries() {
        // Construct an independent fixed-point string as the decimal oracle.
        // Include every integer-width boundary a call or a group can cross.
        for shift in 0..=126 {
            let center = 1_i128 << shift;
            for delta in -32..=32 {
                let n = center + delta;
                let mag = n.unsigned_abs();
                let decimal = format!("{}.{:06}", mag / 1_000_000, mag % 1_000_000);
                let expected = decimal.parse::<f64>().unwrap().copysign(n as f64);
                assert_eq!(report_fuel(n), expected, "{n}");
                assert_eq!(report_fuel(-n), -expected, "-({n})");
            }
        }
    }
    use serde_json::json;

    fn row(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn bundled_rates_have_no_null_prices() {
        for models in catalog().values() {
            for rates in models.as_object().unwrap().values() {
                for (k, v) in rates.as_object().unwrap() {
                    assert!(!v.is_null(), "{k}");
                }
            }
        }
    }

    #[test]
    fn wide_caller_counts_never_wrap_context_or_write_tiers() {
        // Public pricing accepts wider counts than the transcript parser.
        let mut r = row(json!({"provider":"anthropic","model":"claude-fable-5-2",
            "input":i64::MAX,"cache_read":1,"cache_write":0,"output":0}));
        assert!(report_price(&r).is_some());
        assert!(price_call(&r).is_none());
        r.insert("input".into(), Value::from(0));
        r.insert("cache_write_1h".into(), Value::from(i64::MAX));
        r.insert("cache_write_12h".into(), Value::from(1));
        assert!(report_price(&r).is_none());
    }

    #[test]
    fn prices_match_decimal_arithmetic() {
        // claude-fable-5-2: input 8, cache_read 0.2, cache_write 10, output 40 USD per million.
        let r = row(
            json!({"provider":"anthropic","model":"claude-fable-5-2","input":1000,"cache_read":5000,"cache_write":300,"output":200,"method":"message","cache_write_1h":100}),
        );
        // 1000*8 + 5000*0.2 + 300*10 + 200*40 + 100*(16-10) = 8000+1000+3000+8000+600 = 20600 USD-micro -> 2060000 microfuel/1e6...
        assert_eq!(price_call(&r), Some(2_060_000));
        assert_eq!(parse_decimal("0.075"), Some(75_000_000_000));
        assert_eq!(parse_decimal("1e-05"), Some(10_000_000));
        assert_eq!(fuel(1_234_567), 1.234567);
    }
}
