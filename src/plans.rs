// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Dated plan confirmations and published full-utilization reference scenarios.

use crate::db;
use crate::error::{value, Result};
use crate::parser;
use crate::pricing::benchmarks;
use crate::py::{self, object};
use rusqlite::types::Value as Sql;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde_json::{Map, Value};

pub fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS plan_confirmations (
        account TEXT NOT NULL, provider TEXT NOT NULL, at INTEGER NOT NULL,
        sku TEXT NOT NULL, observed_plan TEXT, PRIMARY KEY(account,provider,at))",
    )?;
    Ok(())
}

fn observed_plans(db: &Connection, sources: &str, account: &str, provider: &str, start: Sql, end: Sql) -> Result<Vec<Map<String, Value>>> {
    db::maps(
        db,
        &format!(
            "SELECT at,plan FROM ({sources}) WHERE account=? AND provider=? \
             AND at BETWEEN ? AND ? AND plan IS NOT NULL AND plan!='' GROUP BY at,plan ORDER BY at DESC"
        ),
        params_from_iter([db::text(account), db::text(provider), start, end]),
    )
}

/// Only these broad families can be refined into the dated benchmark SKU.
/// Other names stay available as raw meter observations.
fn benchmark_families(provider: &str, sku: &str) -> Option<&'static [&'static str]> {
    match (provider, sku) {
        ("openai", "ChatGPT Pro 200") => Some(&["pro", "chatgpt pro"]),
        ("anthropic", "Claude Ultra") => Some(&["ultra", "claude ultra"]),
        ("google", "Google AI Ultra 20x") => Some(&["ultra", "google ai ultra"]),
        _ => None,
    }
}

/// An approximation of Python's `str.casefold()`.
fn casefold(s: &str) -> String {
    s.to_lowercase().replace('ß', "ss")
}

pub fn confirm(db: &Connection, sources: &str, account: &str, provider: &str, sku: &str, at: i64) -> Result<()> {
    if !crate::index::safe_account(account)
        || at <= 0
        || sku.is_empty()
        || sku.chars().count() > 128
        || !sku.chars().all(py::is_printable)
        || py::strip(sku) != sku
    {
        return value("expected a payer alias, printable subscription SKU and positive effective timestamp");
    }
    let existing: Option<String> = db
        .query_row(
            "SELECT sku,observed_plan FROM plan_confirmations WHERE account=? AND provider=? AND at=?",
            params![account, provider, at],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(existing) = existing {
        if existing != sku {
            return value("different confirmed plans have the same effective timestamp");
        }
        return Ok(());
    }
    let rows = observed_plans(db, sources, account, provider, Sql::Integer(0), Sql::Integer(at))?;
    let anchor = rows.first().and_then(|r| r.get("plan")).cloned().unwrap_or(Value::Null);
    if let Some(first) = rows.first() {
        for row in &rows[1..] {
            if !py::eq(&row["at"], &first["at"]) {
                break;
            }
            if !py::eq(&row["plan"], &anchor) {
                return value("conflicting provider plan observations at confirmation");
            }
        }
    }
    let anchor = anchor.as_str().map(str::to_owned);
    let study = benchmarks();
    let known: Vec<String> = study["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["provider"].as_str() == Some(provider))
        .filter_map(|r| r["plan"].as_str().map(str::to_owned))
        .collect();
    if let Some(anchor) = &anchor {
        if known.contains(anchor) && sku != anchor {
            return value("confirmation conflicts with the exact provider-reported plan");
        }
    }
    if let (Some(families), Some(anchor)) = (benchmark_families(provider, sku), anchor.as_deref().filter(|a| !a.is_empty())) {
        let folded = casefold(anchor);
        if folded != casefold(sku) && !families.contains(&folded.as_str()) {
            return value("reported plan family does not match the benchmark SKU");
        }
    }
    db.execute(
        "INSERT INTO plan_confirmations VALUES(?,?,?,?,?)",
        params![account, provider, at, sku, anchor],
    )?;
    Ok(())
}

pub fn effective(db: &Connection, sources: &str, account: &str, now: i64) -> Result<Map<String, Value>> {
    let mut confirmations = Map::new();
    let providers: Vec<(String, Sql)> = db
        .prepare("SELECT provider,MAX(at) FROM plan_confirmations WHERE account=? AND at<=? GROUP BY provider")?
        .query_map(params![account, now], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (provider, at) in providers {
        let row = db::first(
            db,
            "SELECT sku,observed_plan FROM plan_confirmations WHERE account=? AND provider=? AND at=?",
            params_from_iter([db::text(account), db::text(&provider), at.clone()]),
        )?
        .unwrap_or_default();
        let sku = db::s(&row, "sku").unwrap_or_default().to_owned();
        let mut compatible: Vec<String> = vec![casefold(&sku)];
        if let Some(f) = benchmark_families(&provider, &sku) {
            compatible.extend(f.iter().map(|s| (*s).to_owned()));
        }
        if let Some(observed) = db::s(&row, "observed_plan").filter(|s| !s.is_empty()) {
            compatible.push(casefold(observed));
        }
        let changes = observed_plans(db, sources, account, &provider, at.clone(), Sql::Integer(now))?;
        let superseded = changes
            .iter()
            .any(|r| !compatible.contains(&casefold(db::s(r, "plan").unwrap_or_default())));
        let at_value = db::cell(rusqlite::types::ValueRef::from(&at));
        confirmations.insert(
            provider,
            object([
                ("sku", Value::String(sku)),
                ("at", at_value),
                (
                    "observed_plan_at_confirmation",
                    row.get("observed_plan").cloned().unwrap_or(Value::Null),
                ),
                ("status", Value::String(if superseded { "superseded" } else { "confirmed" }.into())),
            ]),
        );
    }
    Ok(confirmations)
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

pub fn references(
    reports: &mut [Map<String, Value>],
    confirmations: &Map<String, Value>,
    now: i64,
    model: Option<&str>,
) -> Map<String, Value> {
    let study = benchmarks();
    let observed_day = now.div_euclid(86400);
    let study_day = study["date"].as_str().and_then(parser::date_ordinal_days).unwrap_or(i64::MAX);
    let mut selected: Vec<Value> = Vec::new();
    let mut scenarios: Vec<Value> = Vec::new();
    for item in reports.iter_mut() {
        let provider = item["provider"].as_str().unwrap_or_default().to_owned();
        let confirmation = confirmations.get(&provider);
        let observed = item.get("plan").cloned().unwrap_or(Value::Null);
        let confirmed =
            confirmation.is_some_and(|c| c["status"].as_str() == Some("confirmed") && num(&item["observed_at"]) >= num(&c["at"]));
        let effective = if confirmed {
            confirmation.unwrap()["sku"].clone()
        } else {
            observed.clone()
        };
        item.insert("effective_plan".into(), effective.clone());
        let source = if confirmed {
            Value::String("owner_confirmed".into())
        } else if py::truthy(&observed) {
            Value::String("meter_observation".into())
        } else {
            Value::Null
        };
        item.insert("plan_source".into(), source);
        if study_day > observed_day
            || py::truthy_opt(item.get("historical_plan"))
            || py::truthy_opt(item.get("conflicting_latest"))
            || py::truthy_opt(item.get("conflicting_plan"))
        {
            continue;
        }
        for row in study["rows"].as_array().into_iter().flatten() {
            if row["provider"].as_str() != Some(provider.as_str())
                || !py::eq(&row["plan"], &effective)
                || model.is_some_and(|m| !m.is_empty() && row["model"].as_str() != Some(m))
            {
                continue;
            }
            if !selected.iter().any(|s| py::eq(s, row)) {
                selected.push(row.clone());
            }
            if item["bucket"].as_str() != Some("weekly") || py::truthy_opt(item.get("stale")) || row.get("weekly_share_cap").is_some() {
                continue;
            }
            let monthly = row["monthly_api_usd"]
                .as_i64()
                .map(|m| (m * 100 * 7) as f64)
                .unwrap_or_else(|| num(&row["monthly_api_usd"]) * 100.0 * 7.0);
            let full_week = monthly / (365.25 / 12.0);
            let remaining = num(&item["remaining_percent_at_observation"]);
            scenarios.push(object([
                ("provider", Value::String(provider.clone())),
                ("plan", row["plan"].clone()),
                ("model", row["model"].clone()),
                ("bucket", Value::String("weekly".into())),
                ("full_week_fuel", py::float_value(py::round_to(full_week, 2))),
                (
                    "remaining_week_fuel",
                    py::float_value(py::round_to(full_week * remaining / 100.0, 2)),
                ),
                ("meter_observed_at", item["observed_at"].clone()),
            ]));
        }
    }
    let mut result = Map::new();
    result.insert("published_benchmarks".into(), Value::Array(selected));
    result.insert("benchmark_date".into(), study["date"].clone());
    result.insert("benchmark_source".into(), study["source"].clone());
    result.insert("benchmark_assumption".into(), study["assumption"].clone());
    result.insert("reference_scenarios".into(), Value::Array(scenarios));
    result
}
