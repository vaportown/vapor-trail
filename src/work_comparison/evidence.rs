// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::{identifier, Attempt};
use crate::error::{value, Error, Result};
use crate::{db, pricing, quota};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Deserialize, Serialize)]
pub(super) struct Usage {
    pub basis: String,
    pub known_microfuel: i64,
    pub priced_calls: usize,
    pub observed_calls: usize,
    pub unknown_reason: Option<String>,
}

// spec[impl fuel.price.basis]
pub(super) fn usage(db: &Connection, attempt: &Attempt) -> Result<(Usage, Vec<String>)> {
    let mut basis = pricing::PriceBasis::default();
    let mut result = Usage {
        basis: pricing::BASIS.to_owned(),
        known_microfuel: 0,
        priced_calls: 0,
        observed_calls: 0,
        unknown_reason: Some("missing_exchange".into()),
    };
    let Some(exchange) = &attempt.exchange else {
        return Ok((result, Vec::new()));
    };
    let owner: Option<String> = db
        .query_row("SELECT task_id FROM task_exchanges WHERE exchange_id=?", [exchange], |r| r.get(0))
        .optional()?;
    if owner.as_ref() != Some(&attempt.task) {
        return value("link the exchange to its exact Trail task before importing its attempt");
    }

    // Count active identities before visibility filtering. An ambiguous ID, a withheld source,
    // or a partially indexed file cannot settle this attempt.
    let sources = db::maps(
        db,
        "SELECT e.blocked, e.status, s.skipped, s.cursor, s.size FROM exchanges e
            JOIN sources s ON s.src=e.src WHERE s.active=1 AND e.id=? LIMIT 2",
        [exchange],
    )?;
    let [row] = sources.as_slice() else {
        result.unknown_reason = Some("missing_or_ambiguous_exchange".into());
        return Ok((result, Vec::new()));
    };
    if db::i(row, "blocked") != Some(0) {
        result.unknown_reason = Some("unavailable_exchange".into());
        return Ok((result, Vec::new()));
    }
    let terminal = matches!(db::s(row, "status"), Some("completed" | "failed" | "interrupted" | "aborted"));
    let complete_source = db::i(row, "skipped") == Some(0) && db::i(row, "size").is_some_and(|n| Some(n) == db::i(row, "cursor"));
    let rows = db::maps(
        db,
        "SELECT call_id,provider,model,input,cache_read,cache_write,cache_write_1h,output,method
            FROM trail_usage WHERE exchange_id=? ORDER BY timestamp,call_id LIMIT 513",
        [exchange],
    )?;
    let too_many = rows.len() > 512;
    for call in rows.iter().take(512) {
        result.observed_calls += 1;
        if ["input", "cache_read", "cache_write", "output", "cache_write_1h"]
            .iter()
            .any(|key| db::i(call, key).is_some_and(|n| !(0..=1_000_000_000_000).contains(&n)))
        {
            continue;
        }
        if let Some(price) = basis.price_call(call) {
            result.known_microfuel = result
                .known_microfuel
                .checked_add(price)
                .ok_or_else(|| Error::Value("attempt Fuel exceeds integer range".into()))?;
            result.priced_calls += 1;
        }
    }
    result.basis = basis.label();
    result.unknown_reason = if too_many {
        Some("call_limit")
    } else if !complete_source {
        Some("incomplete_source")
    } else if !terminal {
        Some("exchange_not_terminal")
    } else if rows.is_empty() {
        Some("unmetered_exchange")
    } else if result.priced_calls != result.observed_calls {
        Some("unpriced_call")
    } else {
        None
    }
    .map(str::to_owned);
    let call_ids = rows
        .iter()
        .take(512)
        .map(|row| {
            db::s(row, "call_id")
                .map(str::to_owned)
                .ok_or_else(|| Error::Value("usage without a native call identity".into()))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((result, call_ids))
}

/// These two snapshots describe a whole subscription window. Other work can
/// consume the same subscription between the readings, even when one arm is idle.
#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct MeterWindow {
    arm: String,
    provider: String,
    account: String,
    bucket: String,
    start_at: i64,
    end_at: i64,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Meter {
    pub window: MeterWindow,
    pub reset: Option<i64>,
    pub start_used_percent: Option<f64>,
    pub end_used_percent: Option<f64>,
    pub observed_change_pp: Option<f64>,
}

pub(super) fn add_meter(db: &Connection, meters: &mut BTreeMap<String, Meter>, window: MeterWindow) -> Result<()> {
    if !matches!(window.arm.as_str(), "solo" | "delegated")
        || !matches!(window.provider.as_str(), "anthropic" | "openai" | "google")
        || !crate::index::safe_account(&window.account)
        || !identifier(&window.bucket)
        || window.start_at <= 0
        || window.end_at <= window.start_at
    {
        return value("invalid account-window observation reference");
    }
    if let Some(meter) = meters.get(&window.arm) {
        return if meter.window == window {
            Ok(())
        } else {
            value("conflicting account window for comparison arm")
        };
    }
    let sql = format!(
        "SELECT DISTINCT reset,used FROM ({}) WHERE provider=?1 AND account=?2 AND bucket=?3 AND at=?4 LIMIT 2",
        quota::meter_sources(db)?
    );
    let mut statement = db.prepare(&sql)?;
    let mut point = |at: i64| -> Result<Option<(i64, f64)>> {
        let rows = statement
            .query_map(params![window.provider, window.account, window.bucket, at], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(match rows.as_slice() {
            [p] if (0.0..=100.0).contains(&p.1) && p.0 > at => Some(*p),
            _ => None,
        })
    };
    let before = point(window.start_at)?;
    let after = point(window.end_at)?;
    let pair = before.zip(after).filter(|(a, b)| a.0 == b.0 && a.1 <= b.1);
    let result = Meter {
        reset: pair.map(|(a, _)| a.0),
        start_used_percent: before.map(|p| p.1),
        end_used_percent: after.map(|p| p.1),
        observed_change_pp: pair.map(|(a, b)| b.1 - a.1),
        window,
    };
    meters.insert(result.window.arm.clone(), result);
    Ok(())
}
