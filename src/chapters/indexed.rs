// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Generate a fallback timeline from the parent session's indexed activity.
//! Only fixed outcome labels, counts, and canonical exchange IDs reach the reader.

use super::{Chapter, Reader, Turn};
use crate::error::{value, Result};
use indexmap::IndexMap;
use rusqlite::{params, Connection};
use std::io::{Read, Write};

const MAX_SEGMENTS: usize = 8192;
const UNAVAILABLE: &str = "Activity for that session is unavailable";

pub(super) struct Group {
    pub(super) id: String,
    pub(super) members: Vec<String>,
    pub(super) blocked: bool,
    pub(super) outcome: Option<&'static str>,
    pub(super) unfinished: bool,
    calls: u64,
    tools: u64,
}

fn count(n: u64, singular: &str, plural: &str) -> String {
    format!("{n} {}", if n == 1 { singular } else { plural })
}

pub(super) fn groups(db: &Connection, session: &str) -> Result<Vec<Group>> {
    load_groups(db, session, false)
}

// Only the fallback activity timeline displays usage and tool counts.
fn load_groups(db: &Connection, session: &str, count_activity: bool) -> Result<Vec<Group>> {
    let mut source = db.prepare(
        "SELECT src,harness,kind='parent' AND skipped=0 AND size IS NOT NULL AND size=cursor
         FROM sources WHERE active=1 AND sid=? LIMIT 2",
    )?;
    let mut matches = source.query([session])?;
    let Some(row) = matches.next()? else { return value(UNAVAILABLE) };
    let src: String = row.get(0)?;
    let harness: String = row.get(1)?;
    if row.get::<_, Option<bool>>(2)? != Some(true) || matches.next()?.is_some() {
        return value(UNAVAILABLE);
    }
    let mut query = db.prepare(
        "SELECT e.id,CASE WHEN ?1='codex' THEN nullif(e.native_turn,'') END,e.status,
         e.blocked!=0,EXISTS(SELECT 1 FROM exchanges x JOIN sources s ON s.src=x.src
           WHERE x.id=e.id AND x.src!=e.src AND s.active=1),
         CASE WHEN ?4 THEN (SELECT count(*) FROM trail_usage u WHERE u.exchange_id=e.id) ELSE 0 END,
         CASE WHEN ?4 THEN (SELECT count(*) FROM trail_tools t WHERE t.exchange_id=e.id) ELSE 0 END
         FROM exchanges e WHERE e.src=?2 ORDER BY e.started,e.rowid LIMIT ?3",
    )?;
    let mut rows = query.query(params![harness, src, MAX_SEGMENTS + 1, count_activity])?;
    let mut groups: IndexMap<(bool, String), Group> = IndexMap::new();
    let mut segments = 0;
    while let Some(row) = rows.next()? {
        segments += 1;
        if segments > MAX_SEGMENTS {
            return value("This session exceeds the chapter reader's limit of 8192 exchange segments");
        }
        let id: String = row.get(0)?;
        if row.get::<_, bool>(4)?
            || !id
                .strip_prefix("e_")
                .is_some_and(|hash| hash.len() == 24 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        {
            return value(UNAVAILABLE);
        }
        let native: Option<String> = row.get(1)?;
        let key = (native.is_some(), native.unwrap_or_else(|| id.clone()));
        let group = groups.entry(key).or_insert_with(|| Group {
            id: id.clone(),
            members: Vec::new(),
            blocked: false,
            outcome: None,
            unfinished: false,
            calls: 0,
            tools: 0,
        });
        group.members.push(id);
        group.blocked |= row.get::<_, bool>(3)?;
        let status: String = row.get(2)?;
        group.outcome = match status.as_str() {
            "completed" => Some("Completed"),
            "failed" => Some("Failed"),
            "interrupted" => Some("Interrupted"),
            // A planner can finish without an explicit final marker. Expose
            // the position for summary replay only. Completion and fuel
            // readers continue to require their own native evidence.
            "inferred" if harness == "antigravity" => Some("Inferred"),
            "superseded" if harness == "antigravity" => Some("Interrupted"),
            "superseded" => None,
            _ => {
                group.unfinished = true;
                None
            }
        };
        group.calls += row.get::<_, u64>(5)?;
        group.tools += row.get::<_, u64>(6)?;
    }
    Ok(groups.into_values().collect())
}

/// Read only from the already indexed parent exchanges in a single snapshot.
/// Optional pre-scrubbed digests must identify each indexed turn they summarize.
// spec[impl session.timeline.not-stored]
pub fn read(db: &Connection, session: &str, input: Option<impl Read>, expand: Option<u32>, mut out: impl Write) -> Result<()> {
    let supplied = input.map(super::parse).transpose()?;
    let count_activity = supplied.is_none();
    let groups = if db.is_autocommit() {
        let snapshot = db.unchecked_transaction()?;
        let groups = load_groups(&snapshot, session, count_activity)?;
        snapshot.commit()?;
        groups
    } else {
        load_groups(db, session, count_activity)?
    };
    if groups.iter().any(|g| g.blocked) {
        return value(UNAVAILABLE);
    }
    let finished = groups
        .iter()
        .take_while(|group| !group.unfinished && group.outcome.is_some())
        .count();
    if let Some(mut lane) = supplied {
        if lane.finished_turns as usize > finished
            || lane.digests.iter().any(|digest| {
                digest.turn == 0
                    || digest.turn > lane.finished_turns
                    || digest.exchange_id.as_deref() != Some(groups[digest.turn as usize - 1].id.as_str())
            })
        {
            return value("A digest does not match its indexed turn");
        }
        lane.finished_turns = finished as u32;
        let mut reader = lane.project(expand)?;
        reader.source = Some("supplied_digests");
        if reader.pending_from.is_none() && finished < groups.len() {
            reader.pending_from = Some(finished as u32 + 1);
        }
        serde_json::to_writer(&mut out, &reader)?;
        writeln!(out)?;
        return Ok(());
    }
    if expand.is_some() && (expand != Some(1) || finished == 0) {
        return value("That chapter is unavailable");
    }
    let pending_from = (finished < groups.len()).then_some(finished as u32 + 1);
    let mut calls = 0;
    let mut tools = 0;
    let summaries: Vec<_> = groups[..finished]
        .iter()
        .map(|group| {
            calls += group.calls;
            tools += group.tools;
            format!(
                "{}. Recorded {} and {}.",
                group.outcome.unwrap(),
                count(group.calls, "usage record", "usage records"),
                count(group.tools, "tool action", "tool actions")
            )
        })
        .collect();
    let turn = |index: usize| Turn {
        turn: index as u32 + 1,
        summary: &summaries[index],
        exchange_id: Some(&groups[index].id),
    };
    let summary = format!(
        "{} with {} and {} recorded.",
        count(finished as u64, "finished turn", "finished turns"),
        count(calls, "usage record", "usage records"),
        count(tools, "tool action", "tool actions")
    );
    let chapters = (finished > 0)
        .then(|| Chapter {
            first_turn: 1,
            last_turn: finished as u32,
            summary: &summary,
            turns: expand.map(|_| (0..finished).map(turn).collect()),
        })
        .into_iter()
        .collect();
    let reader = Reader {
        source: Some("indexed_activity"),
        chapters,
        latest_turn: (finished > 0 && expand.is_none()).then(|| turn(finished - 1)),
        pending_from,
    };
    serde_json::to_writer(&mut out, &reader)?;
    writeln!(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_activity_timeline_counts_usage_and_tools() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(crate::index::SCHEMA).unwrap();
        db.execute_batch(
            "INSERT INTO sources(src,harness,sid,kind,size,active) VALUES('s','codex','sid','parent',0,1);
             INSERT INTO exchanges(src,id,native_turn,started,ended,status) VALUES
               ('s','e_111111111111111111111111','one',1,2,'superseded'),
               ('s','e_222222222222222222222222','one',2,3,'completed');
             INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method)
               VALUES('s','e_111111111111111111111111','c','model',1,1,0,0,1,'receipt');
             INSERT INTO tools(src,exchange_id,tool_id,name,started,status)
               VALUES('s','e_222222222222222222222222','t','tool',2,'ok');",
        )
        .unwrap();
        let proof = groups(&db, "sid").unwrap();
        assert_eq!(proof.len(), 1);
        assert_eq!(proof[0].members.len(), 2);
        assert_eq!(proof[0].outcome, Some("Completed"));
        assert_eq!((proof[0].calls, proof[0].tools), (0, 0));

        let mut output = Vec::new();
        read(&db, "sid", None::<&[u8]>, None, &mut output).unwrap();
        let reader: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(
            reader["latest_turn"]["summary"],
            "Completed. Recorded 1 usage record and 1 tool action."
        );

        db.execute("UPDATE exchanges SET blocked=1 WHERE started=2", []).unwrap();
        assert!(groups(&db, "sid").unwrap()[0].blocked);
        assert!(read(&db, "sid", None::<&[u8]>, None, Vec::new()).is_err());
    }
}
