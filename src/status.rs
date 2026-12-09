// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A compact local summary of activity, timing coverage, and cost.

use crate::db;
use crate::error::Result;
use crate::parser::civil_from_days;
use crate::py::{self, object, round_to};
use crate::tasks::totals;
use rusqlite::Connection;
use serde_json::{Map, Value};
use std::io::Write;

/// `datetime.fromtimestamp(t, timezone.utc).isoformat()`.
pub fn utc_isoformat(t: f64) -> String {
    let mut seconds = t.floor();
    let mut micros = ((t - seconds) * 1e6).round_ties_even() as i64;
    if micros >= 1_000_000 {
        seconds += 1.0;
        micros -= 1_000_000;
    }
    let seconds = seconds as i64;
    let days = seconds.div_euclid(86400);
    let rem = seconds.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    let clock = format!("{:02}:{:02}:{:02}", rem / 3600, rem % 3600 / 60, rem % 60);
    if micros == 0 {
        format!("{y:04}-{m:02}-{d:02}T{clock}+00:00")
    } else {
        format!("{y:04}-{m:02}-{d:02}T{clock}.{micros:06}+00:00")
    }
}

pub fn summary(db: &Connection, since: f64) -> Result<Map<String, Value>> {
    let counts: (i64, i64, Option<i64>, Option<i64>, Option<i64>) = db.query_row(
        "SELECT count(*), count(distinct session_id),
                     sum(kind='parent'), sum(kind='worker'), sum(status='completed')
                     FROM trail_exchanges WHERE started>=?",
        [since],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    // Exact union of exchange spans allows simultaneous agents to overlap.
    let mut start: Option<f64> = None;
    let mut end = 0.0f64;
    let mut active = 0.0f64;
    let mut statement = db.prepare(
        "SELECT started,ended FROM trail_exchanges WHERE started>=?
                          AND ended>started ORDER BY started,ended",
    )?;
    let spans = statement.query_map([since], |r| Ok((r.get::<_, f64>(0)?, r.get::<_, f64>(1)?)))?;
    for span in spans {
        let (s, e) = span?;
        match start {
            Some(st) if s <= end => {
                let _ = st;
                end = end.max(e);
            }
            _ => {
                if let Some(st) = start {
                    active += end - st;
                }
                start = Some(s);
                end = e;
            }
        }
    }
    if let Some(st) = start {
        active += end - st;
    }
    let usage = db::maps(db, "SELECT * FROM trail_usage WHERE timestamp>=?", [since])?;
    let mut result = totals(&usage);
    result.insert("exchanges".into(), Value::from(counts.0));
    result.insert("sessions".into(), Value::from(counts.1));
    result.insert("parent_exchanges".into(), Value::from(counts.2.unwrap_or(0)));
    result.insert("worker_exchanges".into(), Value::from(counts.3.unwrap_or(0)));
    result.insert("completed_exchanges".into(), Value::from(counts.4.unwrap_or(0)));
    result.insert("exchange_span_hours".into(), py::float_value(round_to(active / 3600.0, 3)));
    result.insert("since_utc".into(), Value::String(utc_isoformat(since)));
    let tools: (i64, Option<i64>, Option<i64>, Option<f64>) = db.query_row(
        "SELECT count(*),sum(ended IS NOT NULL),sum(status='failed'),
                          sum(CASE WHEN ended>=started THEN ended-started ELSE 0 END)
                          FROM trail_tools WHERE started>=?",
        [since],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    result.insert(
        "tools".into(),
        object([
            ("calls", Value::from(tools.0)),
            ("timed", Value::from(tools.1.unwrap_or(0))),
            ("failed", Value::from(tools.2.unwrap_or(0))),
            ("worker_hours", py::float_value(round_to(tools.3.unwrap_or(0.0) / 3600.0, 3))),
        ]),
    );
    let bound: i64 = db.query_row(
        "SELECT count(*) FROM trail_usage WHERE timestamp>=? AND account IS NOT NULL",
        [since],
        |r| r.get(0),
    )?;
    result.insert("account_bound_calls".into(), Value::from(bound));
    Ok(result)
}

/// Python's `format(n, ",")` for an int.
pub fn group_int(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

fn group_digits(text: &str) -> String {
    let (sign, rest) = match text.strip_prefix('-') {
        Some(r) => ("-", r),
        None => ("", text),
    };
    let (whole, tail) = match rest.find(['.', 'e']) {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let grouped = group_int(whole.parse::<i64>().unwrap_or(0));
    format!("{sign}{grouped}{tail}")
}

/// `format(x, ",.2f")`.
pub fn group_fixed2(x: f64) -> String {
    group_digits(&format!("{x:.2}"))
}

/// `format(x, ",")` for a float.
pub fn group_float(x: f64) -> String {
    group_digits(&py::float_repr(x))
}

pub fn display(db: &Connection, since: Option<&str>, json: bool, out: &mut dyn Write) -> Result<()> {
    let since = match since.filter(|s| !s.is_empty()) {
        Some(s) => crate::index::validate_date(s)?,
        None => {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0)
                - 7.0 * 86400.0
        }
    };
    let data = summary(db, since)?;
    if json {
        writeln!(out, "{}", py::dumps(&Value::Object(data), py::DEFAULT))?;
        return Ok(());
    }
    let i = |k: &str| data.get(k).and_then(Value::as_i64).unwrap_or(0);
    let fl = |k: &str| data.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let since_utc = data["since_utc"].as_str().unwrap_or_default();
    writeln!(out, "Vapor Trail  ·  since {}", &since_utc[..10.min(since_utc.len())])?;
    writeln!(
        out,
        "{} exchanges in {} sessions · {} hours covered by exchange spans",
        group_int(i("exchanges")),
        group_int(i("sessions")),
        group_float(fl("exchange_span_hours"))
    )?;
    writeln!(
        out,
        "{} fuel · {}/{} metered calls priced · {} bound to a payer",
        group_fixed2(fl("priced_fuel")),
        group_int(i("priced_calls")),
        group_int(i("calls")),
        group_int(i("account_bound_calls"))
    )?;
    let tool = data["tools"].as_object().cloned().unwrap_or_default();
    let ti = |k: &str| tool.get(k).and_then(Value::as_i64).unwrap_or(0);
    writeln!(
        out,
        "{} tool calls · {} timed · {} reported failures",
        group_int(ti("calls")),
        group_int(ti("timed")),
        group_int(ti("failed"))
    )?;
    for m in data["models"].as_array().into_iter().flatten().take(6) {
        writeln!(
            out,
            "  {} / {}: {} fuel ({}/{} priced)",
            py::str_of(&m["provider"]),
            py::str_of(&m["model"]),
            group_fixed2(m["fuel"].as_f64().unwrap_or(0.0)),
            group_int(m["priced_calls"].as_i64().unwrap_or(0)),
            group_int(m["calls"].as_i64().unwrap_or(0))
        )?;
    }
    Ok(())
}
