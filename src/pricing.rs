// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Immutable standard-service text-token reference prices. One fuel = USD 0.01.

use crate::error::{value, Error, Result};
use crate::py;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
#[cfg(unix)]
use std::sync::OnceLock;
#[cfg(unix)]
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const BASIS: &str = "models.dev/2026-12-13/standard-text-v1";
pub const SCALE: i64 = 1_000_000;
/// Rates are exact decimals with at most 12 fractional digits in this fixed point.
const RATE_SCALE: i128 = 1_000_000_000_000;
const MODELS_DEV_URL: &str = "https://models.dev/api.json";
#[cfg(unix)]
const AUTO_REFRESH_COOLDOWN: Duration = Duration::from_secs(6 * 60 * 60);
const PRICED_RATE_KEYS: [&str; 4] = ["input", "cache_read", "cache_write", "output"];
const MAX_RATE_RATIO: i128 = 100;
const GOOGLE_EFFORT_SUFFIXES: [&str; 10] = [
    "-tiered-minimal",
    "-tiered-low",
    "-tiered-medium",
    "-tiered-high",
    "-tiered-xhigh",
    "-minimal",
    "-low",
    "-medium",
    "-high",
    "-xhigh",
];

pub const RATES_JSON: &str = include_str!("../data/rates.json");
pub const BENCHMARKS_JSON: &str = include_str!("../data/benchmarks.json");

struct RatesSnapshot {
    date: String,
    providers: Map<String, Value>,
}

static BUNDLED: LazyLock<RatesSnapshot> = LazyLock::new(|| {
    let document: Value = serde_json::from_str(RATES_JSON).expect("bundled rates.json");
    let date = document["date"].as_str().unwrap_or("").to_owned();
    let providers = document["providers"].as_object().cloned().expect("providers");
    RatesSnapshot { date, providers }
});

#[cfg(unix)]
static CACHE_DISABLED: AtomicBool = AtomicBool::new(false);
#[cfg(unix)]
static CACHED_RATES: OnceLock<Option<RatesSnapshot>> = OnceLock::new();

/// Disable the local rates cache overlay for the rest of this process (used by `parity-call`).
#[cfg(unix)]
pub(crate) fn disable_rates_cache() {
    CACHE_DISABLED.store(true, Ordering::Relaxed);
}

#[cfg(unix)]
fn cache_disabled() -> bool {
    CACHE_DISABLED.load(Ordering::Relaxed)
        || std::env::var_os("VAPOR_TRAIL_NO_CACHE").is_some_and(|v| v == "1")
        || std::env::var_os("TRAIL_PARITY_HARNESS").is_some_and(|v| v == "1")
}

/// Path to the local models.dev rates cache (`~/.cache/vapor-trail/rates.json`).
#[cfg(unix)]
pub fn rates_cache_path() -> PathBuf {
    if let Some(p) = std::env::var_os("VAPOR_TRAIL_RATES_CACHE").filter(|v| !v.is_empty()) {
        return crate::index::expanduser(&p.to_string_lossy());
    }
    let cache_root = match std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        Some(d) => crate::index::normalize(Path::new(&d)),
        None => crate::index::home().join(".cache"),
    };
    crate::index::normalize(&cache_root.join("vapor-trail").join("rates.json"))
}

#[cfg(unix)]
fn quarantine_path_for(cache_path: &Path) -> PathBuf {
    cache_path.with_extension("quarantined.json")
}

/// Path to the quarantined models.dev payload (`~/.cache/vapor-trail/rates.quarantined.json`).
#[cfg(unix)]
pub fn rates_quarantine_path() -> PathBuf {
    quarantine_path_for(&rates_cache_path())
}

fn parse_rates_raw(raw: &str) -> Option<RatesSnapshot> {
    let document: Value = serde_json::from_str(raw).ok()?;
    let date = document.get("date").and_then(Value::as_str).unwrap_or("").to_owned();
    let providers = document.get("providers")?.as_object()?.clone();
    Some(RatesSnapshot { date, providers })
}

fn collect_model_rates(provider: &str, model: &str, cost: &Map<String, Value>) -> std::result::Result<BTreeMap<String, i128>, String> {
    let mut out = BTreeMap::new();
    for (k, v) in cost {
        if k == "context_over_200k" {
            if !v.is_null() {
                let Some(sub) = v.as_object() else {
                    return Err(format!(
                        "quarantined models.dev rates: invalid context_over_200k on {provider}/{model}"
                    ));
                };
                for (sk, sv) in sub {
                    if sv.is_null() {
                        continue;
                    }
                    let Some(r) = decimal(sv) else {
                        return Err(format!(
                            "quarantined models.dev rates: invalid rate on {provider}/{model} (context_over_200k.{sk})"
                        ));
                    };
                    if r < 0 {
                        return Err(format!(
                            "quarantined models.dev rates: negative rate on {provider}/{model} (context_over_200k.{sk})"
                        ));
                    }
                    if PRICED_RATE_KEYS.contains(&sk.as_str()) {
                        out.insert(format!("context_over_200k.{sk}"), r);
                    }
                }
            }
        } else if k == "tiers" {
            if !v.is_null() {
                let Some(arr) = v.as_array() else {
                    return Err(format!("quarantined models.dev rates: invalid tiers on {provider}/{model}"));
                };
                for (idx, item) in arr.iter().enumerate() {
                    let Some(obj) = item.as_object() else {
                        return Err(format!("quarantined models.dev rates: invalid tier on {provider}/{model}"));
                    };
                    let label = match obj.get("tier").and_then(Value::as_object) {
                        Some(t) => format!(
                            "tiers.{}:{}",
                            t.get("type").and_then(Value::as_str).unwrap_or("tier"),
                            t.get("size").and_then(Value::as_i64).unwrap_or(idx as i64)
                        ),
                        None => format!("tiers.{idx}"),
                    };
                    for (sk, sv) in obj {
                        if sk == "tier" || sv.is_null() {
                            continue;
                        }
                        let Some(r) = decimal(sv) else {
                            return Err(format!(
                                "quarantined models.dev rates: invalid rate on {provider}/{model} ({label}.{sk})"
                            ));
                        };
                        if r < 0 {
                            return Err(format!(
                                "quarantined models.dev rates: negative rate on {provider}/{model} ({label}.{sk})"
                            ));
                        }
                        if PRICED_RATE_KEYS.contains(&sk.as_str()) {
                            out.insert(format!("{label}.{sk}"), r);
                        }
                    }
                }
            }
        } else if !v.is_null() {
            let Some(r) = decimal(v) else {
                return Err(format!("quarantined models.dev rates: invalid rate on {provider}/{model} ({k})"));
            };
            if r < 0 {
                return Err(format!("quarantined models.dev rates: negative rate on {provider}/{model} ({k})"));
            }
            if PRICED_RATE_KEYS.contains(&k.as_str()) {
                out.insert(k.clone(), r);
            }
        }
    }
    if !out.contains_key("input") || !out.contains_key("output") {
        return Err(format!(
            "quarantined models.dev rates: missing input or output rate on {provider}/{model}"
        ));
    }
    Ok(out)
}

#[cfg(any(unix, test))]
fn has_nonnegative_rates(providers: &Map<String, Value>) -> bool {
    for (provider, models) in providers {
        let Some(models) = models.as_object() else {
            return false;
        };
        for (model, cost) in models {
            let Some(cost) = cost.as_object() else {
                return false;
            };
            if collect_model_rates(provider, model, cost).is_err() {
                return false;
            }
        }
    }
    true
}

#[cfg(any(unix, test))]
fn parse_rates_snapshot(raw: &str) -> Option<RatesSnapshot> {
    let parsed = parse_rates_raw(raw)?;
    has_nonnegative_rates(&parsed.providers).then_some(parsed)
}

#[cfg(unix)]
fn load_cached_rates() -> Option<RatesSnapshot> {
    if cache_disabled() {
        return None;
    }
    if cfg!(test) && std::env::var_os("VAPOR_TRAIL_RATES_CACHE").is_none_or(|v| v.is_empty()) {
        return None;
    }
    let raw = fs::read_to_string(rates_cache_path()).ok()?;
    parse_rates_snapshot(&raw)
}

#[cfg(unix)]
fn cached_rates() -> Option<&'static RatesSnapshot> {
    if cache_disabled() {
        return None;
    }
    CACHED_RATES.get_or_init(load_cached_rates).as_ref()
}

// The Windows preview prices input only from the bundled table.
#[cfg(windows)]
fn cached_rates() -> Option<&'static RatesSnapshot> {
    None
}

/// Provider name to a map of model name to its rate entry.
pub fn catalog() -> &'static Map<String, Value> {
    &BUNDLED.providers
}

pub fn benchmarks() -> Value {
    serde_json::from_str(BENCHMARKS_JSON).expect("bundled benchmarks.json")
}

fn lookup_in_providers<'a>(providers: &'a Map<String, Value>, provider: &str, model: &str) -> Option<&'a Map<String, Value>> {
    let models = providers.get(provider)?.as_object()?;
    if let Some(entry) = models.get(model).and_then(Value::as_object) {
        return Some(entry);
    }
    // Antigravity reports the effort setting in its model ID. Keep the original on the receipt.
    if provider == "google" {
        for suffix in GOOGLE_EFFORT_SUFFIXES {
            if let Some(base) = model.strip_suffix(suffix) {
                if let Some(entry) = models.get(base).and_then(Value::as_object) {
                    return Some(entry);
                }
            }
        }
    }
    None
}

fn resolve_rates<'a>(
    bundled_date: &str,
    bundled: &'a Map<String, Value>,
    cached: Option<&'a RatesSnapshot>,
    provider: &str,
    model: &str,
) -> Option<&'a Map<String, Value>> {
    if let Some(cache) = cached {
        if cache.date.as_str() > bundled_date {
            return lookup_in_providers(&cache.providers, provider, model).or_else(|| lookup_in_providers(bundled, provider, model));
        }
        return lookup_in_providers(bundled, provider, model).or_else(|| lookup_in_providers(&cache.providers, provider, model));
    }
    lookup_in_providers(bundled, provider, model)
}

/// Model IDs available to the receipt reader. Callers must ask for a receipt
/// before relying on a price, since the selected usage can cross a tier.
/// spec[impl fuel.price.catalog]
pub(crate) fn price_references(provider: &str) -> Vec<&'static str> {
    let mut names = Vec::new();
    for table in std::iter::once(catalog()).chain(cached_rates().map(|cache| &cache.providers)) {
        if let Some(models) = table.get(provider).and_then(Value::as_object) {
            names.extend(models.keys().map(String::as_str).filter(|name| valid_receipt_model(name)));
        }
    }
    names.sort_unstable();
    names.dedup();
    names.retain(|id| reference_rates(Some(provider), Some(id)).is_some());
    names
}

pub(crate) fn valid_receipt_model(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b':'))
}

/// Look up the native model ID under the same pricing basis used for receipts.
pub fn reference_rates(provider: Option<&str>, model: Option<&str>) -> Option<&'static Map<String, Value>> {
    let provider = provider?;
    let model = model?;
    resolve_rates(&BUNDLED.date, catalog(), cached_rates(), provider, model)
}

/// Extract reproducible text-model reference rates from raw models.dev API JSON bytes.
pub fn extract_rates_json(source: &[u8], date: &str) -> Result<(String, String, usize)> {
    let catalog: Value = serde_json::from_slice(source)?;
    let mut providers = Map::new();
    let mut count = 0usize;
    for (_, provider) in crate::index::ALL_PROVIDERS {
        // Older snapshots predate xAI support. The recent-model check
        // rejects a refresh if it would remove a rate in use.
        if provider == "xai" && catalog.get(provider).is_none() {
            continue;
        }
        let Some(model_map) = catalog.get(provider).and_then(|p| p.get("models")).and_then(Value::as_object) else {
            return value(format!("models.dev catalog missing provider {provider}"));
        };
        let mut models: Vec<(&String, &Value)> = model_map.iter().collect();
        models.sort_by(|a, b| a.0.cmp(b.0));
        let mut rates = Map::new();
        for (name, model) in models {
            let Some(cost) = model.get("cost").and_then(Value::as_object) else {
                continue;
            };
            let text = model
                .get("modalities")
                .and_then(|m| m.get("output"))
                .and_then(Value::as_array)
                .is_some_and(|o| o.iter().any(|m| m == "text"));
            if text && cost.contains_key("input") && cost.contains_key("output") {
                rates.insert(name.clone(), Value::Object(cost.clone()));
                count += 1;
            }
        }
        providers.insert(provider.into(), Value::Object(rates));
    }
    let digest: String = Sha256::digest(source).iter().map(|b| format!("{b:02x}")).collect();
    let result = py::object([
        ("date", Value::String(date.to_owned())),
        ("source", Value::String(MODELS_DEV_URL.into())),
        ("sha256", Value::String(digest.clone())),
        ("providers", Value::Object(providers)),
    ]);
    let style = py::Style {
        indent: Some(2),
        ..py::DEFAULT.sorted()
    };
    Ok((py::dumps(&result, style) + "\n", digest, count))
}

#[cfg(unix)]
fn utc_today() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, m, d) = crate::parser::civil_from_days(secs.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(unix)]
fn fetch_models_dev(timeout_secs: u64) -> Result<Vec<u8>> {
    if std::env::var_os("VAPOR_TRAIL_OFFLINE").is_some_and(|v| v == "1") {
        return value("offline mode enabled (VAPOR_TRAIL_OFFLINE=1)");
    }
    let url = std::env::var("VAPOR_TRAIL_MODELS_DEV_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| MODELS_DEV_URL.to_owned());
    let output = Command::new("curl")
        .args(["-fsSL", "--max-time", &timeout_secs.to_string(), &url])
        .output()
        .map_err(|e| Error::Value(format!("failed to run curl: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return value(if detail.is_empty() {
            format!("curl exited with status {}", output.status)
        } else {
            format!("failed to fetch models.dev rates: {detail}")
        });
    }
    Ok(output.stdout)
}

#[cfg(unix)]
fn effective_baseline(bundled: &RatesSnapshot, existing_cache: Option<&RatesSnapshot>) -> Map<String, Value> {
    let mut out = Map::new();
    for (_, provider) in crate::index::ALL_PROVIDERS {
        let mut merged = bundled
            .providers
            .get(provider)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(cache) = existing_cache {
            if let Some(cached_models) = cache.providers.get(provider).and_then(Value::as_object) {
                if cache.date.as_str() > bundled.date.as_str() {
                    for (m, v) in cached_models {
                        merged.insert(m.clone(), v.clone());
                    }
                } else {
                    for (m, v) in cached_models {
                        merged.entry(m.clone()).or_insert_with(|| v.clone());
                    }
                }
            }
        }
        out.insert(provider.into(), Value::Object(merged));
    }
    out
}

// spec[impl fuel.price.quarantine+2]
fn validate_rates_update(
    candidate: &RatesSnapshot,
    baseline: &Map<String, Value>,
    recent_models: &[(String, String)],
) -> std::result::Result<(), String> {
    let mut total_models = 0usize;
    for (_, provider) in crate::index::ALL_PROVIDERS {
        if provider == "xai" && !candidate.providers.contains_key(provider) {
            continue;
        }
        let Some(models) = candidate.providers.get(provider).and_then(Value::as_object) else {
            return Err(format!("quarantined models.dev rates: missing provider {provider}"));
        };
        let baseline_models = baseline.get(provider).and_then(Value::as_object);
        for (model, cost_val) in models {
            let Some(cost) = cost_val.as_object() else {
                return Err(format!("quarantined models.dev rates: invalid cost record on {provider}/{model}"));
            };
            let next_rates = collect_model_rates(provider, model, cost)?;
            let prev_rates = baseline_models
                .and_then(|m| m.get(model))
                .and_then(Value::as_object)
                .and_then(|c| collect_model_rates(provider, model, c).ok());
            for (field, &rate) in &next_rates {
                if rate == 0 && prev_rates.as_ref().and_then(|p| p.get(field)).copied() != Some(0) {
                    return Err(format!("quarantined models.dev rates: zero rate on {provider}/{model} ({field})"));
                }
                if let Some(&prev) = prev_rates.as_ref().and_then(|p| p.get(field)) {
                    if prev > 0 && rate > 0 {
                        if prev.checked_mul(MAX_RATE_RATIO).is_none_or(|limit| rate >= limit) {
                            return Err(format!(
                                "quarantined models.dev rates: >=100x rate spike on {provider}/{model} ({field})"
                            ));
                        }
                        if rate.checked_mul(MAX_RATE_RATIO).is_none_or(|limit| prev >= limit) {
                            return Err(format!(
                                "quarantined models.dev rates: >=100x rate drop on {provider}/{model} ({field})"
                            ));
                        }
                    }
                }
            }
            total_models += 1;
        }
    }
    if total_models == 0 {
        return Err("quarantined models.dev rates: empty catalog".into());
    }
    for (provider, model) in recent_models {
        if lookup_in_providers(baseline, provider, model).is_some() && lookup_in_providers(&candidate.providers, provider, model).is_none()
        {
            return Err(format!("quarantined models.dev rates: removed recent model {provider}/{model}"));
        }
    }
    Ok(())
}

/// Validate extracted models.dev rates JSON against the bundled reference rates.
pub fn validate_bundled_rates_json(rates_json: &str) -> Result<()> {
    let Some(candidate) = parse_rates_raw(rates_json) else {
        return value("invalid extracted rates JSON");
    };
    validate_rates_update(&candidate, &BUNDLED.providers, &[]).map_err(Error::Value)
}

#[cfg(unix)]
fn recent_models_from_db_path(db_path: Option<&Path>) -> Vec<(String, String)> {
    let Some(path) = db_path.filter(|p| p.is_file()) else {
        return Vec::new();
    };
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(db) = rusqlite::Connection::open_with_flags(path, flags) else {
        return Vec::new();
    };
    crate::index::recent_models_in_use(&db).unwrap_or_default()
}

#[cfg(unix)]
fn write_quarantined_rates(cache_path: &Path, date: &str, sha256: &str, reason: &str, providers: Map<String, Value>) -> Result<()> {
    let quarantine_path = quarantine_path_for(cache_path);
    if let Some(parent) = quarantine_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let payload = py::object([
        ("date", Value::String(date.to_owned())),
        ("reason", Value::String(reason.to_owned())),
        ("sha256", Value::String(sha256.to_owned())),
        ("source", Value::String(MODELS_DEV_URL.into())),
        ("providers", Value::Object(providers)),
    ]);
    let style = py::Style {
        indent: Some(2),
        ..py::DEFAULT.sorted()
    };
    let text = py::dumps(&payload, style) + "\n";
    crate::index::atomic_write(&quarantine_path, |w| {
        w.write_all(text.as_bytes())?;
        Ok(())
    })
}

#[cfg(unix)]
fn refresh_rates_cache_with_recent(timeout_secs: u64, recent_models: &[(String, String)]) -> Result<Value> {
    let raw = fetch_models_dev(timeout_secs)?;
    let date = utc_today();
    let (json, sha256, models) = extract_rates_json(&raw, &date)?;
    let Some(candidate) = parse_rates_raw(&json) else {
        return value("invalid extracted models.dev rates");
    };
    let path = rates_cache_path();
    let existing_cache = fs::read_to_string(&path).ok().and_then(|s| parse_rates_snapshot(&s));
    let baseline = effective_baseline(&BUNDLED, existing_cache.as_ref());
    if let Err(reason) = validate_rates_update(&candidate, &baseline, recent_models) {
        let _ = write_quarantined_rates(&path, &date, &sha256, &reason, candidate.providers);
        return value(reason);
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    crate::index::atomic_write(&path, |w| {
        w.write_all(json.as_bytes())?;
        Ok(())
    })?;
    let _ = fs::remove_file(quarantine_path_for(&path));
    Ok(py::object([
        ("path", Value::String(crate::index::path_str(&path))),
        ("date", Value::String(date)),
        ("sha256", Value::String(sha256)),
        ("models", Value::from(models as u64)),
    ]))
}

#[cfg(unix)]
pub(crate) fn refresh_rates_cache_for_db(timeout_secs: u64, db_path: Option<&Path>) -> Result<Value> {
    let recent = recent_models_from_db_path(db_path);
    refresh_rates_cache_with_recent(timeout_secs, &recent)
}

/// Fetch the latest models.dev catalog and write the extracted rates atomically to the local cache.
#[cfg(unix)]
pub fn refresh_rates_cache(timeout_secs: u64) -> Result<Value> {
    let default_db = PathBuf::from(crate::cli::database_path());
    refresh_rates_cache_for_db(timeout_secs, Some(&default_db))
}

#[cfg(unix)]
fn refresh_due(cache: &Path, stamp: &Path, now: SystemTime) -> bool {
    for path in [stamp, cache] {
        if let Ok(modified) = fs::metadata(path).and_then(|meta| meta.modified()) {
            if now.duration_since(modified).unwrap_or(Duration::ZERO) < AUTO_REFRESH_COOLDOWN {
                return false;
            }
        }
    }
    true
}

/// Best-effort cache refresh when `trail sync` indexes an unpriced model.
/// Runs at most once per 6 hours with a 3-second timeout and fails silently when offline.
// spec[impl fuel.price.catalog]
#[cfg(unix)]
pub(crate) fn maybe_auto_refresh_rates(models: impl FnOnce() -> Option<Vec<(String, String)>>) {
    if cfg!(test) || cache_disabled() || std::env::var_os("VAPOR_TRAIL_OFFLINE").is_some_and(|v| v == "1") {
        return;
    }
    let cache_path = rates_cache_path();
    let stamp_path = cache_path.with_extension("last-attempt");
    // Finding unpriced models can read every call. Another sync can refresh while we look.
    if !refresh_due(&cache_path, &stamp_path, SystemTime::now()) {
        return;
    }
    let Some(recent_models) = models() else { return };
    if !refresh_due(&cache_path, &stamp_path, SystemTime::now()) {
        return;
    }
    if let Some(parent) = stamp_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&stamp_path, b"");
    let _ = refresh_rates_cache_with_recent(3, &recent_models);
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

/// One receipt uses the bundled book plus just the model entries that
/// overrode it or supplied missing rates. Repeated calls and their order do
/// not affect the identifier. Keep amounts and rate selection in one pass.
/// spec[impl fuel.price.basis]
#[derive(Default)]
pub(crate) struct PriceBasis {
    overrides: BTreeMap<(String, String), &'static Map<String, Value>>,
}

impl PriceBasis {
    pub(crate) fn label(&self) -> String {
        if self.overrides.is_empty() {
            return BASIS.into();
        }
        let mut entries = serde_json::to_value(self.overrides.iter().collect::<Vec<_>>()).expect("rate entries");
        entries.sort_all_objects();
        let encoded = serde_json::to_vec(&entries).expect("rate entries");
        format!("{BASIS}+sha256:{:x}", Sha256::digest(encoded))
    }

    pub(crate) fn include(&mut self, other: &Self) {
        self.overrides.extend(other.overrides.clone());
    }

    fn price<T: TryFrom<i128>>(&mut self, row: &Map<String, Value>) -> Option<T> {
        let provider = row.get("provider")?.as_str()?;
        let model = row.get("model")?.as_str()?;
        let base = reference_rates(Some(provider), Some(model))?;
        let cost = T::try_from(at_rates(row, base)?).ok()?;
        if lookup_in_providers(catalog(), provider, model) != Some(base) {
            self.overrides.insert((provider.into(), model.into()), base);
        }
        Some(cost)
    }

    pub(crate) fn report_price(&mut self, row: &Map<String, Value>) -> Option<i128> {
        self.price(row)
    }

    pub(crate) fn price_call(&mut self, row: &Map<String, Value>) -> Option<i64> {
        self.price(row)
    }
}

/// Integer microfuel for one request, or `None` for incomplete evidence.
///
/// Count mutually exclusive tokens only. A reference price uses standard service,
/// independently of the account's private plan, priority mode, or actual invoice.
pub(crate) fn report_price(row: &Map<String, Value>) -> Option<i128> {
    let base = reference_rates(row.get("provider")?.as_str(), row.get("model")?.as_str())?;
    at_rates(row, base)
}

fn at_rates(row: &Map<String, Value>, base: &Map<String, Value>) -> Option<i128> {
    let provider = row.get("provider").and_then(Value::as_str);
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
    // Both catalog shapes use the same context boundary. xAI includes
    // the boundary itself, and the other providers switch above it.
    let crossed = |boundary| context > boundary || (provider == Some("xai") && context == boundary);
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
        if !is_context {
            continue;
        }
        let boundary = i128::from(threshold?.get("size")?.as_i64()?);
        if crossed(boundary) {
            if matches!(method, Some("total_delta" | "receipt_total")) {
                return None;
            }
            if let Some(entries) = tier.as_object() {
                rates.extend(entries.clone());
            }
        }
    }
    let has_tiers = base.get("tiers").is_some_and(py::truthy);
    if !has_tiers && crossed(200_000) {
        let over = base.get("context_over_200k");
        if py::truthy_opt(over) && matches!(method, Some("total_delta" | "receipt_total")) {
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

#[derive(serde::Deserialize, serde::Serialize)]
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

// spec[ref fuel.price.basis]
// Each report names its own basis even when the batch mixes bundled
// rates with prices from the local cache.
fn quote(counts: Counts) -> Result<Value> {
    if !crate::index::known_provider(&counts.provider)
        || !valid_receipt_model(&counts.model)
        || counts.cache_write_1h.unwrap_or(0) > counts.cache_write
    {
        return value("Invalid helper usage report");
    }
    let nonzero = counts.input != 0 || counts.cache_read != 0 || counts.cache_write != 0 || counts.output != 0;
    let mut row = serde_json::to_value(counts)?;
    // A provider envelope can aggregate more than one request in a turn.
    // The ordinary meter also withholds a price if totals cross a tier.
    row["method"] = Value::from("total_delta");
    let mut basis = PriceBasis::default();
    let amount = nonzero.then(|| basis.price_call(row.as_object().unwrap())).flatten();
    Ok(match amount {
        Some(microfuel) => serde_json::json!({"microfuel":microfuel,"basis":basis.label()}),
        None => serde_json::json!({"microfuel":null,"reason":if nonzero {"unpriced_call"}else{"no_usage"}}),
    })
}

/// Price one helper envelope's normalized text-token counts. The companion
/// computes a quote only. A host settles a run from the process it started.
pub fn helper_receipt(input: impl std::io::Read, mut out: impl std::io::Write) -> Result<()> {
    use std::io::Read;
    let mut bytes = Vec::new();
    input.take(2049).read_to_end(&mut bytes)?;
    if bytes.len() > 2048 {
        return value("Helper receipt exceeds 2 KiB");
    }
    let counts = serde_json::from_slice(&bytes).map_err(|_| Error::Value("Invalid helper usage report".into()))?;
    let receipt = quote(counts)?;
    serde_json::to_writer(&mut out, &receipt)?;
    writeln!(out)?;
    Ok(())
}

/// One chart can ask for five token rates and a context check for each
/// of 32 models. Validate the last report before writing the first receipt.
pub(crate) fn helper_receipts(input: impl std::io::Read, mut out: impl std::io::Write) -> Result<()> {
    use serde::de::{value::MapAccessDeserializer, Deserialize, Deserializer, MapAccess, Visitor};
    use std::io::Read;

    // Derived structs also accept positional arrays. Require a map here
    // and let Counts reject duplicate, missing, or unknown fields.
    struct Report(Counts);
    impl<'de> Deserialize<'de> for Report {
        fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
            struct Object;
            impl<'de> Visitor<'de> for Object {
                type Value = Report;

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a helper usage object")
                }

                fn visit_map<M: MapAccess<'de>>(self, map: M) -> std::result::Result<Report, M::Error> {
                    Counts::deserialize(MapAccessDeserializer::new(map)).map(Report)
                }
            }
            de.deserialize_map(Object)
        }
    }

    let mut bytes = Vec::new();
    input.take(65_537).read_to_end(&mut bytes)?;
    if bytes.len() > 65_536 {
        return value("Helper receipt batch exceeds 64 KiB");
    }
    let rows: Vec<Report> = serde_json::from_slice(&bytes).map_err(|_| Error::Value("Invalid helper usage batch".into()))?;
    if !(1..=192).contains(&rows.len()) {
        return value("Send 1 to 192 helper usage reports");
    }
    let receipts = rows.into_iter().map(|Report(counts)| quote(counts)).collect::<Result<Vec<_>>>()?;
    serde_json::to_writer(&mut out, &receipts)?;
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

    #[cfg(unix)]
    #[test]
    fn both_a_recent_catalog_and_a_failed_attempt_defer_refresh() {
        let dir = crate::index::tests::Scratch::new();
        let cache = dir.0.join("rates.json");
        let stamp = cache.with_extension("last-attempt");
        assert!(refresh_due(&cache, &stamp, SystemTime::now()));
        for file in [&cache, &stamp] {
            fs::write(file, b"").unwrap();
            let modified = fs::metadata(file).unwrap().modified().unwrap();
            assert!(!refresh_due(&cache, &stamp, modified - Duration::from_secs(1)));
            let next = modified + AUTO_REFRESH_COOLDOWN;
            assert!(!refresh_due(&cache, &stamp, next - Duration::from_nanos(1)));
            assert!(refresh_due(&cache, &stamp, next));
            fs::remove_file(file).unwrap();
        }
    }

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
    fn bundled_rates_preserve_the_generated_line_endings() {
        assert!(RATES_JSON.ends_with('\n'));
        assert!(!RATES_JSON.contains('\r'));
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
    fn grok_legacy_context_rate_starts_at_the_same_cached_input_boundary() {
        let mut rates = reference_rates(Some("xai"), Some("grok-4.7")).unwrap().clone();
        assert!(rates.remove("tiers").is_some());
        assert!(rates.contains_key("context_over_200k"));
        let mut r = row(json!({"provider":"xai","model":"grok-4.7","input":199_990,"cache_read":10,
            "cache_write":0,"output":2,"method":"receipt"}));
        assert_eq!(at_rates(&r, &rates), Some(79_999_400));
        for method in ["receipt_total", "total_delta"] {
            r.insert("method".to_owned(), json!(method));
            assert_eq!(at_rates(&r, &rates), None);
        }
        r.insert("input".to_owned(), json!(199_989));
        assert_eq!(at_rates(&r, &rates), Some(39_999_500));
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

    #[test]
    fn google_effort_suffixes_strip_to_base_model() {
        let base_hydrogen = reference_rates(Some("google"), Some("gemini-4-hydrogen")).expect("gemini-4-hydrogen");
        for suffix in [
            "-minimal",
            "-low",
            "-medium",
            "-high",
            "-xhigh",
            "-tiered-minimal",
            "-tiered-low",
            "-tiered-medium",
            "-tiered-high",
            "-tiered-xhigh",
        ] {
            let suffixed = format!("gemini-4-hydrogen{suffix}");
            assert_eq!(reference_rates(Some("google"), Some(&suffixed)), Some(base_hydrogen), "{suffixed}");
        }
        let base_neon = reference_rates(Some("google"), Some("gemini-4-neon")).expect("gemini-4-neon");
        assert_eq!(reference_rates(Some("google"), Some("gemini-4-neon-medium")), Some(base_neon));
        assert_eq!(reference_rates(Some("google"), Some("gemini-4-neon-high")), Some(base_neon));
        assert_eq!(reference_rates(Some("google"), Some("gemini-4-neon-xhigh")), Some(base_neon));
        let base_carbon = reference_rates(Some("google"), Some("gemini-4-carbon")).expect("gemini-4-carbon");
        assert_eq!(reference_rates(Some("google"), Some("gemini-4-carbon-medium")), Some(base_carbon));
        assert_eq!(reference_rates(Some("google"), Some("gemini-4-carbon-high")), Some(base_carbon));
        // Unknown suffix or non-google provider must not strip.
        assert!(reference_rates(Some("google"), Some("gemini-4-hydrogen-ultra")).is_none());
        assert!(reference_rates(Some("google"), Some("gemini-4-hydrogen-tiered-ultra")).is_none());
        assert!(reference_rates(Some("openai"), Some("gpt-6.3-astra-high")).is_none());
        assert!(reference_rates(Some("anthropic"), Some("claude-fable-5-2-low")).is_none());
    }

    #[test]
    fn cache_overlay_fills_missing_and_prefers_newer_snapshot() {
        let bundled: Map<String, Value> = serde_json::from_value(json!({
            "openai": {
                "gpt-6.3-astra": {"input": 8, "output": 40}
            },
            "google": {}
        }))
        .unwrap();
        let newer = RatesSnapshot {
            date: "2026-12-20".into(),
            providers: serde_json::from_value(json!({
                "openai": {
                    "gpt-6.3-astra": {"input": 7, "output": 35},
                    "gpt-7": {"input": 10, "output": 50}
                },
                "google": {
                    "gemini-5-helium": {"input": 2, "output": 12}
                }
            }))
            .unwrap(),
        };
        // Newer snapshot overrides bundled price and adds new models (with effort-suffix stripping).
        assert_eq!(
            resolve_rates("2026-12-13", &bundled, Some(&newer), "openai", "gpt-6.3-astra")
                .and_then(|m| m.get("input"))
                .and_then(Value::as_i64),
            Some(7)
        );
        assert_eq!(
            resolve_rates("2026-12-13", &bundled, Some(&newer), "openai", "gpt-7")
                .and_then(|m| m.get("output"))
                .and_then(Value::as_i64),
            Some(50)
        );
        assert_eq!(
            resolve_rates("2026-12-13", &bundled, Some(&newer), "google", "gemini-5-helium-high")
                .and_then(|m| m.get("input"))
                .and_then(Value::as_i64),
            Some(2)
        );
        // Older snapshot defers to bundled price for existing models, still fills missing models.
        let older = RatesSnapshot {
            date: "2026-12-10".into(),
            providers: newer.providers.clone(),
        };
        assert_eq!(
            resolve_rates("2026-12-13", &bundled, Some(&older), "openai", "gpt-6.3-astra")
                .and_then(|m| m.get("input"))
                .and_then(Value::as_i64),
            Some(8)
        );
        assert_eq!(
            resolve_rates("2026-12-13", &bundled, Some(&older), "openai", "gpt-7")
                .and_then(|m| m.get("output"))
                .and_then(Value::as_i64),
            Some(50)
        );
    }

    #[test]
    fn extract_rates_json_filters_text_models_and_sorts_keys() {
        let raw = serde_json::to_vec(&json!({
            "anthropic": {"models": {"claude-z": {"cost": {"input": 3, "output": 15}, "modalities": {"output": ["text"]}}}},
            "google": {"models": {"imagen": {"cost": {"input": 1, "output": 2}, "modalities": {"output": ["image"]}}}},
            "openai": {"models": {"gpt-6.3-astra": {"cost": {"input": 8, "output": 40}, "modalities": {"output": ["text"]}}}}
        }))
        .unwrap();
        let (text, digest, count) = extract_rates_json(&raw, "2026-12-13").unwrap();
        assert_eq!(count, 2);
        assert_eq!(digest.len(), 64);
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["date"], "2026-12-13");
        assert_eq!(parsed["providers"]["openai"]["gpt-6.3-astra"]["input"], 8);
        assert!(parsed["providers"]["google"]["imagen"].is_null());
    }

    // spec[verify fuel.price.quarantine+2]
    #[test]
    fn grok_refresh_preserves_recent_prices_and_refuses_spikes() {
        let recent = vec![("xai".to_owned(), "grok-4.7".to_owned())];
        let mut candidate = RatesSnapshot {
            date: "2027-01-02".into(),
            providers: catalog().clone(),
        };
        candidate.providers["xai"]["grok-4.7"]["input"] = json!(200);
        assert!(validate_rates_update(&candidate, catalog(), &recent).unwrap_err().contains("spike"));
        candidate.providers.remove("xai");
        assert!(validate_rates_update(&candidate, catalog(), &recent)
            .unwrap_err()
            .contains("removed recent model"));
        // A three-client cache can be read without dropping the bundled xAI table.
        assert!(resolve_rates(&BUNDLED.date, catalog(), Some(&candidate), "xai", "grok-4.7").is_some());
    }

    // spec[verify fuel.price.quarantine+2]
    #[test]
    fn quarantine_bounds_reject_zero_negative_spikes_and_removed_recent_models() {
        // Bundled reference catalog validates cleanly against itself with all bundled models active.
        let mut all_bundled_recent = Vec::new();
        for (provider, models) in &BUNDLED.providers {
            for model in models.as_object().unwrap().keys() {
                all_bundled_recent.push((provider.clone(), model.clone()));
            }
        }
        assert!(validate_rates_update(&BUNDLED, &BUNDLED.providers, &all_bundled_recent).is_ok());

        let baseline: Map<String, Value> = serde_json::from_value(json!({
            "anthropic": {
                "claude-sonnet-4-6": {
                    "input": 3,
                    "cache_read": 0.3,
                    "cache_write": 3.75,
                    "output": 15,
                    "tiers": [
                        {"tier": {"type": "context", "size": 200000}, "input": 6, "output": 22.5}
                    ]
                }
            },
            "google": {
                "gemini-4-hydrogen": {"input": 1.5, "output": 7.5},
                "gemini-embedding-001": {"input": 0.15, "output": 0}
            },
            "openai": {
                "gpt-6.3-astra": {"input": 8, "output": 40}
            }
        }))
        .unwrap();

        let snap = |providers: Value| RatesSnapshot {
            date: "2026-12-20".into(),
            providers: providers.as_object().unwrap().clone(),
        };

        // 99x increase/decrease and newly added positive-rate model pass, even when an unknown
        // newly released model (not in baseline) appears in recent_models.
        let valid = snap(json!({
            "anthropic": {
                "claude-sonnet-4-6": {
                    "input": 297,
                    "cache_read": 0.3,
                    "cache_write": 3.75,
                    "output": 0.1516,
                    "tiers": [
                        {"tier": {"type": "context", "size": 200000}, "input": 6, "output": 22.5}
                    ]
                }
            },
            "google": {
                "gemini-4-hydrogen": {"input": 1.5, "output": 7.5},
                "gemini-embedding-001": {"input": 0.15, "output": 0}
            },
            "openai": {
                "gpt-6.3-astra": {"input": 8, "output": 40},
                "gpt-7-nova": {"input": 10, "output": 50}
            }
        }));
        let recent = vec![
            ("anthropic".to_owned(), "claude-sonnet-4-6".to_owned()),
            ("anthropic".to_owned(), "claude-opus-99-unreleased".to_owned()),
        ];
        assert!(validate_rates_update(&valid, &baseline, &recent).is_ok());

        // Exact 100x spike on existing model is quarantined.
        let mut spike = valid.providers.clone();
        spike["anthropic"]["claude-sonnet-4-6"]["input"] = json!(300);
        let err = validate_rates_update(
            &RatesSnapshot {
                date: "2026-12-20".into(),
                providers: spike,
            },
            &baseline,
            &[],
        )
        .unwrap_err();
        assert!(err.contains(">=100x rate spike"), "{err}");

        // Exact 100x drop on existing model is quarantined.
        let mut drop_100x = valid.providers.clone();
        drop_100x["anthropic"]["claude-sonnet-4-6"]["output"] = json!(0.15);
        let err = validate_rates_update(
            &RatesSnapshot {
                date: "2026-12-20".into(),
                providers: drop_100x,
            },
            &baseline,
            &[],
        )
        .unwrap_err();
        assert!(err.contains(">=100x rate drop"), "{err}");

        // Tier >= 100x spike is quarantined.
        let mut tier_spike = valid.providers.clone();
        tier_spike["anthropic"]["claude-sonnet-4-6"]["tiers"][0]["input"] = json!(600);
        let err = validate_rates_update(
            &RatesSnapshot {
                date: "2026-12-20".into(),
                providers: tier_spike,
            },
            &baseline,
            &[],
        )
        .unwrap_err();
        assert!(err.contains(">=100x rate spike"), "{err}");

        // Zero rate introduced on an existing paid model is quarantined.
        let mut zero_existing = valid.providers.clone();
        zero_existing["openai"]["gpt-6.3-astra"]["input"] = json!(0);
        let err = validate_rates_update(
            &RatesSnapshot {
                date: "2026-12-20".into(),
                providers: zero_existing,
            },
            &baseline,
            &[],
        )
        .unwrap_err();
        assert!(err.contains("zero rate"), "{err}");

        // Zero rate on a newly added model is quarantined.
        let mut zero_new = valid.providers.clone();
        zero_new["openai"]["gpt-7-free"] = json!({"input": 0, "output": 10});
        let err = validate_rates_update(
            &RatesSnapshot {
                date: "2026-12-20".into(),
                providers: zero_new,
            },
            &baseline,
            &[],
        )
        .unwrap_err();
        assert!(err.contains("zero rate"), "{err}");

        // Negative rate anywhere is quarantined (and also rejected by parse_rates_snapshot).
        let mut neg = valid.providers.clone();
        neg["google"]["gemini-4-hydrogen"]["output"] = json!(-0.5);
        let neg_snap = RatesSnapshot {
            date: "2026-12-20".into(),
            providers: neg.clone(),
        };
        let err = validate_rates_update(&neg_snap, &baseline, &[]).unwrap_err();
        assert!(err.contains("negative rate"), "{err}");
        let neg_raw = serde_json::to_string(&json!({"date": "2026-12-20", "providers": neg})).unwrap();
        assert!(parse_rates_snapshot(&neg_raw).is_none());

        // Removing a model in recent use (including effort-suffixed Google model IDs) is quarantined.
        let mut removed = valid.providers.clone();
        removed["google"].as_object_mut().unwrap().remove("gemini-4-hydrogen");
        let err = validate_rates_update(
            &RatesSnapshot {
                date: "2026-12-20".into(),
                providers: removed,
            },
            &baseline,
            &[("google".to_owned(), "gemini-4-hydrogen-high".to_owned())],
        )
        .unwrap_err();
        assert!(err.contains("removed recent model"), "{err}");
    }
}
