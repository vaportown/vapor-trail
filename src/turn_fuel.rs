// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Compare observed parent turns from the same local index and price basis.

use crate::db;
use crate::error::{value, Result};
use crate::mission::DELEGATES;
use crate::pricing::PriceBasis;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashSet;

const LOOKBACK: usize = 256;
const MIN_COMPARISONS: usize = 5;

struct Turn {
    basis: PriceBasis,
    members: Vec<String>,
    start: f64,
    end: f64,
    microfuel: Option<i64>,
    reason: Option<&'static str>,
}

// spec[impl fuel.turn.recorded]
fn read(db: &Connection, id: &str) -> Result<Option<Turn>> {
    // Apply the same visibility rules as trail_exchanges before looking up related segments.
    let roots = db::maps(
        db,
        "SELECT s.src,s.sid,s.kind,s.harness,e.native_turn,
        (s.skipped=0 AND s.size IS NOT NULL AND s.size=s.cursor) AS complete
        FROM exchanges e JOIN sources s ON e.src=s.src WHERE e.id=? AND e.blocked=0 AND s.active=1",
        [id],
    )?;
    let Some(root) = roots.first() else { return Ok(None) };
    let src = db::s(root, "src").unwrap_or_default();
    let native = db::s(root, "native_turn").filter(|s| !s.is_empty() && db::s(root, "harness") == Some("codex"));
    let rows = if let Some(native) = native {
        db::maps(
            db,
            "SELECT id,started,ended,status,blocked FROM exchanges WHERE src=? AND native_turn=? ORDER BY started,rowid",
            [src, native],
        )?
    } else {
        db::maps(
            db,
            "SELECT id,started,ended,status,blocked FROM exchanges WHERE src=? AND id=?",
            [src, id],
        )?
    };
    let members: Vec<String> = rows.iter().map(|row| row["id"].as_str().unwrap_or_default().into()).collect();
    let start = rows.iter().filter_map(|r| db::f(r, "started")).fold(f64::INFINITY, f64::min);
    let end = rows.iter().filter_map(|r| db::f(r, "ended")).fold(f64::NEG_INFINITY, f64::max);
    let mut turn = Turn {
        basis: PriceBasis::default(),
        members,
        start,
        end,
        microfuel: None,
        reason: None,
    };
    let reason = if roots.len() != 1 || db::s(root, "kind") != Some("parent") || db::s(root, "sid").is_none() {
        Some("ambiguous_or_worker_source")
    } else if db::i(root, "complete") != Some(1) {
        Some("incomplete_source")
    } else if rows.iter().any(|r| db::i(r, "blocked") != Some(0)) {
        Some("withheld_turn")
    } else if !start.is_finite()
        || !end.is_finite()
        || end < start
        || !matches!(
            rows.last().and_then(|r| db::s(r, "status")),
            Some("completed" | "failed" | "interrupted")
        )
        || rows
            .iter()
            .any(|r| !matches!(db::s(r, "status"), Some("completed" | "failed" | "interrupted" | "superseded")))
    {
        Some("unfinished_turn")
    } else {
        None
    };
    if let Some(reason) = reason {
        turn.reason = Some(reason);
        return Ok(Some(turn));
    }
    let ids = serde_json::to_string(&turn.members)?;
    let ambiguous: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM exchanges e JOIN sources s ON s.src=e.src
        WHERE s.active=1 AND s.src!=? AND e.id IN (SELECT value FROM json_each(?)))",
        [src, &ids],
        |r| r.get(0),
    )?;
    if ambiguous {
        turn.reason = Some("ambiguous_or_worker_source");
        return Ok(Some(turn));
    }
    // Worker usage belongs to its starting turn. Without a verified mapping, withhold that comparison.
    let has_workers: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sources WHERE active=1 AND parent=?)
        OR EXISTS(SELECT 1 FROM tools WHERE src=? AND exchange_id IN (SELECT value FROM json_each(?))
        AND lower(name) IN (?,?,?,?))",
        params![
            db::s(root, "sid"),
            src,
            &ids,
            DELEGATES[0],
            DELEGATES[1],
            DELEGATES[2],
            DELEGATES[3]
        ],
        |r| r.get(0),
    )?;
    if has_workers {
        turn.reason = Some("unattributed_workers");
        return Ok(Some(turn));
    }
    let mut basis = PriceBasis::default();
    let mut total = 0i64;
    let mut priced_ids = HashSet::new();
    for row in db::maps(
        db,
        "SELECT exchange_id,provider,model,input,cache_read,cache_write,output,cache_write_1h,method
        FROM trail_usage WHERE exchange_id IN (SELECT value FROM json_each(?))",
        [&ids],
    )? {
        let Some(cost) = basis.price_call(&row) else {
            turn.reason = Some("unpriced_call");
            return Ok(Some(turn));
        };
        let Some(sum) = total.checked_add(cost) else {
            turn.reason = Some("fuel_out_of_range");
            return Ok(Some(turn));
        };
        total = sum;
        priced_ids.insert(row["exchange_id"].as_str().unwrap_or_default().to_owned());
    }
    if priced_ids.len() == turn.members.len() {
        turn.basis = basis;
        turn.microfuel = Some(total);
    } else {
        turn.reason = Some("missing_usage");
    }
    Ok(Some(turn))
}

/// Read the selected turn and the comparison cohort from one index snapshot.
pub fn compare(db: &Connection, id: &str) -> Result<Value> {
    if !db.is_autocommit() {
        return compare_snapshot(db, id);
    }
    let tx = db.unchecked_transaction()?;
    let report = compare_snapshot(&tx, id)?;
    tx.commit()?;
    Ok(report)
}

fn compare_snapshot(db: &Connection, id: &str) -> Result<Value> {
    let Some(turn) = read(db, id)? else {
        return value("unknown exchange");
    };
    let mut report = json!({
        "granularity":"turn", "basis":turn.basis.label(), "microfuel":turn.microfuel, "percentile":null,
        "sample_count":0, "candidate_turns":0,"minimum_sample_count":MIN_COMPARISONS,
        "lookback_exchanges":LOOKBACK, "comparison_scope":"earlier_local_parent_turns", "reason":turn.reason
    });
    let Some(current) = turn.microfuel else { return Ok(report) };
    // Bound work on a large index and retain only turns finished before this one began.
    let mut stmt = db.prepare(
        "SELECT e.id FROM exchanges e JOIN sources s ON s.src=e.src
        WHERE s.active=1 AND s.kind='parent' AND e.blocked=0 AND e.started<?
        ORDER BY e.started DESC,e.id DESC LIMIT ?",
    )?;
    let ids = stmt.query_map(params![turn.start, LOOKBACK], |row| row.get::<_, String>(0))?;
    let mut seen: HashSet<String> = turn.members.into_iter().collect();
    let (mut count, mut lower, mut equal, mut candidates) = (0, 0, 0, 0);
    for id in ids {
        let id = id?;
        if seen.contains(&id) {
            continue;
        }
        if let Some(other) = read(db, &id)? {
            seen.extend(other.members);
            candidates += 1;
            if other.end >= turn.start {
                continue;
            }
            if let Some(cost) = other.microfuel {
                count += 1;
                lower += usize::from(cost < current);
                equal += usize::from(cost == current);
            }
        }
    }
    report["candidate_turns"] = json!(candidates);
    report["sample_count"] = json!(count);
    if count >= MIN_COMPARISONS {
        report["percentile"] = json!(100.0 * (lower as f64 + equal as f64 / 2.0) / count as f64);
    } else {
        report["reason"] = json!("insufficient_history");
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(crate::index::SCHEMA).unwrap();
        db.execute(
            "INSERT INTO sources(src,sid,harness,kind,active,size,cursor) VALUES ('a','session','claude','parent',1,10,10)",
            [],
        )
        .unwrap();
        db
    }

    fn receipt(db: &Connection, id: &str, start: i64, cost: i64) {
        db.execute(
            "INSERT INTO exchanges(src,id,started,ended,status) VALUES ('a',?,?,?,'completed')",
            (id, start, start + 1),
        )
        .unwrap();
        db.execute(
            "INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method)
            VALUES ('a',?,?,'claude-fable-5-2',?,?,0,0,0,'message')",
            (id, id, start, cost * 1250),
        )
        .unwrap();
    }

    #[test]
    fn compares_measured_turns_once_and_excludes_overlapping_and_unpriced_examples() {
        let db = db();
        for (id, start, cost) in [
            ("a", 1, 0),
            ("b", 3, 1),
            ("c", 5, 2),
            ("d", 7, 2),
            ("e", 9, 4),
            ("unknown", 11, 8),
            ("overlaps", 19, 8),
            ("current", 20, 2),
            ("newer", 21, 7),
        ] {
            receipt(&db, id, start, cost);
        }
        db.execute("UPDATE calls SET model='unpriced' WHERE exchange_id='unknown'", [])
            .unwrap();
        let report = compare(&db, "current").unwrap();
        assert_eq!(report["microfuel"], 2_000_000);
        assert_eq!(report["candidate_turns"], 7);
        assert_eq!(report["sample_count"], 5);
        assert_eq!(report["percentile"], 60.0);
        assert_eq!(report["basis"], crate::pricing::BASIS);
        assert_eq!(compare(&db, "unknown").unwrap()["reason"], "unpriced_call");
        let cold = compare(&db, "a").unwrap();
        assert_eq!(cold["reason"], "insufficient_history");
        assert_eq!(cold["microfuel"], 0);
        assert!(cold["percentile"].is_null());
    }

    #[test]
    fn groups_codex_segments_and_withholds_unattributed_children_and_incomplete_sources() {
        let db = db();
        for (id, start, cost) in [("one", 1, 1), ("seg1", 3, 2), ("seg2", 5, 3), ("last", 7, 4)] {
            receipt(&db, id, start, cost);
        }
        db.execute("UPDATE sources SET harness='codex'", []).unwrap();
        db.execute("UPDATE calls SET model='gpt-6.2-sol'", []).unwrap();
        db.execute("UPDATE exchanges SET native_turn='joint' WHERE id IN ('seg1','seg2')", [])
            .unwrap();
        db.execute("UPDATE exchanges SET status='superseded' WHERE id='seg1'", []).unwrap();
        let first = compare(&db, "seg1").unwrap();
        assert_eq!(first, compare(&db, "seg2").unwrap());
        assert_eq!(first["sample_count"], 1);
        assert!(first["microfuel"].as_i64().unwrap() > 0);
        assert_eq!(compare(&db, "last").unwrap()["sample_count"], 2);
        db.execute(
            "INSERT INTO tools(src,exchange_id,tool_id,name,started,status) VALUES ('a','seg1','t','spawn_agent',1,'returned')",
            [],
        )
        .unwrap();
        assert_eq!(compare(&db, "seg2").unwrap()["reason"], "unattributed_workers");
        db.execute(
            "INSERT INTO sources(src,sid,parent,harness,kind,active) VALUES ('worker','w','session','codex','worker',1)",
            [],
        )
        .unwrap();
        assert_eq!(compare(&db, "last").unwrap()["reason"], "unattributed_workers");
        db.execute("UPDATE sources SET cursor=9 WHERE src='a'", []).unwrap();
        assert_eq!(compare(&db, "last").unwrap()["reason"], "incomplete_source");
        db.execute("UPDATE exchanges SET blocked=1 WHERE id='last'", []).unwrap();
        assert!(compare(&db, "last").is_err());
    }
}
