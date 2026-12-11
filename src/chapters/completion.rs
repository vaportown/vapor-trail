// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A positive, timestamped successful finish from the live, verified parent transcript.
use super::indexed::groups;
use crate::{
    error::{value, Result},
    history,
    index::TextRead,
};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use std::io::Write;

#[derive(Serialize)]
struct Completion {
    exchange_id: String,
    ended_at_ms: u64,
}

pub fn read(db: &Connection, session: &str, mut out: impl Write) -> Result<()> {
    let snapshot = db.unchecked_transaction()?;
    let unavailable = "The completion source is unavailable";
    let Some(source) = history::source(&snapshot, session)? else {
        return value(unavailable);
    };
    if groups(&snapshot, session)?.iter().any(|g| g.blocked) {
        return value(unavailable);
    }
    let Some((replay, true)) = history::reread(&source, session, None, &[], TextRead::Completion) else {
        return value(unavailable);
    };
    let groups = groups(&replay, session)?;
    if groups.iter().any(|g| g.blocked) {
        return value(unavailable);
    }
    let mut latest: Option<Completion> = None;
    let mut timestamp = replay.prepare("SELECT stamp FROM completion_times WHERE exchange=?")?;
    for group in groups.into_iter().filter(|g| !g.unfinished && g.outcome == Some("Completed")) {
        let Some(last) = group.members.last() else {
            return value(unavailable);
        };
        let Some(seconds): Option<f64> = timestamp.query_row([last], |r| r.get(0)).optional()? else {
            continue;
        };
        if !(0.001..253402300800.0).contains(&seconds) {
            return value(unavailable);
        }
        let ended_at_ms = (seconds * 1000.).floor() as u64;
        // Groups are in native order. A tie retains the later group in that order.
        if latest.as_ref().is_none_or(|c| c.ended_at_ms <= ended_at_ms) {
            latest = Some(Completion {
                exchange_id: group.id,
                ended_at_ms,
            });
        }
    }
    snapshot.commit()?;
    serde_json::to_writer(&mut out, &serde_json::json!({"latest_completed":latest}))?;
    writeln!(out)?;
    Ok(())
}
