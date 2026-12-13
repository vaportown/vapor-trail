// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Generate a zero-prompt-byte GitHub README SVG scorecard snippet from local SQLite totals.

use crate::db;
use crate::error::{value, Result};
use crate::py::{self, object, round_to};
use crate::tasks::totals;
use rusqlite::Connection;
use serde_json::Value;
use std::io::Write;

pub struct BadgeArgs {
    pub days: i64,
    pub fee: f64,
    pub theme: String,
    pub json: bool,
}

fn badge_spend(spend_usd: f64) -> String {
    if spend_usd >= 100.0 {
        format!("{:.0}", spend_usd.round())
    } else {
        format!("{spend_usd:.2}")
    }
}

fn provider_to_harness(provider: &str) -> Option<&'static str> {
    match provider {
        "anthropic" => Some("claude"),
        "openai" => Some("codex"),
        "google" => Some("agy"),
        _ => None,
    }
}

pub fn build_badge(db: &Connection, args: &BadgeArgs, now_secs: f64) -> Result<Value> {
    if !(1..=365).contains(&args.days) {
        return value("--days must be between 1 and 365");
    }
    if !args.fee.is_finite() || args.fee < 0.0 || args.fee > 99_999.0 {
        return value("--fee must be between 0 and 99999");
    }
    if args.theme != "dark" && args.theme != "paper" {
        return value("--theme must be dark or paper");
    }

    let since = now_secs - (args.days as f64) * 86_400.0;
    let usage = db::maps(db, "SELECT * FROM trail_usage WHERE timestamp>=?", [since])?;
    let report = totals(&usage);

    let priced_fuel = report.get("priced_fuel").and_then(Value::as_f64).unwrap_or(0.0);
    let spend_usd = round_to(priced_fuel / 100.0, 2);

    let mut fresh_input: i128 = 0;
    let mut cache_read: i128 = 0;
    let mut cache_write: i128 = 0;
    let mut saw_claude = false;
    let mut saw_codex = false;
    let mut saw_agy = false;

    for row in &usage {
        fresh_input += i128::from(db::i(row, "input").unwrap_or(0));
        cache_read += i128::from(db::i(row, "cache_read").unwrap_or(0));
        cache_write += i128::from(db::i(row, "cache_write").unwrap_or(0));
        if let Some(p) = row.get("provider").and_then(Value::as_str) {
            match provider_to_harness(p) {
                Some("claude") => saw_claude = true,
                Some("codex") => saw_codex = true,
                Some("agy") => saw_agy = true,
                _ => {}
            }
        }
    }

    let total_context = fresh_input + cache_read + cache_write;
    let cache_hit_pct = if total_context > 0 {
        round_to(100.0 * (cache_read as f64) / (total_context as f64), 1)
    } else {
        0.0
    };

    let mut harnesses = Vec::new();
    if saw_claude {
        harnesses.push("claude");
    }
    if saw_codex {
        harnesses.push("codex");
    }
    if saw_agy {
        harnesses.push("agy");
    }
    if harnesses.is_empty() {
        harnesses.extend(["claude", "codex", "agy"]);
    }

    let window_param = match args.days {
        1..=10 => "7d",
        11..=45 => "30d",
        _ => "90d",
    };

    let spend_qs = badge_spend(spend_usd);
    let fee_qs = format!("{}", args.fee.round() as i64);
    let harness_qs = harnesses.join(",");
    let theme_qs = if args.theme == "paper" { "&theme=paper" } else { "" };

    let badge_url = format!(
        "https://vapor.town/api/trail/badge.svg?spend={spend_qs}&fee={fee_qs}&cache={cache_hit_pct:.1}&window={window_param}&h={harness_qs}{theme_qs}"
    );
    let target_url = "https://vapor.town/tools/agent-cost-calculator";
    let markdown = format!("[![Vapor Trail coding agent token scorecard]({badge_url})]({target_url})");

    Ok(object([
        ("days", Value::from(args.days)),
        ("window", Value::String(window_param.into())),
        ("spend_usd", py::float_value(spend_usd)),
        ("fee_usd", py::float_value(round_to(args.fee, 2))),
        ("cache_hit_pct", py::float_value(cache_hit_pct)),
        (
            "harnesses",
            Value::Array(harnesses.into_iter().map(|h| Value::String(h.into())).collect()),
        ),
        ("badge_url", Value::String(badge_url)),
        ("target_url", Value::String(target_url.into())),
        ("markdown", Value::String(markdown)),
    ]))
}

pub fn command(db: &Connection, args: &BadgeArgs, out: &mut dyn Write) -> Result<()> {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let payload = build_badge(db, args, now_secs)?;
    if args.json {
        writeln!(out, "{}", py::dumps(&payload, py::DEFAULT))?;
    } else {
        writeln!(out, "{}", payload.get("markdown").and_then(Value::as_str).unwrap_or_default())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{index, quota, tasks};

    #[test]
    fn wide_badge_spend_matches_the_report() {
        assert_eq!(badge_spend(1e20), "100000000000000000000");
        assert_eq!(badge_spend(100.5), "101");
        assert_eq!(badge_spend(99.0), "99.00");
    }

    #[test]
    fn renders_zero_prompt_byte_markdown_badge() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(index::SCHEMA).unwrap();
        quota::schema(&conn).unwrap();
        tasks::schema(&conn).unwrap();

        conn.execute(
            "INSERT INTO sources (src, harness, sid, kind, active) VALUES ('/tmp/s1.jsonl', 'claude', 's1', 'parent', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO exchanges (src, id, started, ended, status) VALUES ('/tmp/s1.jsonl', 'ex1', 1800000000.0, 1800000060.0, 'completed')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO calls (src, exchange_id, call_id, model, timestamp, input, cache_read, cache_write, output, method)
             VALUES ('/tmp/s1.jsonl', 'ex1', 'c1', 'claude-opus-4-6', 1800000010.0, 2000, 96000, 2000, 4000, 'message')",
            [],
        )
        .unwrap();

        let res = build_badge(
            &conn,
            &BadgeArgs {
                days: 30,
                fee: 200.0,
                theme: "dark".into(),
                json: false,
            },
            1800000100.0,
        )
        .unwrap();

        let md = res["markdown"].as_str().unwrap();
        assert!(md.contains("https://vapor.town/api/trail/badge.svg?"));
        assert!(md.contains("cache=96.0"));
        assert!(md.contains("h=claude"));
        assert!(md.contains("](https://vapor.town/tools/agent-cost-calculator)"));
    }
}
