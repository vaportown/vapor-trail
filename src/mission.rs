// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Measure wrapper-identified session families. Only a closed pass can settle.

use crate::db;
use crate::error::{value, Error, Result};
use crate::index;
use crate::parser::{key, session_key};
use crate::pricing::PriceBasis;
use crate::py::{self, object};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const DELEGATES: [&str; 4] = ["agent", "task", "spawn_agent", "fork_agent"];
const MAX_SOURCES: usize = 4096;
const MAX_I63: i64 = i64::MAX;

/// Why a Mission receipt has no fuel figure. The receipt prints `{"microfuel": null,
/// "reason": NAME}`; the names form a closed set that callers can match on.
///
/// The reason is the first check that fails, in this order: each source in manifest
/// order (`UnsupportedSource`, from the path alone and before the file is read,
/// including a Claude Code session's `subagents` folder; then `SessionMismatch`,
/// `IncompleteSource`), then the session
/// family (`FamilyMismatch`, `IncompleteSource`, `SessionWithoutExchange`), then the
/// exchanges (`BlockedExchange`, `ExchangeBeforeStart`, `OpenExchange`, each over all
/// exchanges), then `MissingWorker`, then the calls (`UnpricedCall`,
/// `UnmeteredExchange`, `FuelOutOfRange`). A manifest that is not a receipt request,
/// or a source that Trail refuses to index, exits with an error on stderr instead.
// spec[impl trail.settle.final]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsettled {
    /// A source names a harness Trail does not read, an invalid session ID, or a path
    /// that is not that harness's session file, or a Claude Code session's `subagents`
    /// folder is behind a link.
    UnsupportedSource,
    /// The indexed file is not the active parent session the source names.
    SessionMismatch,
    /// A session file has a skipped line or was still growing when Trail read it.
    IncompleteSource,
    /// The worker sessions linked to the parents differ from the files Trail read.
    FamilyMismatch,
    /// A session started more workers than Trail found transcripts for.
    MissingWorker,
    /// A session in the family has no exchange.
    SessionWithoutExchange,
    /// An exchange is withheld because it touched recognized mail.
    BlockedExchange,
    /// An exchange started before the Mission pass.
    ExchangeBeforeStart,
    /// An exchange has not finished.
    OpenExchange,
    /// A model call has no reference price, for example under an unknown model.
    UnpricedCall,
    /// An exchange has no metered model call.
    UnmeteredExchange,
    /// The calls priced to zero fuel or past the 63-bit microfuel range.
    FuelOutOfRange,
}

impl Unsettled {
    pub const ALL: [Unsettled; 12] = [
        Unsettled::UnsupportedSource,
        Unsettled::SessionMismatch,
        Unsettled::IncompleteSource,
        Unsettled::FamilyMismatch,
        Unsettled::MissingWorker,
        Unsettled::SessionWithoutExchange,
        Unsettled::BlockedExchange,
        Unsettled::ExchangeBeforeStart,
        Unsettled::OpenExchange,
        Unsettled::UnpricedCall,
        Unsettled::UnmeteredExchange,
        Unsettled::FuelOutOfRange,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Unsettled::UnsupportedSource => "unsupported_source",
            Unsettled::SessionMismatch => "session_mismatch",
            Unsettled::IncompleteSource => "incomplete_source",
            Unsettled::FamilyMismatch => "family_mismatch",
            Unsettled::MissingWorker => "missing_worker",
            Unsettled::SessionWithoutExchange => "session_without_exchange",
            Unsettled::BlockedExchange => "blocked_exchange",
            Unsettled::ExchangeBeforeStart => "exchange_before_start",
            Unsettled::OpenExchange => "open_exchange",
            Unsettled::UnpricedCall => "unpriced_call",
            Unsettled::UnmeteredExchange => "unmetered_exchange",
            Unsettled::FuelOutOfRange => "fuel_out_of_range",
        }
    }
}

/// Only a final receipt carries the `microfuel` field read by Vapor for settlement.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Reading {
    Final,
    Live,
}

static DATED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/sessions/(\d{4})/(\d{2})/(\d{2})\z").unwrap());

fn delegated(db: &Connection, src: &str) -> Result<bool> {
    let found: Option<i64> = db
        .query_row(
            "SELECT 1 FROM tools WHERE src=? AND lower(name) IN (?,?,?,?) LIMIT 1",
            params![src, DELEGATES[0], DELEGATES[1], DELEGATES[2], DELEGATES[3]],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

#[cfg(windows)]
pub fn resolve(p: &Path) -> PathBuf {
    // A missing worker directory is normal. A redirected one is not a source.
    match index::path_metadata(p) {
        Ok(_) => index::absolute(p),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => index::absolute(p),
        Err(_) => PathBuf::new(),
    }
}

/// `Path.resolve()` without `strict`: resolve the longest existing prefix.
#[cfg(unix)]
pub fn resolve(p: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(p) {
        return real;
    }
    match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => resolve(parent).join(name),
        _ => index::absolute(p),
    }
}

/// The local calendar day of a Unix timestamp, as days since 1970-01-01.
fn local_day(t: i64) -> i64 {
    // SAFETY: localtime_r writes only into the provided struct.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let time: libc::time_t = t as libc::time_t;
    #[cfg(unix)]
    let ok = unsafe { !libc::localtime_r(&time, &mut tm).is_null() };
    #[cfg(windows)]
    // SAFETY: Both pointers reference initialized values of the matching CRT types.
    let ok = unsafe { libc::localtime_s(&mut tm, &time) == 0 };
    if !ok {
        return t.div_euclid(86400);
    }
    let text = format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday);
    crate::parser::date_ordinal_days(&text).unwrap_or(t.div_euclid(86400))
}

fn mtime(p: &Path) -> Result<i64> {
    // date.fromtimestamp(st_mtime) truncates toward the containing second.
    let time = index::path_metadata(p)?.modified()?;
    Ok(match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_secs() as i64,
        Err(before) => -(before.duration().as_secs() as i64) - i64::from(before.duration().subsec_nanos() != 0),
    })
}

/// Codex worker transcripts that descend from `root`, found near the parent transcript.
pub fn codex_workers(path: &Path, root: &str) -> Result<Vec<PathBuf>> {
    // Dispatch usually completes inside a dated Codex directory. A pass crossing
    // midnight also checks each intervening day. Never scan the full profile.
    let directory = path.parent().unwrap_or(Path::new("/")).to_path_buf();
    let text = index::path_str(&directory);
    #[cfg(windows)]
    let text = text.replace('\\', "/");
    let directories: Vec<PathBuf> = match DATED.captures(&text) {
        Some(c) => {
            let day = format!("{}-{}-{}", &c[1], &c[2], &c[3]);
            let Some(first) = crate::parser::date_ordinal_days(&day) else {
                return value(format!("invalid date: {day}"));
            };
            let last = first.max(local_day(mtime(path)?) + 1);
            if last - first > 32 {
                return value("Mission transcript spans more than 32 days");
            }
            let sessions = directory.ancestors().nth(3).unwrap_or(Path::new("/")).to_path_buf();
            (0..=last - first)
                .map(|i| {
                    let (y, m, d) = crate::parser::civil_from_days(first + i);
                    sessions.join(format!("{y:04}/{m:02}/{d:02}"))
                })
                .collect()
        }
        None => vec![directory],
    };
    let mut children: HashMap<String, Vec<(String, PathBuf)>> = HashMap::new();
    let mut count = 0usize;
    for folder in &directories {
        for candidate in index::discover("codex", folder) {
            count += 1;
            if count > 8192 {
                return value("Mission worker discovery limit reached");
            }
            if candidate == path || resolve(&candidate) != candidate || !index::entry_metadata(&candidate)?.is_file() {
                continue;
            }
            let mut raw = Vec::new();
            #[cfg(unix)]
            let file = index::open_replay_file(&candidate)?;
            #[cfg(windows)]
            let file = {
                let file = crate::windows::source(&candidate)?;
                crate::windows::Revision::read(&file)?;
                file
            };
            if !file.metadata()?.is_file() {
                continue;
            }
            BufReader::new(file).take(65537).read_until(b'\n', &mut raw)?;
            if raw.len() > 65536 {
                continue;
            }
            let Ok(header) = serde_json::from_slice::<Value>(&raw) else {
                continue;
            };
            let Some(header) = header.as_object() else { continue };
            if header.get("type").and_then(Value::as_str) != Some("session_meta") {
                continue;
            }
            let Some(meta) = header.get("payload").and_then(Value::as_object) else {
                continue;
            };
            let ident = meta.get("id").cloned().unwrap_or(Value::Null);
            let mut parent = meta.get("parent_thread_id").cloned().unwrap_or(Value::Null);
            let source = meta.get("source");
            let empty = Value::Object(Default::default());
            let spawned = match source {
                Some(Value::Object(s)) => s.get("subagent").cloned().unwrap_or(empty.clone()),
                _ => empty.clone(),
            };
            let nested = match &spawned {
                Value::Object(s) => s.get("thread_spawn").cloned().unwrap_or(empty.clone()),
                _ => empty.clone(),
            };
            if !py::truthy(&parent) {
                if let Value::Object(n) = &nested {
                    parent = n.get("parent_thread_id").cloned().unwrap_or(Value::Null);
                }
            }
            if let (Value::String(ident), Value::String(parent)) = (ident, parent) {
                children.entry(parent).or_default().push((ident, candidate));
            }
        }
    }
    let mut out = Vec::new();
    let mut queue = vec![root.to_owned()];
    let mut seen: HashSet<String> = HashSet::from([root.to_owned()]);
    while let Some(next) = queue.pop() {
        for (ident, candidate) in children.get(&next).into_iter().flatten() {
            out.push(candidate.clone());
            if seen.insert(ident.clone()) {
                queue.push(ident.clone());
            }
        }
    }
    Ok(out)
}

fn field<'a>(m: &'a serde_json::Map<String, Value>, k: &str) -> Result<&'a Value> {
    m.get(k).ok_or_else(|| Error::Key(k.to_owned()))
}

fn path_of(v: &Value) -> Result<PathBuf> {
    match v {
        Value::String(s) => Ok(index::normalize(Path::new(s))),
        other => Err(Error::Type(format!(
            "expected str, bytes or os.PathLike object, not {}",
            match other {
                Value::Null => "NoneType",
                Value::Bool(_) => "bool",
                Value::Number(n) if n.is_f64() => "float",
                Value::Number(_) => "int",
                Value::Array(_) => "list",
                Value::Object(_) => "dict",
                Value::String(_) => "str",
            }
        ))),
    }
}

fn file_name_is(p: Option<&Path>, name: &str) -> bool {
    p.and_then(Path::file_name).is_some_and(|n| n == name)
}

pub fn receipt(db: &Connection, manifest: &Value) -> Result<Value> {
    measure(db, manifest, Reading::Final)
}

pub(crate) fn measure(db: &Connection, manifest: &Value, reading: Reading) -> Result<Value> {
    // Use distinct wire fields even when the amount is unknown. A live reading
    // must never look like a receipt to a caller collecting the final charge.
    let amount = match reading {
        Reading::Final => "microfuel",
        Reading::Live => "observed_microfuel",
    };
    let unsettled = |reason: Unsettled| object([(amount, Value::Null), ("reason", Value::String(reason.as_str().into()))]);
    let Some(manifest) = manifest.as_object() else {
        return value("Expected a Mission receipt object");
    };
    let roots = field(manifest, "sources")?;
    let started = field(manifest, "started_at_secs")?;
    let roots = match roots.as_array() {
        Some(r) if (1..=128).contains(&r.len()) => r,
        _ => return value("Expected 1 to 128 native session receipts"),
    };
    let started = match started.as_i64() {
        Some(s) if py::is_int(started) && s >= 0 => s,
        _ => return value("Invalid pass start"),
    };
    let mut root_ids: HashSet<String> = HashSet::new();
    let mut refreshed: HashSet<String> = HashSet::new();
    let mut ignored_worker = false;
    for root in roots {
        let Some(root) = root.as_object() else {
            return value("Invalid Mission source");
        };
        let harness = field(root, "harness")?;
        let ident = field(root, "id")?;
        let path = path_of(field(root, "path")?)?;
        let harness = match harness.as_str() {
            Some(h) if index::known_harness(h) => h,
            _ => return Ok(unsettled(Unsettled::UnsupportedSource)),
        };
        let ident = match ident.as_str() {
            Some(i) if (1..=128).contains(&i.chars().count()) => i,
            _ => return Ok(unsettled(Unsettled::UnsupportedSource)),
        };
        if !path.is_absolute()
            || resolve(&path) != path
            || !index::path_metadata(&path).is_ok_and(|m| m.is_file())
            || if harness == "grok" {
                crate::parser::grok::session(&path) != Some(ident)
            } else {
                path.extension().is_none_or(|e| e != "jsonl")
            }
        {
            return Ok(unsettled(Unsettled::UnsupportedSource));
        }
        if path.file_name().is_some_and(|n| n == ".jsonl") {
            return Ok(unsettled(Unsettled::UnsupportedSource));
        }
        if harness == "antigravity"
            && (!file_name_is(Some(&path), "transcript.jsonl")
                || !file_name_is(path.parent(), "logs")
                || !file_name_is(path.parent().and_then(Path::parent), ".system_generated")
                || index::native_agy(&path) != ident)
        {
            return Ok(unsettled(Unsettled::UnsupportedSource));
        }
        // Claude places a session's worker transcripts beside its parent transcript. The
        // folder is checked with the path, before anything is read.
        let children = path.with_extension("").join("subagents");
        if harness == "claude" && resolve(&children) != children {
            return Ok(unsettled(Unsettled::UnsupportedSource));
        }
        if !index::sync_receipt_file(db, harness, &path)? {
            return Ok(unsettled(Unsettled::UnsupportedSource));
        }
        let path_text = index::path_str(&path);
        let source_key = key(&[harness, &path_text]);
        refreshed.insert(source_key.clone());
        let original = db::first(
            db,
            "SELECT sid,kind,skipped,size,cursor,active FROM sources WHERE src=?",
            [&source_key],
        )?;
        let expected = session_key(harness, ident);
        let Some(original) = original else {
            return Ok(unsettled(Unsettled::SessionMismatch));
        };
        let get = |k: &str| original.get(k).cloned().unwrap_or(Value::Null);
        if !py::truthy(&get("active")) || get("sid").as_str() != Some(expected.as_str()) || get("kind").as_str() != Some("parent") {
            return Ok(unsettled(Unsettled::SessionMismatch));
        }
        if py::truthy(&get("skipped")) || !py::eq(&get("size"), &get("cursor")) {
            return Ok(unsettled(Unsettled::IncompleteSource));
        }
        root_ids.insert(expected.clone());
        let workers = if harness == "claude" {
            index::discover(harness, &children)
        } else if harness == "codex" {
            let spawned = delegated(db, &source_key)? || {
                let found: Option<i64> = db
                    .query_row("SELECT 1 FROM sources WHERE parent=? AND active=1 LIMIT 1", [&expected], |r| {
                        r.get(0)
                    })
                    .optional()?;
                found.is_some()
            };
            if !spawned {
                continue;
            }
            codex_workers(&path, ident)?
        } else {
            continue;
        };
        for worker in workers {
            if index::sync_receipt_file(db, harness, &worker)? {
                refreshed.insert(key(&[harness, &index::path_str(&worker)]));
            } else {
                // Finish checking the manifest before reporting a family error.
                ignored_worker = true;
            }
        }
    }
    if ignored_worker {
        return Ok(unsettled(Unsettled::FamilyMismatch));
    }
    db.execute_batch("BEGIN")?;
    // Trail's normal indexer also discovers Codex workers by their native parent ID.
    // Explicit recursion excludes unrelated sessions on the same account or in the same cwd.
    let mut sorted_roots: Vec<&String> = root_ids.iter().collect();
    sorted_roots.sort();
    let roots_json = py::dumps(
        &Value::Array(sorted_roots.into_iter().map(|s| Value::String(s.clone())).collect()),
        py::DEFAULT,
    );
    let family = db::maps(
        db,
        "WITH RECURSIVE family(sid) AS (
            SELECT value FROM json_each(?)
            UNION
            SELECT s.sid FROM sources s JOIN family f ON s.parent=f.sid
            WHERE s.kind='worker' AND s.active=1)
           SELECT s.sid,s.src,s.parent,s.skipped,s.cursor,s.size FROM family f
           JOIN sources s ON s.sid=f.sid AND s.active=1 LIMIT 4097",
        [roots_json],
    )?;
    let family_srcs: HashSet<String> = family.iter().map(|r| py::str_of(&r["src"])).collect();
    if family_srcs != refreshed {
        return Ok(unsettled(Unsettled::FamilyMismatch));
    }
    let family_sids: HashSet<String> = family.iter().map(|r| py::str_of(&r["sid"])).collect();
    if family.len() > MAX_SOURCES || !root_ids.is_subset(&family_sids) {
        return Ok(unsettled(Unsettled::FamilyMismatch));
    }
    let ledger = py::dumps(&Value::Array(family.iter().map(|r| r["src"].clone()).collect()), py::DEFAULT);
    if family
        .iter()
        .any(|r| py::truthy(&r["skipped"]) || !py::eq(&r["cursor"], &r["size"]))
    {
        return Ok(unsettled(Unsettled::IncompleteSource));
    }
    let exchanges = db::maps(
        db,
        "SELECT src,id,started,status,blocked FROM exchanges
           WHERE src IN (SELECT value FROM json_each(?)) ORDER BY src,id",
        [&ledger],
    )?;
    let exchange_srcs: HashSet<String> = exchanges.iter().map(|e| py::str_of(&e["src"])).collect();
    if exchanges.is_empty() || exchange_srcs != family_srcs {
        return Ok(unsettled(Unsettled::SessionWithoutExchange));
    }
    let mut starts = Vec::with_capacity(exchanges.len());
    for e in &exchanges {
        if py::truthy(&e["blocked"]) {
            return Ok(unsettled(Unsettled::BlockedExchange));
        }
        let Some(at) = e["started"].as_f64() else {
            return Err(Error::Type("'<' not supported between instances of 'NoneType' and 'int'".into()));
        };
        starts.push(at);
    }
    if starts.iter().any(|at| *at < started as f64) {
        return Ok(unsettled(Unsettled::ExchangeBeforeStart));
    }
    let open = |status: &Value| matches!(status.as_str(), Some("open" | "working"));
    if reading == Reading::Final && exchanges.iter().any(|e| open(&e["status"])) {
        return Ok(unsettled(Unsettled::OpenExchange));
    }
    let mut known_children: HashMap<String, i64> = HashMap::new();
    for row in &family {
        *known_children.entry(py::repr(&row["parent"])).or_default() += 1;
    }
    let delegates: Vec<(Value, i64)> = db
        .prepare(
            "SELECT s.sid,count(*) FROM tools t JOIN sources s ON s.src=t.src
           WHERE t.src IN (SELECT value FROM json_each(?))
           AND lower(t.name) IN ('agent','task','spawn_agent','fork_agent')
           GROUP BY s.sid",
        )?
        .query_map([&ledger], |r| Ok((db::cell(r.get_ref(0)?), r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if delegates
        .iter()
        .any(|(sid, count)| *count > known_children.get(&py::repr(sid)).copied().unwrap_or(0))
    {
        return Ok(unsettled(Unsettled::MissingWorker));
    }
    let rows = db::maps(
        db,
        "SELECT u.* FROM trail_usage u WHERE exchange_id IN
           (SELECT id FROM exchanges WHERE src IN (SELECT value FROM json_each(?)))",
        [&ledger],
    )?;
    let mut basis = PriceBasis::default();
    let mut total: i128 = 0;
    let mut metered: HashSet<String> = HashSet::new();
    for row in &rows {
        let Some(price) = basis.price_call(row) else {
            return Ok(unsettled(Unsettled::UnpricedCall));
        };
        total += i128::from(price);
        metered.insert(py::str_of(&row["exchange_id"]));
    }
    // An open turn may still be waiting for its first usage report. Keep the
    // spend already visible, but require coverage of every finished turn.
    if exchanges
        .iter()
        .any(|e| !open(&e["status"]) && !metered.contains(&py::str_of(&e["id"])))
    {
        return Ok(unsettled(Unsettled::UnmeteredExchange));
    }
    if !(0 < total && total <= i128::from(MAX_I63)) {
        return Ok(unsettled(Unsettled::FuelOutOfRange));
    }
    // spec[impl fuel.price.basis]
    Ok(object([(amount, Value::from(total as i64)), ("basis", Value::from(basis.label()))]))
}

pub fn command(db: &Connection, out: &mut dyn Write) -> Result<()> {
    print_reading(db, out, Reading::Final)
}

pub(crate) fn live_command(db: &Connection, out: &mut dyn Write) -> Result<()> {
    print_reading(db, out, Reading::Live)
}

fn print_reading(db: &Connection, out: &mut dyn Write, reading: Reading) -> Result<()> {
    let mut raw = Vec::new();
    std::io::stdin().lock().take(131073).read_to_end(&mut raw)?;
    if raw.len() > 131072 {
        return value("Mission receipt exceeds 128 KiB");
    }
    let manifest = crate::cli::loads(&raw)?;
    writeln!(out, "{}", py::dumps(&measure(db, &manifest, reading)?, py::DEFAULT))?;
    Ok(())
}
