// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Read-only advice from timestamped provider quota meters.

use crate::calibration as mix_model;
use crate::db;
use crate::error::{value, Result};
use crate::plans;
use crate::pricing::{catalog, reference_rates, report_fuel, report_price};
use crate::py::{self, median, object, round_to, sum_floats, Num};
use indexmap::{IndexMap, IndexSet};
use rusqlite::types::Value as Sql;
use rusqlite::{params_from_iter, Connection};
use serde_json::{Map, Value};
use std::collections::HashMap;

type Call = mix_model::PricedCall<i128>;

const DAY: f64 = 86400.0;
const HISTORY: i64 = 28 * 86400;

pub fn schema(db: &Connection) -> Result<()> {
    plans::schema(db)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS meters (
        provider TEXT NOT NULL, account TEXT NOT NULL, bucket TEXT NOT NULL,
        at INTEGER NOT NULL, reset INTEGER NOT NULL, used REAL NOT NULL,
        plan TEXT, PRIMARY KEY(account,provider,bucket,at))",
    )?;
    db.execute_batch("CREATE INDEX IF NOT EXISTS meters_recent ON meters(account,at)")?;
    Ok(())
}

/// Validate and store one meter reading. Values arrive as decoded JSON.
pub fn record(
    db: &Connection,
    account: &Value,
    provider: &str,
    bucket: &Value,
    used: &Value,
    reset: &Value,
    at: &Value,
    plan: Option<&Value>,
) -> Result<()> {
    let account_ok = account.as_str().is_some_and(crate::index::safe_account);
    let bucket_ok = bucket.as_str().is_some_and(|b| (1..=160).contains(&b.chars().count()));
    let used_f = used.as_f64().filter(|_| py::is_number(used));
    let at_i = at.as_i64().filter(|_| py::is_int(at));
    let reset_i = reset.as_i64().filter(|_| py::is_int(reset));
    let plan = plan.filter(|p| !p.is_null());
    let plan_ok = plan.is_none_or(|p| p.as_str().is_some_and(|s| s.chars().count() <= 128));
    let valid = account_ok
        && bucket_ok
        && used_f.is_some_and(|u| (0.0..=100.0).contains(&u))
        && matches!((at_i, reset_i), (Some(a), Some(r)) if 0 < a && a < r)
        && plan_ok;
    if !valid {
        return value("meter needs an account, bucket, 0–100% usage, and a future reset at observation time");
    }
    let values = [db::bind(account), db::text(provider), db::bind(bucket), Sql::Integer(at_i.unwrap())];
    let mut all = values.to_vec();
    all.push(Sql::Integer(reset_i.unwrap()));
    all.push(db::bind(used));
    all.push(db::bind_opt(plan));
    db.execute(
        "INSERT OR IGNORE INTO meters(account,provider,bucket,at,reset,used,plan)
                      VALUES(?,?,?,?,?,?,?)",
        params_from_iter(all.iter()),
    )?;
    let existing = db::first(
        db,
        "SELECT reset,used,plan FROM meters
                             WHERE account=? AND provider=? AND bucket=? AND at=?",
        params_from_iter(values.iter()),
    )?
    .unwrap_or_default();
    let same = existing.get("reset").and_then(Value::as_i64) == reset_i
        && existing.get("used").and_then(Value::as_f64) == used_f
        && existing.get("plan").cloned().unwrap_or(Value::Null) == plan.cloned().unwrap_or(Value::Null);
    if !same {
        return value("different observations have the same meter timestamp");
    }
    Ok(())
}

/// `quantile(values, probability)` with linear interpolation.
pub fn quantile(values: &[f64], probability: f64) -> f64 {
    let mut ordered = values.to_vec();
    ordered.sort_by(f64::total_cmp);
    let index = (ordered.len() - 1) as f64 * probability;
    let lower = index as usize;
    ordered[lower] + (index - lower as f64) * (ordered[index.ceil() as usize] - ordered[lower])
}

#[derive(Clone)]
struct Reading {
    row: Map<String, Value>,
    at: f64,
    used: f64,
}

impl Reading {
    fn get(&self, k: &str) -> &Value {
        self.row.get(k).unwrap_or(&Value::Null)
    }
}

/// delta, elapsed, spent fuel, missing prices, left, right.
type SampleRow = (f64, f64, f64, usize, f64, f64);

/// Non-overlapping complete spans; include flat readings until the meter moves.
fn interval_samples(readings: &[&Reading], calls: &[Call]) -> Vec<SampleRow> {
    let mut out = Vec::new();
    let mut first: Option<&Reading> = None;
    let mut cursor = 0;
    let mut accumulated: i128 = 0;
    let mut missing = 0usize;
    for current in readings {
        while cursor < calls.len() && calls[cursor].at <= current.at {
            match calls[cursor].price {
                None => missing += 1,
                Some(p) => accumulated += p,
            }
            cursor += 1;
        }
        if let Some(f) = first {
            let elapsed = current.at - f.at;
            let delta = current.used - f.used;
            let boundary =
                !py::eq(current.get("reset"), f.get("reset")) || current.get("plan") != f.get("plan") || delta < 0.0 || elapsed > DAY;
            if !boundary && delta < 2.0 {
                continue;
            }
            if !boundary {
                out.push((delta, elapsed, report_fuel(accumulated), missing, f.at, current.at));
            }
        }
        first = Some(current);
        accumulated = 0;
        missing = 0;
    }
    out
}

struct Validation {
    spans: usize,
    held_out: usize,
    mae: Option<f64>,
    coverage: Option<f64>,
}

fn calibration(samples: &[SampleRow]) -> (Vec<f64>, Validation) {
    let points: Vec<(f64, f64, f64)> = samples.iter().filter(|s| s.2 > 0.0 && s.3 == 0).map(|s| (s.0, s.1, s.2)).collect();
    let ratios: Vec<f64> = points.iter().map(|(d, _, spent)| d / spent).collect();
    // Evaluate each prediction using only prior observations, at its original time.
    let mut errors = Vec::new();
    let mut covered = 0usize;
    for i in 3..points.len() {
        let (delta, _, spent) = points[i];
        let prior = &ratios[i.saturating_sub(30)..i];
        let predicted = median(prior) * spent;
        errors.push((predicted - delta).abs());
        if quantile(prior, 0.1) * spent - 1.0 <= delta && delta <= quantile(prior, 0.9) * spent + 1.0 {
            covered += 1;
        }
    }
    let n = errors.len();
    let validation = Validation {
        spans: points.len(),
        held_out: n,
        mae: (n > 0).then(|| round_to(sum_floats(errors.iter().copied()).as_f64() / n as f64, 3)),
        coverage: (n > 0).then(|| round_to(covered as f64 / n as f64, 3)),
    };
    (ratios[ratios.len().saturating_sub(30)..].to_vec(), validation)
}

/// Intersect sorted observation spans with the union of measured account-bound exchange clocks.
fn active_durations(spans: &[(f64, f64, f64)], exchanges: &[[f64; 2]]) -> Vec<f64> {
    let mut sorted = exchanges.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut merged: Vec<[f64; 2]> = Vec::new();
    for [start, end] in sorted {
        if end <= start {
            continue;
        }
        match merged.last_mut() {
            Some(last) if start <= last[1] => last[1] = last[1].max(end),
            _ => merged.push([start, end]),
        }
    }
    let mut i = 0;
    let mut rates = Vec::new();
    for (left, right, delta) in spans {
        while i < merged.len() && merged[i][1] <= *left {
            i += 1;
        }
        let mut j = i;
        let mut active = 0.0f64;
        while j < merged.len() && merged[j][0] < *right {
            active += right.min(merged[j][1]) - left.max(merged[j][0]);
            j += 1;
        }
        if active > 0.0 {
            rates.push(delta * 3600.0 / active);
        }
    }
    rates
}

fn opt_range(v: Option<[f64; 2]>) -> Value {
    match v {
        Some([a, b]) => Value::Array(vec![py::float_value(a), py::float_value(b)]),
        None => Value::Null,
    }
}

fn json_key(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        other => py::str_of(other),
    }
}

#[allow(clippy::too_many_arguments)]
fn bucket_report(
    readings: &[Reading],
    calls: &[Call],
    now: i64,
    requested: Option<f64>,
    model: Option<&str>,
    mix: Option<&[i64; 4]>,
    exchanges: &[[f64; 2]],
) -> Map<String, Value> {
    let last = &readings[readings.len() - 1];
    let mut applicable: Vec<&Reading> = Vec::new();
    for row in readings.iter().rev() {
        if row.get("plan") != last.get("plan") {
            break;
        }
        applicable.push(row);
    }
    applicable.reverse();
    let samples = interval_samples(&applicable, calls);
    let (ratios, validation) = calibration(&samples);
    let spans: Vec<(f64, f64, f64)> = samples.iter().filter(|s| s.3 == 0).map(|s| (s.4, s.5, s.0)).collect();
    let learned = if spans.is_empty() {
        IndexMap::new()
    } else {
        mix_model::learn_totals(&spans, calls)
    };
    let trend: Vec<f64> = samples.iter().filter(|s| s.1 > 0.0).map(|s| s.0 * 3600.0 / s.1).collect();
    let remaining = 100.0 - last.used;
    let hours = (!trend.is_empty()).then(|| remaining / median(&trend[trend.len().saturating_sub(12)..]));
    let now_f = now as f64;
    let reset = last.get("reset").as_f64().unwrap_or(0.0);
    let stale = now_f - last.at > 3600.0 || now_f >= reset;
    let mut fit = "unknown";
    let mut capacity: Option<[f64; 2]> = None;
    let unexplained = sum_floats(samples.iter().filter(|s| s.2 == 0.0 || s.3 != 0).map(|s| s.0));
    let total_delta = sum_floats(samples.iter().map(|s| s.0));
    let qualified =
        validation.held_out >= 3 && validation.coverage.unwrap_or(0.0) >= 0.6 && unexplained.as_f64() <= total_delta.as_f64() * 0.25;
    let bucket = last.get("bucket").as_str().unwrap_or_default().to_owned();
    let named = bucket.starts_with("group-");
    if !stale {
        if remaining <= 0.0 {
            fit = "no";
        }
        if ratios.len() >= 3 && !named {
            let cap = [
                round_to(0.0f64.max(remaining - 1.0) / quantile(&ratios, 0.9), 2),
                round_to((remaining + 1.0) / quantile(&ratios, 0.1), 2),
            ];
            capacity = Some(cap);
            if let Some(requested) = requested {
                if qualified {
                    fit = if requested <= cap[0] {
                        "yes"
                    } else if requested > cap[1] {
                        "no"
                    } else {
                        "unknown"
                    };
                    if remaining <= 0.0 {
                        fit = "no";
                    }
                }
            }
        }
    }
    // Name-scoped meters can apply to only one family on a mixed account.
    // Avoid offering a family-specific fit until the provider scope is known.
    let active_spans: Vec<(f64, f64, f64)> = samples.iter().filter(|s| s.2 != 0.0 && s.3 == 0).map(|s| (s.4, s.5, s.0)).collect();
    let rates_active = active_durations(&active_spans, exchanges);
    let mut active_range = None;
    if rates_active.len() >= 3 && !stale {
        let recent = &rates_active[rates_active.len().saturating_sub(12)..];
        active_range = Some([
            round_to(remaining / quantile(recent, 0.9), 2),
            round_to(remaining / quantile(recent, 0.1), 2),
        ]);
    }
    let mut estimate: Option<Num> = None;
    let model_key = model.map(|m| py::repr(&Value::String(m.to_owned())));
    if let (true, false, false, Some(mix), Some(k)) = (qualified, stale, named, mix, &model_key) {
        if let Some((_, fit_info)) = learned.get(k) {
            estimate = mix_model::predict(&fit_info.weights, mix);
            if let Some(e) = estimate {
                let e = e.as_f64();
                let error = 1.0 + fit_info.worst;
                fit = if e + error <= remaining {
                    "yes"
                } else if e - error > remaining {
                    "no"
                } else {
                    "unknown"
                };
                if remaining == 0.0 && mix.iter().copied().map(i128::from).sum::<i128>() != 0 {
                    fit = "no";
                }
            }
        }
    }
    let speeds: Vec<f64> = samples.iter().map(|s| s.0 * 3600.0 / s.1).collect();
    let mut clock_range = None;
    if !stale && speeds.len() >= 3 {
        let recent = &speeds[speeds.len().saturating_sub(12)..];
        clock_range = Some([
            round_to(remaining / quantile(recent, 0.9), 2),
            round_to(remaining / quantile(recent, 0.1), 2),
        ]);
    }
    let calibration_value = if named {
        Value::Object(Map::new())
    } else {
        let mut m = Map::new();
        for (_, (model, fit)) in &learned {
            m.insert(json_key(model), fit.to_value());
        }
        Value::Object(m)
    };
    let mut report = Map::new();
    report.insert("provider".into(), last.get("provider").clone());
    report.insert("bucket".into(), last.get("bucket").clone());
    report.insert("plan".into(), last.get("plan").clone());
    report.insert("observed_at".into(), last.get("at").clone());
    report.insert("resets_at".into(), last.get("reset").clone());
    report.insert("stale".into(), Value::Bool(stale));
    report.insert("used_percent".into(), last.get("used").clone());
    report.insert("token_mix_estimate_pp".into(), estimate.map(Num::to_value).unwrap_or(Value::Null));
    report.insert("model_calibration".into(), calibration_value);
    report.insert("clock_hours_range".into(), opt_range(clock_range));
    report.insert("account_bound_active_hours_range".into(), opt_range(active_range));
    report.insert("remaining_percent_at_observation".into(), py::float_value(remaining));
    report.insert("fuel_range_at_observation".into(), opt_range(capacity));
    report.insert("fit".into(), Value::String(fit.into()));
    let live = hours.filter(|_| !stale);
    report.insert(
        "hours_to_exhaustion_at_recent_clock_pace".into(),
        live.map(|h| py::float_value(round_to(h, 2))).unwrap_or(Value::Null),
    );
    report.insert(
        "reset_before_exhaustion_at_recent_pace".into(),
        live.map(|h| Value::Bool(last.at + 3600.0 * h >= reset)).unwrap_or(Value::Null),
    );
    report.insert("unattributed_movement_pp".into(), unexplained.to_value());
    report.insert(
        "validation".into(),
        object([
            ("spans", Value::from(validation.spans)),
            ("held_out", Value::from(validation.held_out)),
            ("mean_absolute_error_pp", validation.mae.map(py::float_value).unwrap_or(Value::Null)),
            ("interval_coverage", validation.coverage.map(py::float_value).unwrap_or(Value::Null)),
        ]),
    );
    report
}

pub fn meter_sources(db: &Connection) -> Result<String> {
    let fields = "provider,account,bucket,at,reset,used,plan";
    let mut sources = format!("SELECT {fields}, 1 AS live FROM meters");
    let view: Option<i64> = db
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='view' AND name='trail_native_meters'",
            [],
            |r| r.get(0),
        )
        .ok();
    if view.is_some() {
        sources.push_str(&format!(" UNION ALL SELECT {fields}, 0 AS live FROM trail_native_meters"));
    }
    Ok(sources)
}

pub fn accounts(db: &Connection) -> Result<Value> {
    let rows = db::maps(
        db,
        &format!(
            "SELECT account,provider,bucket,plan,min(at) AS first_seen,max(at) AS last_seen,count(*) AS observations FROM ({}) GROUP BY account,provider,bucket,plan ORDER BY last_seen DESC",
            meter_sources(db)?
        ),
        [],
    )?;
    Ok(object([("meters", Value::Array(rows.into_iter().map(Value::Object).collect()))]))
}

/// A number used as a dictionary key: Python treats 5 and 5.0 as the same key.
fn num_key(v: &Value) -> u64 {
    v.as_f64().unwrap_or(f64::NAN).to_bits()
}

type GroupKey = (String, String);

#[allow(clippy::too_many_arguments)]
pub fn forecast(
    db: &Connection,
    account: &str,
    requested: Option<f64>,
    as_of: Option<i64>,
    bucket: Option<&str>,
    model: Option<&str>,
    mix: Option<[i64; 4]>,
) -> Result<Value> {
    let now = as_of.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    });
    let sources = meter_sources(db)?;
    let confirmations = plans::effective(db, &sources, account, now)?;
    let mut moments: IndexMap<(String, String, u64), Map<String, Value>> = IndexMap::new();
    let mut conflicts: IndexSet<(String, String, u64)> = IndexSet::new();
    let mut latest: IndexMap<GroupKey, Value> = IndexMap::new();
    let mut conflict_at: HashMap<GroupKey, f64> = HashMap::new();
    let mut dated_plans: HashMap<String, IndexMap<u64, (Value, IndexSet<String>)>> = HashMap::new();
    let rows = db::maps(
        db,
        &format!("SELECT * FROM ({sources}) WHERE account=? AND at BETWEEN ? AND ? ORDER BY at,live"),
        params_from_iter([db::text(account), Sql::Integer(now - HISTORY), Sql::Integer(now)]),
    )?;
    for row in rows {
        let provider = row["provider"].as_str().unwrap_or_default().to_owned();
        let at = row["at"].as_f64().unwrap_or(0.0);
        if let Some(c) = confirmations.get(&provider) {
            if at < c["at"].as_f64().unwrap_or(0.0) {
                continue;
            }
        }
        if let Some(plan) = row["plan"].as_str().filter(|p| !p.is_empty()) {
            dated_plans
                .entry(provider.clone())
                .or_default()
                .entry(num_key(&row["at"]))
                .or_insert_with(|| (row["at"].clone(), IndexSet::new()))
                .1
                .insert(plan.to_owned());
        }
        let bucket_name = py::str_of(&row["bucket"]);
        let k = (provider.clone(), bucket_name.clone(), num_key(&row["at"]));
        if let Some(previous) = moments.get(&k) {
            let plan_conflict = py::truthy(&previous["plan"]) && py::truthy(&row["plan"]) && previous["plan"] != row["plan"];
            if plan_conflict || !py::eq(&previous["used"], &row["used"]) || !py::eq(&previous["reset"], &row["reset"]) {
                conflicts.insert(k.clone());
                conflict_at.insert((provider.clone(), bucket_name.clone()), at);
            }
        }
        let replace = match moments.get(&k) {
            None => true,
            Some(previous) => py::truthy(&row["plan"]) || !py::truthy(&previous["plan"]),
        };
        if replace {
            moments.insert(k, row.clone());
        }
        latest.insert((provider, bucket_name), row["at"].clone());
    }
    let mut groups: IndexMap<GroupKey, Vec<Reading>> = IndexMap::new();
    for ((provider, bucket_name, _), row) in &moments {
        let at = row["at"].as_f64().unwrap_or(0.0);
        let gk = (provider.clone(), bucket_name.clone());
        if at > conflict_at.get(&gk).copied().unwrap_or(-1.0) {
            let used = row["used"].as_f64().unwrap_or(0.0);
            groups.entry(gk).or_default().push(Reading {
                row: row.clone(),
                at,
                used,
            });
        }
    }
    let mut calls: HashMap<String, Vec<Call>> = HashMap::new();
    let mut active: HashMap<String, Vec<[f64; 2]>> = HashMap::new();
    if !groups.is_empty() {
        let target = "WITH owned_sources AS (
              SELECT src FROM sources WHERE account=?
              UNION SELECT s.src FROM billing_windows w JOIN sources s ON s.sid=w.session
                   WHERE w.account=? AND w.end>=? AND w.start<=?
            ) SELECT u.* FROM trail_usage u WHERE u.exchange_id IN
              (SELECT id FROM exchanges WHERE src IN (SELECT src FROM owned_sources))
              AND u.account=? AND u.timestamp BETWEEN ? AND ? ORDER BY u.timestamp";
        let start = Sql::Integer(now - HISTORY);
        let end = Sql::Integer(now);
        let usage = db::maps(
            db,
            target,
            params_from_iter([
                db::text(account),
                db::text(account),
                start.clone(),
                end.clone(),
                db::text(account),
                start,
                end,
            ]),
        )?;
        let mut bounds: IndexMap<(String, String), [f64; 2]> = IndexMap::new();
        for row in usage {
            let provider = py::str_of(&row["provider"]);
            let at = row["timestamp"].as_f64().unwrap_or(0.0);
            let k = (provider.clone(), py::str_of(&row["exchange_id"]));
            bounds.entry(k).and_modify(|b| b[1] = at).or_insert([at, at]);
            let tokens = mix_model::TOKEN_FIELDS.map(|f| row.get(f).cloned().unwrap_or(Value::Null));
            calls.entry(provider).or_default().push(Call {
                at,
                price: report_price(&row),
                model: row["model"].clone(),
                tokens,
            });
        }
        // Clamp to the first and last verified receipt on this payer. A resumed thread can change payer.
        for ((provider, _), b) in bounds {
            active.entry(provider).or_default().push(b);
        }
    }
    let empty_calls = Vec::new();
    let empty_active = Vec::new();
    let mut reports: Vec<Map<String, Value>> = groups
        .iter()
        .map(|((provider, _), rows)| {
            bucket_report(
                rows,
                calls.get(provider).unwrap_or(&empty_calls),
                now,
                requested,
                model,
                mix.as_ref(),
                active.get(provider).unwrap_or(&empty_active),
            )
        })
        .collect();
    for ((provider, name), at) in &latest {
        if conflicts.contains(&(provider.clone(), name.clone(), num_key(at))) {
            let mut entry = Map::new();
            entry.insert("provider".into(), Value::String(provider.clone()));
            entry.insert("bucket".into(), Value::String(name.clone()));
            entry.insert("observed_at".into(), at.clone());
            entry.insert("plan".into(), Value::Null);
            entry.insert("used_percent".into(), Value::Null);
            entry.insert("resets_at".into(), Value::Null);
            entry.insert("fit".into(), Value::String("unknown".into()));
            entry.insert("conflicting_latest".into(), Value::Bool(true));
            entry.insert("stale".into(), Value::Bool(now as f64 - at.as_f64().unwrap_or(0.0) > 3600.0));
            reports.push(entry);
        }
    }
    // A verified plan change can retire meters. Otherwise a missing refresh stays unknown.
    for entry in &mut reports {
        let provider = entry["provider"].as_str().unwrap_or_default().to_owned();
        let current: IndexSet<String> = dated_plans
            .get(&provider)
            .and_then(|observed| {
                observed
                    .values()
                    .max_by(|a, b| a.0.as_f64().unwrap_or(0.0).total_cmp(&b.0.as_f64().unwrap_or(0.0)))
                    .map(|(_, plans)| plans.clone())
            })
            .unwrap_or_default();
        let ambiguous = current.len() > 1;
        entry.insert("conflicting_plan".into(), Value::Bool(ambiguous));
        if ambiguous {
            entry.insert("fit".into(), Value::String("unknown".into()));
            for k in [
                "hours_to_exhaustion_at_recent_clock_pace",
                "reset_before_exhaustion_at_recent_pace",
                "account_bound_active_hours_range",
                "clock_hours_range",
                "fuel_range_at_observation",
                "token_mix_estimate_pp",
            ] {
                entry.insert(k.into(), Value::Null);
            }
        }
        let plan = entry.get("plan").and_then(Value::as_str).filter(|p| !p.is_empty());
        let historical = plan.is_some_and(|p| !current.is_empty() && !ambiguous && !current.contains(p));
        entry.insert("historical_plan".into(), Value::Bool(historical));
    }
    if let Some(b) = bucket {
        reports.retain(|entry| entry["bucket"].as_str() == Some(b));
    }
    let anthropic = catalog().get("anthropic").and_then(Value::as_object);
    for entry in &mut reports {
        entry.insert("model_scope".into(), Value::String("shared".into()));
        let name = entry["bucket"].as_str().unwrap_or_default().to_owned();
        if !name.starts_with("group-") {
            continue;
        }
        let mut scope = "unknown";
        if entry["provider"].as_str() == Some("anthropic")
            && name == "group-fable-weekly"
            && model.is_some_and(|m| anthropic.is_some_and(|a| a.contains_key(m)))
        {
            let m = model.unwrap();
            if m.starts_with("claude-fable-") {
                scope = "applicable";
            } else if m.starts_with("claude-opus-") || m.starts_with("claude-sonnet-") || m.starts_with("claude-haiku-") {
                scope = "inapplicable";
            }
        }
        entry.insert("model_scope".into(), Value::String(scope.into()));
        if scope == "unknown" && bucket.is_none() {
            entry.insert("fit".into(), Value::String("unknown".into()));
        }
    }
    let fits: Vec<&str> = reports
        .iter()
        .filter(|r| !py::truthy_opt(r.get("historical_plan")) && r["model_scope"].as_str() != Some("inapplicable"))
        .map(|r| r["fit"].as_str().unwrap_or("unknown"))
        .collect();
    let fit = if fits.contains(&"no") {
        "no"
    } else if !fits.is_empty() && fits.iter().all(|f| *f == "yes") {
        "yes"
    } else {
        "unknown"
    };
    let mut providers: Vec<String> = Vec::new();
    for r in &reports {
        if !py::truthy_opt(r.get("historical_plan")) {
            let p = py::str_of(&r["provider"]);
            if !providers.contains(&p) {
                providers.push(p);
            }
        }
    }
    let has_price = model.is_some_and(|m| !m.is_empty())
        && providers.len() == 1
        && reference_rates(Some(&providers[0]), model).is_some_and(|r| !r.is_empty());
    let references = plans::references(&mut reports, &confirmations, now, model);
    let mut result = Map::new();
    result.insert("account".into(), Value::String(account.into()));
    result.insert("as_of".into(), Value::from(now));
    result.insert("plan_confirmations".into(), Value::Object(confirmations));
    result.extend(references);
    result.insert("conflicting_observations".into(), Value::from(conflicts.len()));
    result.insert("requested_fuel".into(), requested.map(py::float_value).unwrap_or(Value::Null));
    result.insert("has_reference_price".into(), Value::Bool(has_price));
    result.insert("fit".into(), Value::String(fit.into()));
    result.insert("buckets".into(), Value::Array(reports.into_iter().map(Value::Object).collect()));
    result.insert(
        "scope".into(),
        Value::String("observed buckets, prior workload mix, account-bound calls".into()),
    );
    Ok(Value::Object(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_intervals_count_every_priced_call() {
        let readings: Vec<_> = (0..=3)
            .map(|i| Reading {
                row: Map::new(),
                at: f64::from(i),
                used: f64::from(i) * 5.0,
            })
            .collect();
        let calls: Vec<_> = (0..9)
            .map(|i| Call {
                at: f64::from(i + 1) / 3.0,
                price: Some(i128::from(i64::MAX / 2)),
                tokens: std::array::from_fn(|_| Value::Null),
                model: Value::Null,
            })
            .collect();
        let samples = interval_samples(&readings.iter().collect::<Vec<_>>(), &calls);
        assert_eq!(calibration(&samples).1.spans, 3);
        for row in samples {
            assert_eq!(row.2, crate::pricing::report_fuel(3 * i128::from(i64::MAX / 2)));
        }
    }
}
