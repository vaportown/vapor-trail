// Copyright (c) 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Grok Build rewrites its branch pointer and its usage receipts independently.
//! Open only the selected messages. The database also contains other branches,
//! private instructions, and context that never belong in a Trail exchange.

use super::{parse_timestamp_str, Decoder, Numbers, TOKEN_LIMIT};
use crate::error::{Error, Result};
use crate::index;
use rusqlite::{params, Connection, OpenFlags};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

const META_LIMIT: u64 = 64 << 10;
const RECEIPT_LIMIT: u64 = 8 << 20;
const CONTENT_LIMIT: usize = 32 << 20;
const MAX_MESSAGES: usize = 32_768;

fn invalid() -> Error {
    Error::Io(io::Error::new(
        io::ErrorKind::InvalidData,
        "Grok session data is incomplete or inconsistent",
    ))
}

fn uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

/// Keep the native ID and all companion paths inside one session directory.
pub(crate) fn session(path: &Path) -> Option<&str> {
    let dir = path.parent()?;
    let id = dir.file_name()?.to_str()?;
    if !path.ends_with("meta.json") || !dir.parent()?.ends_with("agent-host/sessions") || !uuid(id) {
        return None;
    }
    if path
        .ancestors()
        .skip(1)
        .take(4)
        .any(|p| !index::entry_metadata(p).is_ok_and(|m| m.is_dir()))
    {
        return None;
    }
    Some(id)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    schema_version: u32,
    origin: String,
    session_id: String,
    workspace_paths: Vec<String>,
    latest_root_blob_id_hex: String,
    updated_at_ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meter {
    session_id: String,
    turns: Vec<Turn>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Turn {
    turn_id: String,
    ended_at: String,
    started_at: Option<String>,
    model_calls: u64,
    #[serde(default)]
    model_usage: BTreeMap<String, Counts>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Counts {
    input_tokens: i64,
    output_tokens: i64,
    #[serde(default)]
    cached_read_tokens: i64,
    #[serde(default)]
    cache_creation_tokens: i64,
    reasoning_tokens: Option<i64>,
    model_calls: Option<u64>,
}

impl Counts {
    fn disjoint(&self) -> Result<Numbers> {
        let (input, read, write, output) = (
            self.input_tokens,
            self.cached_read_tokens,
            self.cache_creation_tokens,
            self.output_tokens,
        );
        if ![input, read, write, output].into_iter().all(|n| (0..=TOKEN_LIMIT).contains(&n)) || read + write > input {
            return Err(invalid());
        }
        Ok([
            Some(input - read - write),
            Some(read),
            Some(write),
            Some(output),
            self.reasoning_tokens.filter(|n| (0..=output).contains(n)),
            None,
            None,
        ])
    }
}

fn bounded(file: &mut File, limit: u64) -> Result<Vec<u8>> {
    let info = file.metadata()?;
    if !info.is_file() || info.len() > limit {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(0))?;
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != info.len() {
        return Err(invalid());
    }
    Ok(bytes)
}

fn meter(path: &Path) -> Result<Option<Vec<u8>>> {
    let path = path.with_file_name("usage.json");
    #[cfg(unix)]
    let file = index::open_replay_file(&path);
    #[cfg(windows)]
    let file = crate::windows::source(&path);
    match file {
        Ok(mut file) => bounded(&mut file, RECEIPT_LIMIT).map(Some),
        Err(e)
            if e.kind() == io::ErrorKind::NotFound && index::entry_metadata(&path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(_) => Err(invalid()),
    }
}

pub(crate) struct Snapshot {
    meta: Meta,
    usage: Option<Vec<u8>>,
    pub head: String,
    pub anchor: String,
}

impl Snapshot {
    pub(crate) fn read(path: &Path, file: &mut File) -> Result<Self> {
        let bytes = bounded(file, META_LIMIT)?;
        let meta: Meta = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        let hash = &meta.latest_root_blob_id_hex;
        if session(path) != Some(&meta.session_id)
            || meta.origin != "host-native"
            || meta.workspace_paths.is_empty()
            || meta.workspace_paths.iter().any(|p| p.trim().is_empty())
            || meta.schema_version != 1
            || hash.len() != 64
            || !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || meta.updated_at_ms >= 253_402_300_800_000
        {
            return Err(invalid());
        }
        let usage = meter(path)?;
        if usage.as_ref().is_some_and(Vec::is_empty) {
            return Err(invalid());
        }
        let head = format!("{:x}", Sha256::digest(&bytes));
        let anchor = format!("{:x}", Sha256::digest(usage.as_deref().unwrap_or_default()));
        Ok(Self { meta, usage, head, anchor })
    }

    pub(crate) fn verify(&self, path: &Path) -> Result<()> {
        if session(path) != Some(&self.meta.session_id) || meter(path)? != self.usage {
            return Err(invalid());
        }
        Ok(())
    }

    // Validate a replacement before the transaction removes the old calls.
    pub(crate) fn replay(&self, db: &Connection, src: &str, anchor: Option<&str>) -> Result<Replay<'_>> {
        let mut turns = BTreeMap::new();
        if let Some(bytes) = &self.usage {
            let meter: Meter = serde_json::from_slice(bytes).map_err(|_| invalid())?;
            if meter.session_id != self.meta.session_id {
                return Err(invalid());
            }
            for turn in meter.turns {
                let id = turn.request();
                if !uuid(id) || turn.model_calls < turn.model_usage.len() as u64 {
                    return Err(invalid());
                }
                // A repeated snapshot of the same request supersedes its failed attempt.
                turns.insert(id.to_owned(), turn);
            }
        }
        if anchor.is_some_and(|a| a != self.anchor) {
            if self.usage.is_none() {
                return Err(invalid());
            }
            // The file may be syntactically complete while earlier turns
            // are missing. Accept reordered receipts and corrected counts,
            // but keep the previous reading if a metered request vanished.
            let mut statement = db.prepare(
                "SELECT e.native_turn, count(*) FROM calls c JOIN exchanges e
                 ON c.src=e.src AND c.exchange_id=e.id WHERE c.src=? GROUP BY e.native_turn",
            )?;
            let mut rows = statement.query([src])?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let models: usize = row.get(1)?;
                if turns.get(&id).is_none_or(|turn| turn.model_usage.len() < models) {
                    return Err(invalid());
                }
            }
        }
        Ok(Replay { meta: &self.meta, turns })
    }
}

pub(crate) struct Replay<'a> {
    meta: &'a Meta,
    turns: BTreeMap<String, Turn>,
}

impl Replay<'_> {
    pub(crate) fn decode(self, path: &Path, dec: &mut Decoder<'_>) -> Result<i64> {
        let mut turns = self.turns;
        dec.meta("grok", Some(&Value::String(self.meta.session_id.clone())), "parent", None, None);
        // The source path only identifies a profile and a session. A Grok
        // session can include several workspaces. Keep only the decision.
        if self.meta.workspace_paths.iter().any(|p| super::MAIL_PATH.is_match(p)) {
            dec.s.insert("mail_path".into(), Value::Bool(true));
        }
        let mut count = 0;
        let mut seen = HashSet::new();
        let mut current: Option<Exchange> = None;
        messages(path, &self.meta.latest_root_blob_id_hex, |row| {
            if row["role"] == "user" {
                if let Some(exchange) = current.take() {
                    exchange.write(dec, turns.remove(&exchange.id), self.meta.updated_at_ms)?;
                    count += 1;
                }
                if let Some(exchange) = Exchange::request(&row) {
                    if !seen.insert(exchange.id.clone()) {
                        return Err(invalid());
                    }
                    current = Some(exchange);
                }
            } else if let Some(exchange) = &mut current {
                exchange.event(&row);
            }
            Ok(())
        })?;
        if let Some(exchange) = current {
            exchange.write(dec, turns.remove(&exchange.id), self.meta.updated_at_ms)?;
            count += 1;
        }
        // A native receipt can outlive a branch. Account for the work without
        // borrowing a prompt, reply, or completion from the selected branch.
        for (id, turn) in turns {
            Exchange { id, ..Default::default() }.write(dec, Some(turn), self.meta.updated_at_ms)?;
            count += 1;
        }
        Ok(count)
    }
}

impl Turn {
    fn request(&self) -> &str {
        self.turn_id
            .strip_prefix("failed:")
            .or_else(|| self.turn_id.strip_prefix("unfinished:"))
            .unwrap_or(&self.turn_id)
    }
}

#[derive(Default)]
struct Exchange {
    id: String,
    prompt: Option<String>,
    reply: Option<String>,
    tools: Vec<(Value, Option<Value>)>,
    unknown: bool,
}

fn text(content: &Value) -> Option<String> {
    let parts = content.as_array()?;
    let mut body = String::new();
    for part in parts {
        if part["type"] != "text" {
            return None;
        }
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(part["text"].as_str()?);
    }
    (!body.trim().is_empty()).then_some(body)
}

impl Exchange {
    /// A short handoff preserves its receipt and completion, but contributes
    /// no human query. Match the entire instruction written by Vapor.
    // spec[impl trail.event.vapor-text]
    fn words(&self) -> Option<&str> {
        let prompt = self.prompt.as_deref()?;
        if let Some((path, action)) = prompt.strip_prefix("Vapor handoff `").and_then(|s| s.split_once("`. ")) {
            if path.ends_with(".json")
                && !path.contains('`')
                && matches!(
                    action,
                    "Check progress. Resume unfinished active_prompt only." | "Recap the last final answer only."
                )
            {
                return Some("");
            }
        }
        Some(prompt)
    }

    fn request(row: &Value) -> Option<Self> {
        let id = row["providerOptions"]["cursor"]["requestId"].as_str()?;
        // The CLI appends the query to the same row as private reminders.
        // Only one complete text part can speak for the person.
        let mut prompts = row["content"].as_array()?.iter().filter_map(|part| {
            if part["type"] != "text" {
                return None;
            }
            part["text"]
                .as_str()?
                .strip_prefix("<user_query>\n")?
                .strip_suffix("\n</user_query>")
        });
        let prompt = prompts.next()?;
        if prompts.next().is_some() {
            return None;
        }
        (uuid(id) && !prompt.trim().is_empty()).then(|| Self {
            id: id.into(),
            prompt: Some(prompt.into()),
            ..Default::default()
        })
    }

    fn event(&mut self, row: &Value) {
        self.reply = None;
        match row["role"].as_str() {
            Some("assistant") if !self.unknown => {
                self.reply = text(&row["content"]);
                for part in row["content"].as_array().into_iter().flatten().filter(|p| p["type"] == "tool-call") {
                    self.tools.push((part["toolCallId"].clone(), Some(part["toolName"].clone())));
                }
            }
            Some("tool") => {
                for part in row["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| p["type"] == "tool-result")
                {
                    self.tools.push((part["toolCallId"].clone(), None));
                }
            }
            _ => self.unknown = true,
        }
    }

    fn write(&self, dec: &mut Decoder<'_>, turn: Option<Turn>, updated: u64) -> Result<()> {
        let stamp = |s: &str| {
            parse_timestamp_str(s)
                .filter(|n| n.is_finite() && (0.0..253402300800.0).contains(n))
                .ok_or_else(invalid)
        };
        let end = turn
            .as_ref()
            .map(|t| stamp(&t.ended_at))
            .transpose()?
            .unwrap_or(updated as f64 / 1000.);
        let start = turn
            .as_ref()
            .and_then(|t| t.started_at.as_deref())
            .map(stamp)
            .transpose()?
            .unwrap_or(end);
        if start > end {
            return Err(invalid());
        }
        dec.s.insert("turn".into(), Value::String(self.id.clone()));
        dec.exchange(Some(start), &self.id, self.words(), false)?;
        for (id, name) in &self.tools {
            dec.tool(Some(end), Some(id), name.as_ref(), name.is_none().then_some("returned"))?;
        }
        let Some(turn) = turn else { return Ok(()) };
        let status = if turn.turn_id.starts_with("failed:") {
            "failed"
        } else if turn.turn_id.starts_with("unfinished:") {
            "interrupted"
        } else if self.prompt.is_none() {
            "unattributed"
        } else if turn.model_calls > 0 && self.reply.is_some() {
            "completed"
        } else {
            "open"
        };
        dec.activity(Some(end), Some(status), self.reply.clone().filter(|_| status == "completed"))?;
        // A native turn can span multiple models. Use the per-model call
        // counts only when they account for every call on this turn.
        let calls = turn
            .model_usage
            .values()
            .try_fold(0_u64, |sum, row| sum.checked_add(row.model_calls.filter(|n| *n > 0)?));
        for (model, counts) in turn.model_usage {
            let single = match counts.model_calls {
                None => turn.model_calls == 1,
                Some(1) => calls == Some(turn.model_calls),
                _ => false,
            };
            let method = if single { "receipt" } else { "receipt_total" };
            if !crate::pricing::valid_receipt_model(&model) {
                return Err(invalid());
            }
            let id = format!("{}/{model}", self.id);
            dec.usage(
                Some(end),
                &id,
                Some(&Value::String(model)),
                Some(counts.disjoint()?),
                method,
                None,
                None,
                None,
            )?;
        }
        Ok(())
    }
}

fn messages(path: &Path, root_id: &str, mut visit: impl FnMut(Value) -> Result<()>) -> Result<()> {
    // Resolve OS aliases above the profile (e.g. /var on macOS) but leave
    // all client-owned components intact for SQLITE_OPEN_NOFOLLOW.
    let profile = path.ancestors().nth(4).ok_or_else(invalid)?;
    let relative = path.strip_prefix(profile).map_err(|_| invalid())?;
    let file = profile.canonicalize()?.join(relative).with_file_name("session.sqlite");
    let dir = file.parent().ok_or_else(invalid)?;
    if !index::entry_metadata(&file)?.is_file() {
        return Err(invalid());
    }
    for name in ["session.sqlite-wal", "session.sqlite-shm", "session.sqlite-journal"] {
        match index::entry_metadata(dir.join(name)) {
            Ok(m) if m.is_file() => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(invalid()),
        }
    }
    let db = Connection::open_with_flags(
        &file,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| invalid())?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN")
        .map_err(|_| invalid())?;
    let table: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='cursorDiskKV' AND type='table' AND rootpage>0) \
              AND EXISTS(SELECT 1 FROM pragma_index_list('cursorDiskKV') i \
                         JOIN pragma_index_info(i.name) c \
                         WHERE i.[unique]=1 AND i.partial=0 AND c.name='key' AND c.seqno=0 \
                           AND NOT EXISTS(SELECT 1 FROM pragma_index_info(i.name) WHERE seqno>0))",
            [],
            |r| r.get(0),
        )
        .map_err(|_| invalid())?;
    if !table {
        return Err(invalid());
    }
    let mut statement = db
        .prepare("SELECT value FROM cursorDiskKV WHERE key=? AND typeof(value)='blob' AND length(value)<=? LIMIT 1")
        .map_err(|_| invalid())?;
    let mut budget = CONTENT_LIMIT;
    let mut blob = |id: &str| -> Result<Vec<u8>> {
        let bytes: Vec<u8> = statement
            .query_row(params![format!("agentKv:blob:{id}"), budget.min(4 << 20) as i64], |r| r.get(0))
            .map_err(|_| invalid())?;
        budget = budget.checked_sub(bytes.len()).ok_or_else(invalid)?;
        if format!("{:x}", Sha256::digest(&bytes)) != id {
            return Err(invalid());
        }
        Ok(bytes)
    };
    // Each field 1 is a length-delimited SHA-256 address. The first two
    // messages supply the private system prompt and client context.
    let root = blob(root_id)?;
    let mut rest = root.as_slice();
    let mut count = 0;
    while rest.first() == Some(&10) {
        let field = rest.strip_prefix(&[10, 32]).ok_or_else(invalid)?;
        let hash = field.get(..32).ok_or_else(invalid)?;
        rest = &field[32..];
        count += 1;
        if count > MAX_MESSAGES {
            return Err(invalid());
        }
        if count <= 2 {
            continue;
        }
        let id = hash.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let bytes = blob(&id)?;
        visit(serde_json::from_slice(&bytes).map_err(|_| invalid())?)?;
    }
    if count < 2 {
        return Err(invalid());
    }
    Ok(())
}
