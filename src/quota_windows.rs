// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Quota windows per verified account, with the priced usage bound to that account
//! inside each window.
//!
//! A window is the run of readings of one meter (`provider`, `account`, `bucket`) that
//! share a reset. Providers report a reset time that drifts by seconds between readings,
//! so a reading whose reset lies within [`RESET_DRIFT_SECS`] of the previous reading's
//! belongs to the same window. The usage of a window is every account-bound call of that
//! provider from the window's first reading up to its last, priced as `trail fuel` prices
//! it. A subagent's calls count toward the account of its parent session's billing window.
//! Only verified readings (the `meters` table) count; unattributed native readings stay
//! out, as they do in `trail forecast`.

use crate::attribution::{self, Evidence, Scope};
use crate::db;
use crate::error::Result;
use crate::py::object;
use crate::tasks::totals_with_basis;
use rusqlite::Connection;
use serde_json::{Map, Value};
use std::collections::HashMap;

/// How far apart two readings' resets may be and still name the same window.
pub const RESET_DRIFT_SECS: i64 = 3_600;

struct Reading {
    at: i64,
    reset: i64,
    used: f64,
    plan: Option<String>,
}

struct Window {
    provider: String,
    account: String,
    bucket: String,
    readings: Vec<Reading>,
}

/// Groups readings sorted by account, provider, bucket, and time into windows.
fn group(rows: Vec<Map<String, Value>>) -> Vec<Window> {
    let mut windows: Vec<Window> = Vec::new();
    for row in rows {
        let text = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        let reading = Reading {
            at: db::i(&row, "at").unwrap_or(0),
            reset: db::i(&row, "reset").unwrap_or(0),
            used: row.get("used").and_then(Value::as_f64).unwrap_or(0.0),
            plan: row.get("plan").and_then(Value::as_str).map(str::to_owned),
        };
        let (provider, account, bucket) = (text("provider"), text("account"), text("bucket"));
        let same = windows.last().is_some_and(|last| {
            last.provider == provider
                && last.account == account
                && last.bucket == bucket
                && last
                    .readings
                    .last()
                    .is_some_and(|prev| (reading.reset - prev.reset).abs() <= RESET_DRIFT_SECS)
        });
        if same {
            if let Some(last) = windows.last_mut() {
                last.readings.push(reading);
            }
            continue;
        }
        windows.push(Window {
            provider,
            account,
            bucket,
            readings: vec![reading],
        });
    }
    windows
}

type Bound = Vec<(f64, Map<String, Value>, Option<i128>)>;

struct Calls {
    /// Calls with a payer, keyed by (payer, provider), in time order.
    bound: HashMap<(String, String), Bound>,
    /// Times of calls without a payer, by provider, in time order.
    unbound: HashMap<String, Vec<f64>>,
}

fn calls(db: &Connection, since: i64) -> Result<Calls> {
    let mut out = Calls {
        bound: HashMap::new(),
        unbound: HashMap::new(),
    };
    attribution::read(db, Scope::Windows { since }, |call| match call.evidence {
        Evidence::Direct(payer) | Evidence::Inherited(payer) => {
            out.bound
                .entry((payer, call.provider))
                .or_default()
                .push((call.at, call.fields, call.price))
        }
        Evidence::Unbound => out.unbound.entry(call.provider).or_default().push(call.at),
    })?;
    Ok(out)
}

/// The run of a time-sorted list with times in `[start, end)`.
fn between<T>(items: &[T], time: impl Fn(&T) -> f64, start: f64, end: f64) -> &[T] {
    let lo = items.partition_point(|item| time(item) < start);
    let hi = items.partition_point(|item| time(item) < end);
    &items[lo..hi.max(lo)]
}

/// Every quota window of a verified account whose last reading is at or after `since`.
/// A window open at `since` comes back whole, from its first reading.
pub fn windows(db: &Connection, since: Option<i64>) -> Result<Value> {
    let since = since.unwrap_or(0);
    let windows: Vec<Window> = group(db::maps(
        db,
        "SELECT provider,account,bucket,at,reset,used,plan FROM meters ORDER BY account,provider,bucket,at",
        [],
    )?)
    .into_iter()
    .filter(|w| w.readings.last().is_some_and(|r| r.at >= since))
    .collect();
    let earliest = windows.iter().map(|w| w.readings[0].at).min().unwrap_or(since);
    let calls = calls(db, earliest)?;

    let mut basis = crate::pricing::PriceBasis::default();
    let mut out = Vec::with_capacity(windows.len());
    for window in windows {
        let (first, last) = (&window.readings[0], &window.readings[window.readings.len() - 1]);
        let (start, end) = (first.at as f64, last.at as f64);
        let key = (window.account.clone(), window.provider.clone());
        let inside: Vec<Map<String, Value>> = calls
            .bound
            .get(&key)
            .map(|rows| between(rows, |r| r.0, start, end).iter().map(|r| r.1.clone()).collect())
            .unwrap_or_default();
        // Calls of the same provider in the window that no account claims. They may
        // belong to this account, so a window with many of them understates its usage.
        let unbound = calls
            .unbound
            .get(&window.provider)
            .map_or(0, |times| between(times, |t| *t, start, end).len());
        // Spans between consecutive readings in which every call of the provider has a
        // payer. Their fuel and meter movement measure fuel per meter point without
        // calls of unknown payer pulling the ratio down.
        let (mut complete_spans, mut complete_pp, mut complete_microfuel) = (0usize, 0.0f64, 0i128);
        for pair in window.readings.windows(2) {
            let (a, b) = (pair[0].at as f64, pair[1].at as f64);
            let unclaimed = calls
                .unbound
                .get(&window.provider)
                .is_some_and(|times| !between(times, |t| *t, a, b).is_empty());
            if unclaimed || pair[1].used < pair[0].used {
                continue;
            }
            complete_spans += 1;
            complete_pp += pair[1].used - pair[0].used;
            if let Some(rows) = calls.bound.get(&key) {
                complete_microfuel += between(rows, |r| r.0, a, b).iter().filter_map(|r| r.2).sum::<i128>();
            }
        }
        let usage = totals_with_basis(&inside, &mut basis);
        let plan = window.readings.iter().rev().find_map(|r| r.plan.clone());
        let mut entry = Map::new();
        entry.insert("provider".into(), Value::String(window.provider));
        entry.insert("account".into(), Value::String(window.account));
        entry.insert("bucket".into(), Value::String(window.bucket));
        entry.insert("plan".into(), plan.map_or(Value::Null, Value::String));
        entry.insert("reset".into(), Value::from(last.reset));
        entry.insert("first_at".into(), Value::from(first.at));
        entry.insert("first_used".into(), crate::py::float_value(first.used));
        entry.insert("last_at".into(), Value::from(last.at));
        entry.insert("last_used".into(), crate::py::float_value(last.used));
        entry.insert("readings".into(), Value::from(window.readings.len()));
        entry.extend(usage);
        entry.insert("unbound_calls".into(), Value::from(unbound));
        entry.insert("complete_spans".into(), Value::from(complete_spans));
        entry.insert("complete_movement_pp".into(), crate::py::float_value(complete_pp));
        entry.insert(
            "complete_priced_fuel".into(),
            crate::py::float_value(crate::pricing::report_fuel(complete_microfuel)),
        );
        out.push(Value::Object(entry));
    }
    Ok(object([
        ("basis", Value::String(basis.label())),
        ("reset_drift_secs", Value::from(RESET_DRIFT_SECS)),
        ("windows", Value::Array(out)),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(account: &str, bucket: &str, at: i64, reset: i64, used: f64) -> Map<String, Value> {
        let Value::Object(map) = serde_json::json!({
            "provider": "openai", "account": account, "bucket": bucket,
            "at": at, "reset": reset, "used": used, "plan": "pro",
        }) else {
            unreachable!()
        };
        map
    }

    #[test]
    fn readings_with_drifting_resets_share_a_window_until_the_meter_resets() {
        let week = 604_800;
        let rows = vec![
            reading("a", "group-fable-weekly", 150, week, 5.0),
            reading("a", "weekly", 100, week, 0.0),
            reading("a", "weekly", 200, week + 7, 10.0),
            reading("a", "weekly", 300, week - 3, 40.0),
            reading("a", "weekly", week + 50, 2 * week, 2.0),
            reading("b", "weekly", 120, week, 1.0),
        ];
        let shape: Vec<(String, String, usize)> = group(rows)
            .iter()
            .map(|w| (w.account.clone(), w.bucket.clone(), w.readings.len()))
            .collect();
        let expected = [
            ("a", "group-fable-weekly", 1),
            ("a", "weekly", 3),
            ("a", "weekly", 1),
            ("b", "weekly", 1),
        ];
        assert_eq!(shape, expected.map(|(a, b, n)| (a.to_owned(), b.to_owned(), n)).to_vec());
    }

    #[test]
    fn reset_drift_includes_one_hour_in_either_direction_from_the_previous_reading() {
        for direction in [-1, 1] {
            let rows = [0, 3_599, 7_199, 10_800]
                .into_iter()
                .enumerate()
                .map(|(i, drift)| reading("a", "weekly", 100 + i as i64, 50_000 + direction * drift, i as f64))
                .collect();
            let windows = group(rows);
            assert_eq!(windows.len(), 2);
            assert_eq!(windows[0].readings.len(), 3);
            assert_eq!(windows[1].readings[0].at, 103);
        }
    }

    // spec[ref harness.identity.not-fungible]
    #[test]
    fn matching_resets_keep_each_payer_provider_and_bucket_separate() {
        // Change one key between adjacent readings in meter query order.
        let keys = [
            ("a", "anthropic", "monthly"),
            ("a", "anthropic", "weekly"),
            ("a", "openai", "weekly"),
            ("b", "openai", "weekly"),
        ];
        let rows = keys
            .iter()
            .map(|&(payer, provider, bucket)| {
                let mut row = reading(payer, bucket, 100, 50_000, 1.0);
                row.insert("provider".into(), Value::from(provider));
                row
            })
            .collect();
        let windows = group(rows);
        let actual: Vec<_> = windows
            .iter()
            .map(|w| (w.account.as_str(), w.provider.as_str(), w.bucket.as_str()))
            .collect();
        assert_eq!(actual, keys);
    }

    #[test]
    fn between_takes_the_half_open_run_of_a_sorted_list() {
        let times = [1.0, 2.0, 2.0, 3.0, 5.0];
        assert_eq!(between(&times, |t| *t, 2.0, 5.0), &[2.0, 2.0, 3.0]);
        assert!(between(&times, |t| *t, 6.0, 4.0).is_empty());
    }
}
