// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Select the human request and final reply for one finished parent turn.
//! The caller applies host consent and secret filtering before model dispatch.

use super::{indexed, media};
use crate::error::{value, Error, Result};
use crate::{history, index};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::PathBuf;

const MAX_TEXT: usize = 64 * 1024;
const MAX_SEGMENTS: usize = 32;
// A status must name every member for per-exchange withdrawal. At 29 serialized
// bytes per ID, this leaves over 5 KiB for metadata in the host's 64 KiB pipe.
const MAX_STATUS_SEGMENTS: usize = 2048;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    session_id: String,
    exchange_id: String,
    source: Option<PathBuf>,
    expected_revision: Option<String>,
    #[serde(default)]
    metadata_only: bool,
    #[serde(default)]
    terminal_status: bool,
    #[serde(skip)]
    attachment_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachmentRequest {
    session_id: String,
    exchange_id: String,
    source: Option<PathBuf>,
    expected_revision: String,
    attachment_id: String,
}

#[derive(Serialize)]
struct Segment {
    prompt: Option<String>,
    final_reply: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<media::Reference>,
}

fn unavailable(reason: &str) -> Value {
    json!({"action":"unavailable","reason":reason})
}

fn digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn project(db: &Connection, request: Request) -> Result<Value> {
    let (harness, native) = request.session_id.split_once(':').unwrap_or_default();
    if !matches!(harness, "claude" | "codex" | "antigravity")
        || !history::is_hash(native)
        || !request.exchange_id.strip_prefix("e_").is_some_and(history::is_hash)
        || request.expected_revision.as_deref().is_some_and(|s| !digest(s))
    {
        return value("Invalid summary source reference");
    }
    let sid = &request.session_id;
    let id = &request.exchange_id;
    let Some(source) = history::source(db, sid)?.filter(|s| s.harness == harness) else {
        return Ok(unavailable("session_unavailable"));
    };
    let groups = match indexed::groups(db, sid) {
        Ok(groups) => groups,
        Err(Error::Value(_)) => return Ok(unavailable("ambiguous_or_incomplete_source")),
        Err(e) => return Err(e),
    };
    let Some(ordinal) = groups.iter().position(|group| group.id == *id) else {
        return Ok(unavailable("unknown_or_noncanonical_turn"));
    };
    let group = &groups[ordinal];
    if group.blocked {
        return Ok(json!({"action":"suppress","reason":"privacy_filter"}));
    }
    if groups[..=ordinal].iter().any(|g| g.unfinished || g.outcome.is_none()) {
        return Ok(unavailable("unfinished_turn"));
    }
    // Preserve failed and interrupted positions in the verified prefix. No
    // result from either position can supply text or attachment bytes.
    let status_only = request.metadata_only && request.terminal_status && request.attachment_id.is_none();
    if !status_only && !matches!(group.outcome, Some("Completed" | "Inferred")) {
        return Ok(unavailable("turn_not_completed"));
    }
    let limit = if status_only { MAX_STATUS_SEGMENTS } else { MAX_SEGMENTS };
    if group.members.len() > limit {
        return Ok(unavailable("turn_too_large"));
    }
    let mode = index::TextRead::Turn(
        request
            .attachment_id
            .as_deref()
            .map_or(media::Read::References, media::Read::Payload),
    );
    let Some((replay, same_source)) = history::reread(&source, sid, request.source, &group.members, mode) else {
        return Ok(unavailable("source_unavailable"));
    };
    let reread = indexed::groups(&replay, sid)?;
    let Some(live) = reread.get(ordinal).filter(|g| g.id == *id) else {
        return Ok(unavailable("index_changed"));
    };
    if live.blocked {
        return Ok(json!({"action":"suppress","reason":"privacy_filter"}));
    }
    if !same_source
        || !groups[..=ordinal]
            .iter()
            .zip(&reread)
            .all(|(old, new)| matches_replay(harness, old, new))
    {
        return Ok(unavailable("index_changed"));
    }

    let report = render_turn(
        &mut TurnReader::new(&replay)?,
        &source,
        sid,
        &reread,
        ordinal,
        request.expected_revision.as_deref(),
        if status_only {
            Projection::Status
        } else if request.metadata_only {
            Projection::Metadata
        } else {
            Projection::Content
        },
    )?;
    if let (Some(attachment_id), Some(revision)) = (&request.attachment_id, &request.expected_revision) {
        if report["action"] == "verified" {
            return media::resolve(&replay, &group.members, attachment_id, revision);
        }
    }
    Ok(report)
}

// Antigravity can mark even a failed planner response as final. The
// replay may downgrade an indexed result to a text-free terminal status.
fn matches_replay(harness: &str, indexed: &indexed::Group, live: &indexed::Group) -> bool {
    live.id == indexed.id
        && live.members == indexed.members
        && !live.unfinished
        && (live.outcome == indexed.outcome || (harness == "antigravity" && matches!(live.outcome, Some("Failed" | "Interrupted"))))
}

#[derive(PartialEq, Eq)]
enum Projection {
    Content,
    Metadata,
    Status,
}

// Bind a status-only revision to every byte of an oversized turn. Borrow the
// text from the protected replay, without copying it into segments or JSON.
// Each media ID already covers its exchange, type, label and captured bytes.
fn oversized_digest(
    replay: &Connection,
    source: &history::Source,
    group: &indexed::Group,
    require_reply: bool,
) -> Result<Option<[u8; 32]>> {
    let mut text = replay.prepare("SELECT prompt,final FROM exchanges WHERE src=? AND id=?")?;
    let mut media = replay.prepare("SELECT id FROM reply_media WHERE exchange=? ORDER BY rowid")?;
    let mut content = Sha256::new();
    let mut has_reply = false;
    for member in &group.members {
        let mut rows = text.query(params![source.key, member])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        for column in 0..2 {
            let Ok(value) = row.get_ref(column)?.as_str_or_null() else {
                return Ok(None);
            };
            if let Some(s) = value {
                has_reply |= column == 1 && !s.trim().is_empty();
                content.update((s.len() as u64).to_be_bytes());
                content.update(s.as_bytes());
            } else {
                content.update(u64::MAX.to_be_bytes());
            }
        }
        let mut attachments = media.query([member])?;
        while let Some(reference) = attachments.next()? {
            let id: String = reference.get(0)?;
            if !digest(&id) {
                return Ok(None);
            }
            has_reply = true;
            content.update([1]);
            content.update(id.as_bytes());
        }
        content.update([0]);
    }
    if require_reply && !has_reply {
        return Ok(None);
    }
    Ok(Some(content.finalize().into()))
}

// Prepare once per protected replay. Every turn still reads its current rows.
struct TurnReader<'db> {
    replay: &'db Connection,
    segments: rusqlite::Statement<'db>,
    attachments: rusqlite::Statement<'db>,
}

impl<'db> TurnReader<'db> {
    fn new(replay: &'db Connection) -> Result<Self> {
        let segments = replay.prepare(
            "SELECT started,coalesce(length(cast(prompt AS BLOB)),0)+coalesce(length(cast(final AS BLOB)),0),
             prompt,final,n.digest FROM exchanges e LEFT JOIN summary_prompts n ON n.exchange=e.id AND n.notice WHERE e.src=? AND e.id=?",
        )?;
        Ok(Self {
            replay,
            segments,
            attachments: media::select_references(replay)?,
        })
    }
}

fn render_turn(
    reader: &mut TurnReader<'_>,
    source: &history::Source,
    sid: &str,
    groups: &[indexed::Group],
    ordinal: usize,
    expected: Option<&str>,
    read: Projection,
) -> Result<Value> {
    let metadata_only = read != Projection::Content;
    let group = &groups[ordinal];
    let id = &group.id;
    let mut segments = Vec::new();
    let mut notices = Vec::new();
    let mut has_prompt = false;
    let mut total = 0;
    let mut attachment_count = 0;
    let mut first = None;
    let mut oversized = group.members.len() > MAX_SEGMENTS;
    for member in &group.members {
        let mut rows = reader.segments.query(params![source.key, member])?;
        let Some(row) = rows.next()? else {
            return Ok(unavailable("index_changed"));
        };
        let started: f64 = row.get(0)?;
        if !started.is_finite() || !(0.0..i64::MAX as f64).contains(&started) {
            return Ok(unavailable("invalid_timestamp"));
        }
        first.get_or_insert(started as u64);
        let Ok(prompt) = row.get_ref(2)?.as_str_or_null() else {
            return Ok(unavailable("incomplete_text"));
        };
        has_prompt |= prompt.is_some_and(|s| !s.trim().is_empty());
        if let Some(notice) = row.get::<_, Option<Vec<u8>>>(4)? {
            notices.push(notice);
        }
        if oversized {
            // The separate digest below streams all members, including this one.
            continue;
        }
        total += row.get::<_, usize>(1)?;
        let attachments = media::references(&mut reader.attachments, member)?;
        attachment_count += attachments.len();
        if total > MAX_TEXT || attachment_count > media::MAX_ATTACHMENTS {
            if read != Projection::Status {
                return Ok(unavailable("turn_too_large"));
            }
            oversized = true;
            continue;
        }
        segments.push(Segment {
            prompt: row.get(2)?,
            final_reply: row.get(3)?,
            attachments,
        });
    }
    let terminal = matches!(group.outcome, Some("Failed" | "Interrupted"));
    let notice = !terminal && !has_prompt && notices.len() == group.members.len();
    if (terminal || notice) && read != Projection::Status {
        return Ok(unavailable("turn_not_completed"));
    }
    let require_reply = !terminal && !notice;
    if require_reply && !has_prompt {
        return Ok(unavailable("incomplete_text"));
    }
    if !oversized
        && require_reply
        && !segments
            .iter()
            .any(|s| s.final_reply.as_ref().is_some_and(|v| !v.trim().is_empty()) || !s.attachments.is_empty())
    {
        return Ok(unavailable("incomplete_text"));
    }
    let previous = ordinal.checked_sub(1).map(|n| groups[n].id.as_str());
    let bytes = if oversized {
        let Some(proof) = oversized_digest(reader.replay, source, group, require_reply)? else {
            return Ok(unavailable("incomplete_text"));
        };
        serde_json::to_vec(&(
            "oversized-turn-v1",
            sid,
            id,
            ordinal,
            previous,
            first,
            &group.members,
            group.outcome,
            proof,
        ))?
    } else {
        serde_json::to_vec(&(
            "turn-source-v1",
            sid,
            id,
            ordinal,
            previous,
            first,
            &group.members,
            group.outcome,
            &segments,
        ))?
    };
    let mut hash = Sha256::new();
    if notice {
        hash.update(b"notice-v1");
        for digest in notices {
            hash.update(digest);
        }
    }
    hash.update(bytes);
    let revision = format!("{:x}", hash.finalize());
    if let Some(expected) = expected {
        return Ok(if expected == revision {
            json!({"action":"verified","revision":revision})
        } else {
            unavailable("revision_changed")
        });
    }
    let mut report = json!({"action":"ready","session_id":sid,"exchange_id":id,"source_revision":revision,
        "turn":ordinal+1,"member_exchange_ids":group.members,"previous_exchange_id":previous,"started_at_secs":first,"status":group.outcome});
    if group.outcome == Some("Inferred") {
        report["status"] = json!("Completed");
    }
    if notice {
        report["action"] = json!("terminal");
        report["status"] = json!("Notice");
    } else if terminal {
        report["action"] = json!("terminal");
    } else if oversized {
        report["action"] = json!("oversized");
    } else if !metadata_only {
        report["segments"] = serde_json::to_value(segments)?;
    }
    Ok(report)
}

/// Return only the requested turn's selected text through the caller's local pipe.
pub fn read(db: &Connection, input: impl Read, out: impl Write) -> Result<()> {
    read_request(db, input, out, false)
}

/// Read one captured payload only after checking the revision of the whole turn.
pub fn attachment(db: &Connection, input: impl Read, out: impl Write) -> Result<()> {
    read_request(db, input, out, true)
}

fn read_request(db: &Connection, input: impl Read, mut out: impl Write, attachment: bool) -> Result<()> {
    let mut bytes = Vec::new();
    input.take(16_385).read_to_end(&mut bytes)?;
    if bytes.len() > 16_384 {
        return value("Summary source request exceeds 16 KiB");
    }
    let request = if attachment {
        let content: AttachmentRequest = serde_json::from_slice(&bytes).map_err(|_| Error::Value("Invalid attachment request".into()))?;
        if !digest(&content.attachment_id) {
            return value("Invalid attachment reference");
        }
        Request {
            session_id: content.session_id,
            exchange_id: content.exchange_id,
            source: content.source,
            expected_revision: Some(content.expected_revision),
            metadata_only: true,
            terminal_status: false,
            attachment_id: Some(content.attachment_id),
        }
    } else {
        serde_json::from_slice(&bytes).map_err(|_| Error::Value("Invalid summary source request".into()))?
    };
    let report = if db.is_autocommit() {
        let tx = db.unchecked_transaction()?;
        let report = project(&tx, request)?;
        tx.commit()?;
        report
    } else {
        project(db, request)?
    };
    serde_json::to_writer(&mut out, &report)?;
    writeln!(out)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prefix {
    session_id: String,
    source: Option<PathBuf>,
    revisions: Vec<Revision>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    exchange_id: String,
    expected_revision: String,
}

fn verify_prefix(db: &Connection, prefix: Prefix) -> Result<Value> {
    let sid = &prefix.session_id;
    let (harness, native) = sid.split_once(':').unwrap_or_default();
    if !matches!(harness, "claude" | "codex" | "antigravity")
        || !history::is_hash(native)
        || prefix.revisions.is_empty()
        || prefix.revisions.len() > 8192
        || prefix
            .revisions
            .iter()
            .any(|r| !r.exchange_id.strip_prefix("e_").is_some_and(history::is_hash) || !digest(&r.expected_revision))
    {
        return value("Invalid summary source prefix");
    }
    let Some(source) = history::source(db, sid)?.filter(|s| s.harness == harness) else {
        return Ok(unavailable("session_unavailable"));
    };
    let groups = match indexed::groups(db, sid) {
        Ok(groups) => groups,
        Err(Error::Value(_)) => return Ok(unavailable("ambiguous_or_incomplete_source")),
        Err(e) => return Err(e),
    };
    let Some(selected) = groups.get(..prefix.revisions.len()) else {
        return Ok(unavailable("index_changed"));
    };
    let mut ids = Vec::new();
    for (group, expected) in selected.iter().zip(&prefix.revisions) {
        if group.id != expected.exchange_id
            || group.blocked
            || group.unfinished
            || !matches!(group.outcome, Some("Completed" | "Inferred" | "Failed" | "Interrupted"))
            || group.members.len() > MAX_STATUS_SEGMENTS
        {
            return Ok(unavailable("source_changed_or_withheld"));
        }
        ids.extend(group.members.iter().cloned());
    }
    // File descriptor identity and native membership must agree for the entire
    // prefix in one replay. An exchange ID can survive an in-place text rewrite.
    let Some((replay, true)) = history::reread(&source, sid, prefix.source, &ids, index::TextRead::Turn(media::Read::References)) else {
        return Ok(unavailable("source_unavailable"));
    };
    let live = indexed::groups(&replay, sid)?;
    let mut reader = TurnReader::new(&replay)?;
    for (n, (group, expected)) in selected.iter().zip(&prefix.revisions).enumerate() {
        let Some(now) = live.get(n) else {
            return Ok(unavailable("index_changed"));
        };
        if now.blocked || !matches_replay(harness, group, now) {
            return Ok(unavailable("source_changed_or_withheld"));
        }
        let row = render_turn(
            &mut reader,
            &source,
            sid,
            &live,
            n,
            Some(&expected.expected_revision),
            Projection::Status,
        )?;
        if row["action"] != "verified" {
            return Ok(row);
        }
    }
    Ok(json!({"action":"verified","count":selected.len()}))
}

/// Verify every published turn revision in a chapter prefix in one protected
/// native transcript replay and return only the verdict and length.
// spec[impl session.timeline.not-stored]
pub fn verify(db: &Connection, input: impl Read, mut out: impl Write) -> Result<()> {
    const MAX: u64 = 2 * 1024 * 1024;
    let mut bytes = Vec::new();
    input.take(MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX {
        return value("Summary revision prefix exceeds 2 MiB");
    }
    let request = serde_json::from_slice(&bytes).map_err(|_| Error::Value("Invalid summary revision request".into()))?;
    let answer = if db.is_autocommit() {
        let tx = db.unchecked_transaction()?;
        let answer = verify_prefix(&tx, request)?;
        tx.commit()?;
        answer
    } else {
        verify_prefix(db, request)?
    };
    serde_json::to_writer(&mut out, &answer)?;
    writeln!(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_reuses_statements_and_reads_each_current_segment() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(index::SCHEMA).unwrap();
        media::initialize(&db).unwrap();
        let sid = "claude:111111111111111111111111";
        db.execute(
            "INSERT INTO sources(src,harness,sid,kind,dev,inode,mtime,size,active)
             VALUES('s','claude',?,'parent','0','0','0',0,1)",
            [sid],
        )
        .unwrap();
        db.execute_batch(
            "INSERT INTO exchanges(src,id,started,ended,status,prompt,final) VALUES
             ('s','e_111111111111111111111111',1,2,'completed','One','First'),
             ('s','e_222222222222222222222222',3,4,'completed','Two','Last');",
        )
        .unwrap();
        let source = history::source(&db, sid).unwrap().unwrap();
        let groups = indexed::groups(&db, sid).unwrap();
        let mut reader = TurnReader::new(&db).unwrap();
        let mut read = |n, expected| render_turn(&mut reader, &source, sid, &groups, n, expected, Projection::Status).unwrap();
        let first = read(0, None);
        let last = read(1, None);
        let revision = last["source_revision"].as_str().unwrap();
        assert_eq!(read(1, Some(revision)), json!({"action":"verified","revision":revision}));
        db.execute("UPDATE exchanges SET final='Edit' WHERE id=?", [&groups[1].id]).unwrap();
        assert_eq!(read(1, Some(revision)), unavailable("revision_changed"));
        assert_eq!(read(0, first["source_revision"].as_str())["action"], "verified");
        assert_eq!(reader.segments.get_status(rusqlite::StatementStatus::Run), 5);
        assert_eq!(reader.attachments.get_status(rusqlite::StatementStatus::Run), 5);
    }
}
