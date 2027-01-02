// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Re-read a bounded set of human prompts for an authorized local search host.
//! The host owns retention, text scrubbing, consent, and deletion of its search index.

use crate::error::{value, Error, Result};
use crate::{index, parser};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::PathBuf;

pub(crate) const MAX_SOURCE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_PROMPT_BYTES: usize = 64 * 1024;
const MAX_REQUEST_BYTES: usize = 16 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    session_id: String,
    source: Option<PathBuf>,
    exchange_ids: Vec<String>,
}

pub(crate) fn is_hash(id: &str) -> bool {
    id.len() == 24 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) struct Source {
    pub(crate) key: String,
    pub(crate) harness: String,
    project: Option<String>,
    signature: (String, String, i64, String),
    head: Option<String>,
    anchor: Option<String>,
}

impl Source {
    /// Bind a live reread to the exact indexed source, its file identity and byte anchors.
    /// Only the digest crosses the command boundary.
    pub(crate) fn revision(&self) -> Result<String> {
        use sha2::{Digest, Sha256};
        let bytes = serde_json::to_vec(&(&self.key, &self.signature, &self.head, &self.anchor))?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }
}

pub(crate) fn source(db: &Connection, sid: &str) -> Result<Option<Source>> {
    let mut stmt = db.prepare(
        "SELECT src,harness,project,dev,inode,size,mtime,kind='parent' AND skipped=0 AND size=cursor,head,anchor
         FROM sources WHERE active=1 AND sid=? LIMIT 2",
    )?;
    let mut rows = stmt.query([sid])?;
    let Some(row) = rows.next()? else { return Ok(None) };
    if row.get::<_, Option<bool>>(7)? != Some(true) {
        return Ok(None);
    }
    let (Some(dev), Some(inode), Some(size), Some(mtime)) = (row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?) else {
        return Ok(None);
    };
    let result = Source {
        key: row.get(0)?,
        harness: row.get(1)?,
        project: row.get(2)?,
        signature: (dev, inode, size, mtime),
        head: row.get(8)?,
        anchor: row.get(9)?,
    };
    Ok(rows.next()?.is_none().then_some(result))
}

pub(crate) fn locate(source: &Source, provided: Option<PathBuf>) -> Option<PathBuf> {
    let matches = |path: &PathBuf| parser::key(&[&source.harness, &index::path_str(&index::absolute(path))]) == source.key;
    if let Some(path) = provided {
        return matches(&path).then_some(path);
    }
    index::default_roots()
        .into_iter()
        .filter(|(h, _)| *h == source.harness)
        .flat_map(|(h, root)| index::discover(h, &root))
        .find(matches)
}

pub(crate) fn reread(
    s: &Source,
    sid: &str,
    path: Option<PathBuf>,
    ids: &[String],
    mode: index::TextRead<'_>,
) -> Option<(Connection, bool)> {
    locate(s, path).and_then(|path| {
        // A disappearing, replaced, partial, or inaccessible file cannot authorize deletion.
        #[cfg(windows)]
        let _parents = crate::windows::parents(&path, false).ok()?;
        if index::entry_metadata(&path)
            .ok()
            .is_none_or(|m| !m.is_file() || m.len() > MAX_SOURCE_BYTES)
        {
            return None;
        }
        let tmp = index::open_db(":memory:").ok()?;
        if matches!(mode, index::TextRead::Turn(_)) {
            crate::chapters::media::initialize(&tmp).ok()?;
        }
        if mode == index::TextRead::Completion {
            tmp.execute_batch("CREATE TEMP TABLE completion_times(exchange TEXT PRIMARY KEY, stamp REAL NOT NULL)")
                .ok()?;
        }
        let prefix = if mode == index::TextRead::Completion {
            Some((u64::try_from(s.signature.2).ok()?, s.head.as_deref()?, s.anchor.as_deref()?))
        } else {
            None
        };
        index::read_selected(&tmp, &s.harness, &path, ids, mode, prefix).ok()?;
        let live = source(&tmp, sid).ok()??;
        // The completion read may follow the same growing native file. Its result
        // comes entirely from the protected new replay, with the parent identity,
        // privacy checks and unchanged-during-read check applied to those bytes.
        let matches = if s.harness == "grok" {
            live.signature == s.signature && live.head == s.head && live.anchor == s.anchor
        } else {
            live.signature == s.signature
                || (mode == index::TextRead::Completion
                    && live.signature.0 == s.signature.0
                    && live.signature.1 == s.signature.1
                    && live.signature.2 > s.signature.2)
        };
        (live.key == s.key).then_some((tmp, matches))
    })
}

#[derive(Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Action {
    Upsert { human_prompt: String, started: f64 },
    Suppress { reason: &'static str },
    Unavailable { reason: &'static str },
}

#[derive(Serialize)]
struct Document {
    exchange_id: String,
    #[serde(flatten)]
    action: Action,
}

struct Exchange {
    started: f64,
    blocked: bool,
    words: i64,
}

fn exchange(db: &Connection, src: &str, id: &str) -> Result<Option<Exchange>> {
    Ok(db
        .query_row(
            "SELECT e.started,e.words,e.blocked!=0 OR EXISTS(SELECT 1 FROM exchanges other JOIN sources s ON s.src=other.src
           WHERE s.harness='codex' AND other.src=e.src AND other.blocked!=0 AND other.native_turn=e.native_turn AND e.native_turn!='')
         FROM exchanges e WHERE e.src=? AND e.id=?",
            [src, id],
            |r| {
                Ok(Exchange {
                    started: r.get(0)?,
                    words: r.get(1)?,
                    blocked: r.get(2)?,
                })
            },
        )
        .optional()?)
}

fn classify(db: &Connection, replay: Option<&(Connection, bool)>, src: &str, id: &str) -> Result<Action> {
    let elsewhere: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM exchanges e JOIN sources s ON s.src=e.src
         WHERE e.id=? AND s.active=1 AND s.src!=?)",
        [id, src],
        |r| r.get(0),
    )?;
    if elsewhere {
        return Ok(Action::Unavailable {
            reason: "ambiguous_exchange",
        });
    }
    let indexed = exchange(db, src, id)?;
    if indexed.as_ref().is_some_and(|row| row.blocked) {
        return Ok(Action::Suppress { reason: "privacy_filter" });
    }
    let Some((replay, same_version)) = replay else {
        return Ok(Action::Unavailable {
            reason: "source_unavailable",
        });
    };
    let reread = exchange(replay, src, id)?;
    if reread.as_ref().is_some_and(|row| row.blocked) {
        return Ok(Action::Suppress { reason: "privacy_filter" });
    }
    if !same_version {
        return Ok(Action::Unavailable { reason: "index_changed" });
    }
    let (Some(old), Some(new)) = (indexed.as_ref(), reread.as_ref()) else {
        return Ok(if indexed.is_none() && reread.is_none() {
            Action::Suppress {
                reason: "absent_from_verified_source",
            }
        } else {
            Action::Unavailable { reason: "index_changed" }
        });
    };
    if old.started != new.started || !new.started.is_finite() || old.words != new.words {
        return Ok(Action::Unavailable { reason: "index_changed" });
    }
    if new.words <= 0 {
        return Ok(Action::Suppress { reason: "no_human_prompt" });
    }
    let prompt: Option<String> = replay.query_row(
        "SELECT CASE WHEN length(cast(prompt AS BLOB))<=? THEN prompt END FROM exchanges WHERE src=? AND id=?",
        params![MAX_PROMPT_BYTES, src, id],
        |r| r.get(0),
    )?;
    Ok(match prompt {
        Some(human_prompt) if !human_prompt.trim().is_empty() => Action::Upsert {
            human_prompt,
            started: new.started,
        },
        _ => Action::Unavailable {
            reason: "prompt_unavailable_or_too_large",
        },
    })
}

#[derive(Default, Serialize)]
struct Counts {
    requested: usize,
    upsert: usize,
    suppress: usize,
    unavailable: usize,
}

#[derive(Serialize)]
struct Page {
    version: u8,
    session_id: String,
    harness: String,
    source_kind: &'static str,
    project: Option<String>,
    counts: Counts,
    documents: Vec<Document>,
}

fn prepare(db: &Connection, request: Request) -> Result<Page> {
    let (harness, hash) = request
        .session_id
        .split_once(':')
        .ok_or_else(|| Error::Value("Invalid parent session ID".into()))?;
    if !index::known_harness(harness) || !is_hash(hash) {
        return value("Invalid parent session ID");
    }
    let mut unique = HashSet::new();
    if request.exchange_ids.is_empty()
        || request.exchange_ids.len() > 64
        || request
            .exchange_ids
            .iter()
            .any(|id| !id.strip_prefix("e_").is_some_and(is_hash) || !unique.insert(id))
    {
        return value("History needs between 1 and 64 distinct exchange IDs");
    }
    let registered = source(db, &request.session_id)?.filter(|s| s.harness == harness);
    let replay = if let Some(s) = &registered {
        reread(
            s,
            &request.session_id,
            request.source,
            &request.exchange_ids,
            index::TextRead::Prompts,
        )
    } else {
        None
    };
    let mut counts = Counts {
        requested: request.exchange_ids.len(),
        ..Counts::default()
    };
    let mut documents = Vec::with_capacity(counts.requested);
    for id in request.exchange_ids {
        let action = match &registered {
            Some(s) => classify(db, replay.as_ref(), &s.key, &id)?,
            None => Action::Unavailable {
                reason: "session_unavailable",
            },
        };
        match &action {
            Action::Upsert { .. } => counts.upsert += 1,
            Action::Suppress { .. } => counts.suppress += 1,
            Action::Unavailable { .. } => counts.unavailable += 1,
        }
        documents.push(Document { exchange_id: id, action });
    }
    let project = registered
        .and_then(|s| s.project)
        .filter(|p| !p.is_empty() && p.len() <= 80 && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')));
    Ok(Page {
        version: 1,
        harness: harness.to_owned(),
        session_id: request.session_id,
        source_kind: "human_prompt",
        project,
        counts,
        documents,
    })
}

/// Each response describes one session from a consistent index snapshot. Read
/// the input before opening that snapshot so a blocked pipe cannot hold SQLite.
// spec[impl trail.event.vapor-text]
pub fn read(db: &Connection, input: impl Read, mut out: impl Write) -> Result<()> {
    let mut bytes = Vec::new();
    input.take((MAX_REQUEST_BYTES + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_REQUEST_BYTES {
        return value("History request exceeds 16 KiB");
    }
    let request = serde_json::from_slice(&bytes).map_err(|_| Error::Value("Invalid history document request".into()))?;
    let page = if db.is_autocommit() {
        let tx = db.unchecked_transaction()?;
        let page = prepare(&tx, request)?;
        tx.commit()?;
        page
    } else {
        prepare(db, request)?
    };
    serde_json::to_writer(&mut out, &page)?;
    writeln!(out)?;
    Ok(())
}
