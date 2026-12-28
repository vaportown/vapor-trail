// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A compact local summary of activity, timing coverage, and cost.

use crate::db;
use crate::error::Result;
use crate::parser::civil_from_days;
use crate::pricing::PriceBasis;
use crate::py::{self, object, round_to};
use crate::tasks::{UsageTotals, TOKEN_CLASSES};
use rusqlite::types::ValueRef;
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

fn usage_totals(db: &Connection, since: f64) -> Result<(Map<String, Value>, i64)> {
    // Keep the view's row order for tied model totals. Materialize only the
    // pricing fields, including optional cache durations when present.
    let mut statement = db.prepare_cached("SELECT * FROM trail_usage WHERE timestamp>=?")?;
    let account = statement.column_index("account")?;
    let fields: Vec<_> = statement
        .column_names()
        .into_iter()
        .enumerate()
        .filter(|(_, name)| {
            TOKEN_CLASSES.contains(name) || matches!(*name, "provider" | "model" | "method" | "cache_write_1h" | "cache_write_12h")
        })
        .map(|(i, name)| (i, name.to_owned()))
        .collect();
    let mut rows = statement.query([since])?;
    let mut basis = PriceBasis::default();
    let mut usage = UsageTotals::new(&mut basis);
    // Each row replaces every selected field, including NULL cache durations.
    let mut call = Map::with_capacity(fields.len());
    for (_, name) in &fields {
        call.insert(name.clone(), Value::Null);
    }
    let mut bound = 0;
    while let Some(row) = rows.next()? {
        if !matches!(row.get_ref(account)?, ValueRef::Null) {
            bound += 1;
        }
        for (i, name) in &fields {
            call[name] = db::cell(row.get_ref(*i)?);
        }
        usage.add(&call);
    }
    Ok((usage.finish(), bound))
}

pub fn summary(db: &Connection, since: f64) -> Result<Map<String, Value>> {
    // A concurrent sync can publish a new active source between queries.
    // A caller inside a transaction already owns the snapshot.
    if !db.is_autocommit() {
        return read_summary(db, since);
    }
    let snapshot = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Deferred)?;
    let result = read_summary(&snapshot, since)?;
    snapshot.commit()?;
    Ok(result)
}

fn read_summary(db: &Connection, since: f64) -> Result<Map<String, Value>> {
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
    let (mut result, bound) = usage_totals(db, since)?;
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
    result.insert("account_bound_calls".into(), Value::from(bound));
    Ok(result)
}

/// Python's `format(n, ",")` for an int.
pub fn group_int(n: i64) -> String {
    group_digits(&n.to_string())
}

// The whole part of a fuel report can exceed i64. Keep the formatted
// digits so that adding separators never changes the amount.
fn group_digits(text: &str) -> String {
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (sign, rest) = text.split_at(text.len() - unsigned.len());
    let (whole, tail) = rest.split_at(rest.find(['.', 'e']).unwrap_or(rest.len()));
    let mut out = String::with_capacity(text.len() + whole.len() / 3);
    out.push_str(sign);
    for (i, c) in whole.char_indices() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out.push_str(tail);
    out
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
        writeln!(out, "{}", py::usage_json(&Value::Object(data)))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_status_read_sees_one_committed_index() {
        use rusqlite::functions::FunctionFlags;

        let scratch = crate::index::tests::Scratch::new();
        let path = scratch.0.join("status.db");
        let db = crate::index::open_db(path.to_str().unwrap()).unwrap();
        db.execute_batch(
            "INSERT INTO sources(src,harness,sid,active) VALUES ('s','claude','session',1);
             INSERT INTO exchanges(src,id,started,ended,status) VALUES ('s','e',10,12,'completed');
             INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method)
             VALUES ('s','e','c','claude-sonnet-4-6',11,10,0,0,2,'message');
             INSERT INTO tools(src,exchange_id,tool_id,name,started,status) VALUES ('s','e','t','test',11,'ok');",
        )
        .unwrap();
        let before = summary(&db, 10.0).unwrap();
        assert_eq!(before["tools"]["calls"], 1);

        // Commit after the exchange query starts, before status counts calls and tools.
        let writer = Connection::open(&path).unwrap();
        db.create_scalar_function("retire", 0, FunctionFlags::SQLITE_UTF8, move |_| {
            writer.execute("UPDATE sources SET active=0 WHERE active=1", [])?;
            Ok(1)
        })
        .unwrap();
        db.execute_batch("CREATE TEMP VIEW trail_exchanges AS SELECT * FROM main.trail_exchanges WHERE retire()")
            .unwrap();
        assert_eq!(summary(&db, 10.0).unwrap(), before);
        assert!(db.is_autocommit());
        let after = summary(&db, 10.0).unwrap();
        assert_eq!(after["exchanges"], 0);
        assert_eq!(after["calls"], 0);
        assert_eq!(after["tools"]["calls"], 0);
    }

    #[test]
    fn status_leaves_the_callers_transaction_open() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(crate::index::SCHEMA).unwrap();
        db.execute_batch("BEGIN; INSERT INTO sources(src,harness) VALUES ('s','codex')")
            .unwrap();
        assert_eq!(summary(&db, 0.0).unwrap()["calls"], 0);
        db.execute_batch("DROP VIEW trail_usage").unwrap();
        assert!(summary(&db, 0.0).is_err());
        db.execute_batch("ROLLBACK").unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM sources", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(summary(&db, 0.0).unwrap()["calls"], 0);
    }

    #[test]
    fn a_missing_payer_column_returns_an_error_even_with_no_calls() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(crate::index::SCHEMA).unwrap();
        db.execute_batch("DROP VIEW trail_usage; CREATE VIEW trail_usage AS SELECT 10 AS timestamp;")
            .unwrap();
        assert!(summary(&db, 10.0).is_err());
        assert!(db.is_autocommit());
        assert!(summary(&db, 11.0).is_err());
    }

    // spec[verify fuel.price.basis]
    #[test]
    fn status_matches_full_usage_pricing_including_optional_cache_durations() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(crate::index::SCHEMA).unwrap();
        db.execute_batch(
            "DROP VIEW trail_usage;
             CREATE VIEW trail_usage AS
             SELECT 10 AS timestamp, 'a' AS account, 'anthropic' AS provider, 'claude-fable-5-2' AS model,
                    1000 AS input, 5000 AS cache_read, 300 AS cache_write, 200 AS output, 100 AS cache_write_1h,
                    NULL AS cache_write_12h, 'message' AS method
             UNION ALL SELECT 11, NULL, 'openai', 'gpt-5.4', 300000, 0, 0, 1, NULL, NULL, 'total_delta'
             UNION ALL SELECT 12, '', 'openai', 'gpt-5.1', 100, 0, 0, 1, NULL, 1, 'receipt'
             UNION ALL SELECT 13, NULL, 'anthropic', 'claude-fable-5-2', 100, 0, 0, 1, NULL, NULL, 'message';",
        )
        .unwrap();
        let all = db::maps(&db, "SELECT * FROM trail_usage", []).unwrap();
        let report = summary(&db, 10.0).unwrap();
        assert_eq!(report["account_bound_calls"], 2);
        assert_eq!(report["basis"], crate::pricing::BASIS);
        assert_eq!(report["priced_calls"], 2);
        assert_eq!(report["models"][0]["calls"], 2);
        // The two unpriced models tie. Keep their first appearance order.
        assert_eq!(report["models"][1]["model"], "gpt-5.4");
        assert_eq!(report["models"][2]["model"], "gpt-5.1");
        for (key, value) in crate::tasks::totals(&all) {
            assert_eq!(report[&key], value, "{key}");
        }
    }

    #[test]
    fn payer_count_follows_visible_calls_and_half_open_billing_windows() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(crate::index::SCHEMA).unwrap();
        assert_eq!(summary(&db, 10.0).unwrap()["account_bound_calls"], 0);
        db.execute_batch(
            "INSERT INTO sources(src,harness,sid,active,account) VALUES
                 ('a','codex','window',1,NULL), ('b','claude','static',1,'payer');
             INSERT INTO billing_windows VALUES ('window','payer',10,20);
             INSERT INTO exchanges(src,id,started,ended,status,blocked) VALUES
                 ('a','e',9,21,'completed',0), ('b','f',10,11,'completed',0), ('b','g',10,11,'completed',1);
             INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method) VALUES
                 ('a','e','before','unknown',9,1,0,0,0,'receipt'),
                 ('a','e','start','unknown',10,1,0,0,0,'receipt'),
                 ('a','e','shadowed','unknown',11,1,0,0,0,'total_delta'),
                 ('a','e','end','unknown',20,1,0,0,0,'receipt'),
                 ('b','f','static','unknown',11,1,0,0,0,'message'),
                 ('b','g','blocked','unknown',11,1,0,0,0,'message');",
        )
        .unwrap();
        let result = summary(&db, 10.0).unwrap();
        assert_eq!(result["calls"], 3);
        assert_eq!(result["account_bound_calls"], 2);
        assert_eq!(summary(&db, 20.0).unwrap()["account_bound_calls"], 0);
    }

    #[test]
    fn grouping_preserves_large_fuel_totals() {
        assert_eq!(group_fixed2(9.511602413006486e18), "9,511,602,413,006,485,504.00");
        assert_eq!(group_int(i64::MIN), "-9,223,372,036,854,775,808");
        assert_eq!(group_fixed2(-0.0), "-0.00");
        assert_eq!(group_fixed2(-1234.125), "-1,234.12");
        assert_eq!(group_float(1.25e30), "1.25e+30");
        for exponent in -1074..=1023 {
            let value = f64::from_bits(if exponent < -1022 {
                1 << (exponent + 1074)
            } else {
                ((exponent + 1023) as u64) << 52
            });
            for n in [value, -value] {
                assert_eq!(group_fixed2(n).replace(',', ""), format!("{n:.2}"));
                assert_eq!(group_float(n).replace(',', ""), py::float_repr(n));
            }
        }
    }
}
