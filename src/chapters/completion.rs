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

pub fn read(db: &Connection, session: &str, current: bool, mut out: impl Write) -> Result<()> {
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
    let mut groups = groups(&replay, session)?;
    if groups.iter().any(|g| g.blocked) {
        return value(unavailable);
    }
    let mut latest: Option<Completion> = None;
    // The append-ordered replay has only one verified source. Decline an uncertain
    // order when a producer timestamp sorts its newest entered exchange elsewhere.
    if current {
        let newest_id: Option<String> = replay
            .query_row(
                "SELECT CASE WHEN json_extract(s.state,'$.exchange')=e.id THEN e.id END
                 FROM exchanges e JOIN sources s ON s.src=e.src ORDER BY e.rowid DESC LIMIT 1",
                [],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        let tip = groups.pop().filter(|group| group.members.last() == newest_id.as_ref());
        groups.clear();
        groups.extend(tip);
    }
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
    let body = if current {
        let value = match latest {
            Some(completion) => {
                let live = history::source(&replay, session)?.ok_or_else(|| crate::error::Error::Value(unavailable.into()))?;
                serde_json::json!({"exchange_id":completion.exchange_id, "ended_at_ms":completion.ended_at_ms, "source_revision":live.revision()?})
            }
            None => serde_json::Value::Null,
        };
        serde_json::json!({"current_completed":value})
    } else {
        serde_json::json!({"latest_completed":latest})
    };
    serde_json::to_writer(&mut out, &body)?;
    writeln!(out)?;
    Ok(())
}
