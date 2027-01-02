// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Local SQLite index for native agent exchange and usage records.

pub use crate::checked_write::TextCheck;
use crate::checked_write::Writes;
use crate::db::{self, bind, bind_opt, int, opt_text, text};
use crate::error::{value, Error, Result};
use crate::parser::grok;
use crate::parser::{self, key, session_key, Decoder, Retained, State, MAIL_PATH};
use crate::pricing;
use crate::py::{self, object, Num};
use rusqlite::types::Value as Sql;
use rusqlite::{params, params_from_iter, Connection, OpenFlags, OptionalExtension};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

// Unix discovery mirrors os.walk. Windows must inspect each name without
// following a redirect even while classifying entries or replaying saved paths.
#[cfg(windows)]
pub(crate) use crate::windows::metadata as path_metadata;
#[cfg(windows)]
pub(crate) use crate::windows::metadata as entry_metadata;
#[cfg(unix)]
pub(crate) use std::fs::{metadata as path_metadata, symlink_metadata as entry_metadata};

pub const VERSION: i64 = 5;
/// Raised whenever decoding changes what Trail stores for a source, so existing
/// databases re-read their sources on the next sync. Revision 7 corrected Claude
/// Code API failures. Revision 8 also refreshes Codex turns indexed before the
/// fix for delayed activity.
pub const PARSER_REVISION: i64 = 8;
const LINE_LIMIT: u64 = 16 * 1024 * 1024;

#[cfg(test)]
thread_local! {
    /// Unit tests lower the line limit or raise the parser revision, as Trail 0.1's tests patched them.
    pub static TEST_LIMITS: std::cell::Cell<(u64, i64)> = const { std::cell::Cell::new((LINE_LIMIT, PARSER_REVISION)) };
}

#[cfg(not(test))]
fn limits() -> (u64, i64) {
    (LINE_LIMIT, PARSER_REVISION)
}

#[cfg(test)]
fn limits() -> (u64, i64) {
    TEST_LIMITS.with(std::cell::Cell::get)
}
const ANCHOR: u64 = 256;
pub const APPLICATION_ID: i64 = 0x54524C31;
// Stable session names paired with their API pricing and meter providers.
// The trail_usage view persists the same mapping in SQL.
pub const ALL_PROVIDERS: [(&str, &str); 4] = [
    ("codex", "openai"),
    ("claude", "anthropic"),
    ("antigravity", "google"),
    ("grok", "xai"),
];

/// The three providers named by the original `SyncArgs` fields. Its array
/// length is part of the library API. Use `ALL_PROVIDERS` for discovery.
pub const PROVIDERS: [(&str, &str); 3] = [ALL_PROVIDERS[0], ALL_PROVIDERS[1], ALL_PROVIDERS[2]];

pub(crate) fn harness_for(provider: &str) -> Option<&'static str> {
    ALL_PROVIDERS.into_iter().find_map(|(name, p)| (p == provider).then_some(name))
}

pub(crate) fn known_provider(provider: &str) -> bool {
    harness_for(provider).is_some()
}

fn provider_for(harness: &str) -> Option<&'static str> {
    ALL_PROVIDERS
        .into_iter()
        .find_map(|(h, provider)| (h == harness).then_some(provider))
}

pub(crate) fn known_harness(harness: &str) -> bool {
    provider_for(harness).is_some()
}

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sources (
 src TEXT PRIMARY KEY, harness TEXT NOT NULL, sid TEXT, session_key TEXT, parent TEXT,
 kind TEXT, project TEXT, account TEXT, state TEXT NOT NULL DEFAULT '{}', cursor INTEGER NOT NULL DEFAULT 0,
 dev TEXT, inode TEXT, size INTEGER, mtime TEXT, anchor TEXT, head TEXT, keep_text INTEGER NOT NULL DEFAULT 0,
 active INTEGER NOT NULL DEFAULT 0, skipped INTEGER NOT NULL DEFAULT 0, complete_rows INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS src_sid ON sources(sid,active);
CREATE INDEX IF NOT EXISTS src_public ON sources(session_key,active);
CREATE INDEX IF NOT EXISTS src_parent ON sources(parent,active);
CREATE INDEX IF NOT EXISTS src_payer ON sources(account,sid) WHERE account IS NOT NULL;
CREATE TABLE IF NOT EXISTS exchanges (
 src TEXT NOT NULL REFERENCES sources(src) ON DELETE CASCADE, id TEXT NOT NULL, native_turn TEXT,
 started REAL NOT NULL, ended REAL NOT NULL, status TEXT NOT NULL, prompt TEXT, final TEXT,
 words INTEGER NOT NULL DEFAULT 0, chars INTEGER NOT NULL DEFAULT 0, blocked INTEGER NOT NULL DEFAULT 0, model TEXT, effort TEXT, service_tier TEXT, speed TEXT,
 PRIMARY KEY(src,id));
CREATE INDEX IF NOT EXISTS exchange_id ON exchanges(id);
CREATE INDEX IF NOT EXISTS exchange_start ON exchanges(started,id);
CREATE INDEX IF NOT EXISTS exchange_turn ON exchanges(src,native_turn,started);
CREATE TABLE IF NOT EXISTS calls (
 src TEXT NOT NULL REFERENCES sources(src) ON DELETE CASCADE, exchange_id TEXT NOT NULL, call_id TEXT NOT NULL,
 model TEXT NOT NULL, timestamp REAL NOT NULL, input INTEGER NOT NULL, cache_read INTEGER NOT NULL,
 cache_write INTEGER NOT NULL, output INTEGER NOT NULL, reasoning INTEGER, cache_write_5m INTEGER,
 cache_write_1h INTEGER, root_turn TEXT, method TEXT NOT NULL, effort TEXT, service_tier TEXT, speed TEXT, PRIMARY KEY(src,call_id));
CREATE INDEX IF NOT EXISTS call_exchange ON calls(exchange_id,src,method);
CREATE INDEX IF NOT EXISTS call_root ON calls(root_turn,timestamp);
CREATE INDEX IF NOT EXISTS call_time ON calls(timestamp,src);
CREATE INDEX IF NOT EXISTS call_source_time ON calls(src,timestamp);
CREATE INDEX IF NOT EXISTS call_identity ON calls(call_id,src);
CREATE TABLE IF NOT EXISTS tools (
 src TEXT NOT NULL REFERENCES sources(src) ON DELETE CASCADE, exchange_id TEXT NOT NULL, tool_id TEXT NOT NULL,
 name TEXT NOT NULL, started REAL NOT NULL, ended REAL, status TEXT NOT NULL, PRIMARY KEY(src,tool_id));
CREATE INDEX IF NOT EXISTS tool_exchange ON tools(exchange_id,src);
CREATE INDEX IF NOT EXISTS tool_time ON tools(started,src);
CREATE TABLE IF NOT EXISTS billing_windows (
 session TEXT NOT NULL, account TEXT NOT NULL, start REAL NOT NULL, end REAL NOT NULL,
 CHECK (end>start), PRIMARY KEY(session,start,end,account));
CREATE INDEX IF NOT EXISTS billing_windows_payer ON billing_windows(account,session);
CREATE TABLE IF NOT EXISTS native_meter_segments (
 src TEXT NOT NULL REFERENCES sources(src) ON DELETE CASCADE, bucket TEXT NOT NULL,
 first_at REAL NOT NULL, last_at REAL NOT NULL, reset INTEGER NOT NULL, used REAL NOT NULL, plan TEXT,
 window_minutes INTEGER, PRIMARY KEY(src,bucket,first_at));
CREATE INDEX IF NOT EXISTS native_meter_recent ON native_meter_segments(last_at,src);
CREATE INDEX IF NOT EXISTS native_meter_first ON native_meter_segments(first_at,src);
CREATE INDEX IF NOT EXISTS native_meter_source_clock ON native_meter_segments(src,last_at);
CREATE VIEW IF NOT EXISTS trail_native_meters AS
 WITH points AS (
  SELECT src,bucket,first_at AS at,reset,used,plan,window_minutes FROM native_meter_segments
  UNION ALL SELECT src,bucket,last_at AS at,reset,used,plan,window_minutes FROM native_meter_segments WHERE last_at!=first_at)
 SELECT 'openai' AS provider,
 coalesce((SELECT w.account FROM billing_windows w WHERE w.session=s.sid AND w.start<=p.at AND p.at<w.end LIMIT 1),
          s.account) AS account,p.bucket,p.at,p.reset,p.used,p.plan,s.sid AS session_id,p.window_minutes
 FROM points p JOIN sources s ON p.src=s.src AND s.active=1;
CREATE VIEW IF NOT EXISTS trail_exchanges AS
 SELECT e.id,s.sid AS session_id,s.session_key,s.harness,s.kind,s.parent AS parent_session,e.native_turn,
 e.started,e.ended,e.status,e.words,e.chars,s.project,e.model,e.effort,e.service_tier,e.speed FROM exchanges e
 JOIN sources s ON s.src=e.src WHERE s.active=1 AND e.blocked=0;
CREATE VIEW IF NOT EXISTS trail_usage AS
 SELECT c.exchange_id,c.call_id,c.model,c.timestamp,
 coalesce((SELECT w.account FROM billing_windows w WHERE w.session=s.sid
           AND w.start<=c.timestamp AND w.end>c.timestamp LIMIT 1),s.account) AS account,c.input,c.cache_read,c.cache_write,c.output,
 c.reasoning,c.cache_write_5m,c.cache_write_1h,
 CASE s.harness WHEN 'codex' THEN 'openai' WHEN 'claude' THEN 'anthropic' WHEN 'antigravity' THEN 'google' WHEN 'grok' THEN 'xai' END AS provider,
 c.root_turn,c.method,c.effort,c.service_tier,c.speed FROM calls c JOIN sources s ON s.src=c.src AND s.active=1
 JOIN exchanges e ON e.src=c.src AND e.id=c.exchange_id AND e.blocked=0
 WHERE (c.method NOT IN ('total_delta','last_call') OR NOT EXISTS
 (SELECT 1 FROM calls r WHERE r.exchange_id=c.exchange_id AND r.src=c.src AND r.method='receipt'))
 AND (c.method NOT IN ('receipt','receipt_total','message') OR NOT EXISTS (
 SELECT 1 FROM calls other JOIN sources os ON os.src=other.src AND os.active=1
 WHERE other.call_id=c.call_id AND other.src!=c.src AND
 (other.timestamp<c.timestamp OR (other.timestamp=c.timestamp AND other.src<c.src))));
CREATE VIEW IF NOT EXISTS trail_tools AS
 SELECT t.exchange_id,t.tool_id,t.name,t.started,t.ended,t.status FROM tools t
 JOIN sources s ON s.src=t.src AND s.active=1 JOIN exchanges e ON e.src=t.src AND e.id=t.exchange_id AND e.blocked=0;
";

fn transaction<T>(db: &Connection, begin: &str, body: impl FnOnce() -> Result<T>) -> Result<T> {
    db.execute_batch(begin)?;
    match body() {
        Ok(v) => {
            db.execute_batch("COMMIT")?;
            Ok(v)
        }
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

pub fn migrate(db: &Connection) -> Result<()> {
    transaction(db, "BEGIN IMMEDIATE", || {
        for table in ["calls", "exchanges"] {
            let columns: HashSet<String> = db
                .prepare(&format!("PRAGMA table_info({table})"))?
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<_>>()?;
            if !columns.is_empty() {
                for field in ["effort", "service_tier", "speed"] {
                    if !columns.contains(field) {
                        db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {field} TEXT"))?;
                    }
                }
            }
        }
        db.execute_batch("DROP VIEW IF EXISTS trail_usage")?;
        db.execute_batch("DROP VIEW IF EXISTS trail_exchanges")?;
        for sql in SCHEMA.split(';') {
            if !py::strip(sql).is_empty() {
                db.execute_batch(sql)?;
            }
        }
        db.execute_batch(&format!("PRAGMA application_id={APPLICATION_ID}"))?;
        db.execute_batch(&format!("PRAGMA user_version={VERSION}"))?;
        Ok(())
    })
}

static TEMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A new, empty, owner-only file in `dir` whose name starts with `prefix`.
pub fn temp_file(dir: &Path, prefix: &str) -> io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    loop {
        let n = TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let candidate = dir.join(format!("{prefix}{pid:x}{nanos:x}{n:x}"));
        #[cfg(unix)]
        let created = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&candidate);
        #[cfg(windows)]
        let created = crate::windows::private_file(&candidate);
        match created {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

pub(crate) fn create_database(path: &Path) -> Result<()> {
    // Never expose an uninitialized destination or replace a concurrent creator.
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let (stage, file) = temp_file(parent, ".trail-init-")?;
    drop(file);
    let result = (|| -> Result<()> {
        {
            let fresh = Connection::open(&stage)?;
            migrate(&fresh)?;
        }
        match fs::hard_link(&stage, path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(e.into()),
        }
    })();
    let _ = fs::remove_file(&stage);
    result
}

/// `Path(p).expanduser()` for `~` and `~/...`.
pub fn expanduser(p: &str) -> PathBuf {
    if p == "~" || p.starts_with("~/") {
        if let Some(home) = user_home() {
            let mut out = PathBuf::from(home);
            if p.len() > 2 {
                out.push(&p[2..]);
            }
            return out;
        }
    }
    PathBuf::from(p)
}

/// `pathlib` normalization: drop `.` parts, repeated separators, and a trailing slash.
pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `Path.absolute()`: join with the working directory without resolving symlinks.
pub fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        normalize(p)
    } else {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        normalize(&cwd.join(p))
    }
}

pub fn path_str(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    if s.is_empty() {
        ".".into()
    } else {
        s
    }
}

/// Recognize a Trail database before permitting any SQLite writes or chmod.
#[cfg(unix)]
fn require_owned_database(info: &fs::Metadata) -> Result<()> {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    if !info.file_type().is_file() || info.uid() != uid {
        return value("Trail database must be an owner-controlled regular file");
    }
    Ok(())
}

/// Open a saved report without creating a database, migrating tables, or widening access.
pub(crate) fn open_report_db(path: &str) -> Result<Connection> {
    let path = expanduser(path);
    #[cfg(unix)]
    require_owned_database(&fs::symlink_metadata(&path)?)?;
    #[cfg(windows)]
    let _private = crate::windows::database(&path, false)?;
    // macOS exposes temporary directories through /var. Resolve the directory only,
    // leaving SQLite to reject a link in the final filename even if it changes.
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| Error::Value("expected a Trail database filename".into()))?;
    let target = fs::canonicalize(parent)?.join(name);
    let db = Connection::open_with_flags(target, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.busy_timeout(Duration::from_secs(30))?;
    let app: i64 = db.query_row("PRAGMA application_id", [], |row| row.get(0))?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if app != APPLICATION_ID || !(1..=VERSION).contains(&version) {
        return value("unknown Trail database format");
    }
    Ok(db)
}

pub fn open_db(path: &str) -> Result<Connection> {
    let memory = path == ":memory:";
    #[cfg(unix)]
    let mut mode = None;
    #[cfg(windows)]
    let mut _guard;
    let target = if memory {
        PathBuf::from(":memory:")
    } else {
        let path = expanduser(path);
        #[cfg(unix)]
        let input = {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700).create(parent)?;
            }
            let info = match fs::symlink_metadata(&path) {
                Ok(info) => info,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    create_database(&path)?;
                    fs::symlink_metadata(&path)?
                }
                Err(e) => return Err(e.into()),
            };
            require_owned_database(&info)?;
            // Check the permanent header without opening an unrelated SQLite database,
            // which could otherwise recover its journal or create WAL sidecars.
            mode = Some(info.permissions().mode());
            fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&path)?
        };
        #[cfg(windows)]
        let input = {
            _guard = crate::windows::database(&path, true)?;
            &_guard.file
        };
        let mut header = Vec::with_capacity(100);
        input.take(100).read_to_end(&mut header)?;
        if header.len() != 100
            || !header.starts_with(b"SQLite format 3\0")
            || i64::from(u32::from_be_bytes(header[68..72].try_into().unwrap())) != APPLICATION_ID
        {
            return value("Existing file is not a Trail database");
        }
        #[cfg(windows)]
        _guard.prepare_wal(&path)?;
        path
    };
    let db = if memory {
        Connection::open_in_memory()?
    } else {
        Connection::open_with_flags(
            &target,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI,
        )?
    };
    db.busy_timeout(Duration::from_secs(30))?;
    db.set_prepared_statement_cache_capacity(64);
    db.execute_batch("PRAGMA foreign_keys=ON")?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if !memory {
        let app: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        if app != APPLICATION_ID || !(1..=VERSION).contains(&version) {
            return value("Unknown Trail database format");
        }
        #[cfg(unix)]
        if mode.is_some_and(|m| m & 0o077 != 0) {
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
        }
    }
    if memory {
        db.execute_batch("PRAGMA temp_store=MEMORY")?;
    } else {
        db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    }
    // Adding a provider only changes a view. Rebuild it once on older
    // version-5 databases without retiring any reader or source cursor.
    if version < VERSION
        || !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='view' AND name='trail_usage' AND instr(sql,?1)>0)",
            ["WHEN 'grok' THEN 'xai'"],
            |r| r.get::<_, bool>(0),
        )?
    {
        migrate(&db)?;
    }
    Ok(db)
}

/// `account_key(provider, native_account_id)`: the full SHA-256 hex digest.
pub fn account_key(provider: &str, native_account_id: &str) -> String {
    let digest = Sha256::digest(format!("{provider}:{native_account_id}").as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn user_home() -> Option<std::ffi::OsString> {
    let home = std::env::var_os("HOME");
    #[cfg(windows)]
    let home = home.filter(|p| !p.is_empty()).or_else(|| std::env::var_os("USERPROFILE"));
    home
}

pub fn home() -> PathBuf {
    user_home().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

fn is_hex64(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| matches!(b, b'a'..=b'f' | b'0'..=b'9'))
}

pub fn default_roots() -> Vec<(&'static str, PathBuf)> {
    let mut roots = default_roots_for(&home());
    if let Some(home) = std::env::var_os("GROK_HOME").map(PathBuf::from).filter(|p| p.is_absolute()) {
        let root = ("grok", home.join("agent-host/sessions"));
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
}

pub(crate) fn default_roots_for(home: &Path) -> Vec<(&'static str, PathBuf)> {
    let mut roots: Vec<(&'static str, PathBuf)> = ["sessions", "archived_sessions"]
        .iter()
        .map(|d| ("codex", home.join(".codex").join(d)))
        .collect();
    roots.push(("claude", home.join(".claude/projects")));
    roots.push(("antigravity", home.join(".gemini/antigravity-cli/brain")));
    roots.push(("grok", home.join(".grok/agent-host/sessions")));
    let diocles = home.join(".local/state/diocles");
    for (harness, prefix, child) in [("codex", "codex", "home/sessions"), ("claude", "claude", "config/projects")] {
        for family in [format!("{prefix}-profiles"), format!("{prefix}-personal")] {
            let directory = diocles.join(family);
            #[cfg(windows)]
            let Ok(_held) = crate::windows::directories(&directory, false) else {
                continue;
            };
            let Ok(entries) = fs::read_dir(&directory) else { continue };
            let mut profiles: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
            profiles.sort();
            for profile in profiles {
                let name = profile.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let link = is_symlink(&profile);
                if is_hex64(&name) && !link {
                    roots.push((harness, profile.join(child)));
                    if harness == "codex" {
                        roots.push((harness, profile.join("home/archived_sessions")));
                    }
                }
            }
        }
    }
    let vapor_profiles = home.join(".config/vapor/profiles");
    if !is_symlink(&home.join(".config")) && !is_symlink(&home.join(".config/vapor")) && !is_symlink(&vapor_profiles) {
        for harness in ["codex", "claude", "grok"] {
            let directory = vapor_profiles.join(harness);
            if is_symlink(&directory) {
                continue;
            }
            #[cfg(windows)]
            let Ok(_held) = crate::windows::directories(&directory, false) else {
                continue;
            };
            let Ok(entries) = fs::read_dir(&directory) else { continue };
            let mut profiles: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
            profiles.sort();
            for profile in profiles {
                let Some(name) = profile.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.starts_with('.') || is_symlink(&profile) || !path_metadata(&profile).map(|m| m.is_dir()).unwrap_or(false) {
                    continue;
                }
                if harness == "codex" {
                    roots.push(("codex", profile.join("sessions")));
                    roots.push(("codex", profile.join("archived_sessions")));
                } else if harness == "grok" {
                    roots.push(("grok", profile.join("agent-host/sessions")));
                } else {
                    roots.push(("claude", profile.join("projects")));
                }
            }
        }
    }
    roots
}

fn is_symlink(p: &Path) -> bool {
    #[cfg(unix)]
    {
        fs::symlink_metadata(p).map(|m| m.file_type().is_symlink()).unwrap_or(false)
    }
    #[cfg(windows)]
    {
        path_metadata(p).is_err()
    }
}

fn sorted_entries(dir: &Path) -> Option<Vec<(String, PathBuf, bool)>> {
    #[cfg(windows)]
    let _parents = crate::windows::directories(dir, false).ok()?;
    let entries = fs::read_dir(dir).ok()?;
    let mut out: Vec<(String, PathBuf, bool)> = entries
        .filter_map(|e| {
            let e = e.ok()?;
            let path = e.path();
            #[cfg(unix)]
            let is_dir = path_metadata(&path).map(|m| m.is_dir()).unwrap_or(false);
            #[cfg(windows)]
            let is_dir = path_metadata(&path).ok()?.is_dir();
            Some((e.file_name().to_string_lossy().into_owned(), path, is_dir))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Some(out)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Some(entries) = sorted_entries(dir) else { return };
    let mut dirs = Vec::new();
    for (name, path, is_dir) in entries {
        if is_dir {
            if !matches!(name.as_str(), "tool-results" | "file-history" | "debug" | "memory") && !MAIL_PATH.is_match(&name) {
                dirs.push(path);
            }
        } else if name.ends_with(".jsonl")
            && name != "journal.jsonl"
            && name != "history.jsonl"
            && !is_symlink(&path)
            && !MAIL_PATH.is_match(&name)
        {
            out.push(path);
        }
    }
    for d in dirs {
        if !is_symlink(&d) {
            walk(&d, out);
        }
    }
}

/// Native transcript files under one root, in the order Trail 0.1 visited them.
pub fn discover(harness: &str, root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let root = normalize(root);
    #[cfg(windows)]
    let Ok(_parents) = crate::windows::parents(&root, false) else {
        return out;
    };
    if harness == "grok" {
        let mut consider = |p: PathBuf| {
            if grok::session(&p).is_some() && entry_metadata(&p).is_ok_and(|m| m.is_file()) {
                out.push(p);
            }
        };
        if root.ends_with("agent-host/sessions") && root.ancestors().take(3).all(|p| entry_metadata(p).is_ok_and(|m| m.is_dir())) {
            for (_, child, is_dir) in sorted_entries(&root).unwrap_or_default() {
                if is_dir && !is_symlink(&child) {
                    consider(child.join("meta.json"));
                }
            }
        } else if root.ends_with("meta.json") {
            consider(root);
        } else {
            consider(root.join("meta.json"));
        }
        return out;
    }
    if path_metadata(&root).map(|m| m.is_file()).unwrap_or(false) {
        if !is_symlink(&root) && root.extension().is_some_and(|e| e == "jsonl") {
            out.push(root);
        }
        return out;
    }
    if !path_metadata(&root).map(|m| m.is_dir()).unwrap_or(false) || is_symlink(&root) {
        return out;
    }
    if harness == "antigravity" {
        let Some(children) = sorted_entries(&root) else { return out };
        for (_, child, is_dir) in children {
            if !is_dir {
                continue;
            }
            let generated = child.join(".system_generated");
            let logs = generated.join("logs");
            let p = logs.join("transcript.jsonl");
            if entry_metadata(&p).is_err() {
                continue;
            }
            if ![&p, &logs, &generated, &child].iter().any(|x| is_symlink(x)) {
                out.push(p);
            }
        }
        return out;
    }
    walk(&root, &mut out);
    out
}

pub fn native_agy(path: &Path) -> String {
    let parent = path.parent();
    if parent.and_then(Path::file_name).is_some_and(|n| n == "logs") {
        path.ancestors()
            .nth(3)
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        stem(path)
    }
}

/// `Path.stem`.
fn stem(path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => name[..i].to_owned(),
        Some(i) if i > 0 && i == name.len() - 1 => name[..i].to_owned(),
        _ => name,
    }
}

fn digest_at(f: &mut File, start: u64, length: u64) -> io::Result<String> {
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity(length as usize);
    f.take(length).read_to_end(&mut buf)?;
    Ok(Sha256::digest(&buf).iter().map(|b| format!("{b:02x}")).collect())
}

// A correction can keep the timestamp and byte count. An append can hide
// an earlier edit between the two cursor anchors. Stream the entire prefix
// and keep the hasher so the receipt can extend it with newly decoded rows.
fn receipt_prefix_matches(file: &mut File, cursor: u64, state: &State, hash: &mut Sha256) -> io::Result<bool> {
    let Some(expected) = state.get("receipt_sha256").and_then(Value::as_str) else {
        return Ok(false);
    };
    file.rewind()?;
    Ok(io::copy(&mut file.take(cursor), hash)? == cursor && format!("{:x}", hash.clone().finalize()) == expected)
}

fn verify_static_binding(db: &Connection, sid: Option<&str>, account: Option<&str>) -> Result<()> {
    if let (Some(sid), Some(account)) = (sid.filter(|s| !s.is_empty()), account.filter(|a| !a.is_empty())) {
        let conflict: Option<i64> = db
            .prepare_cached(
                "SELECT 1 FROM billing_windows WHERE session=? AND account!=? UNION ALL \
                 SELECT 1 FROM sources WHERE sid=? AND account IS NOT NULL AND account!=? LIMIT 1",
            )?
            .query_row(params![sid, account, sid, account], |r| r.get(0))
            .optional()?;
        if conflict.is_some() {
            return value("Source account conflicts with verified native session identity");
        }
    }
    Ok(())
}

#[derive(Default, Clone)]
pub struct SyncOptions {
    pub keep_text: bool,
    pub account: Option<String>,
    pub project: Option<String>,
    pub rebuild: bool,
    pub read_exchange: Option<Vec<String>>,
}

/// Python `file.readline(limit)` over a buffered reader, tracking the offset.
fn readline(reader: &mut BufReader<File>, limit: u64, pos: &mut u64) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    while (out.len() as u64) < limit {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            break;
        }
        let want = buf.len().min((limit - out.len() as u64) as usize);
        if let Some(i) = buf[..want].iter().position(|b| *b == b'\n') {
            out.extend_from_slice(&buf[..=i]);
            reader.consume(i + 1);
            break;
        }
        out.extend_from_slice(&buf[..want]);
        reader.consume(want);
    }
    *pos += out.len() as u64;
    Ok(out)
}

fn state_number(state: &State, k: &str) -> Option<f64> {
    state.get(k).and_then(py::number_f64)
}

// Partial cursors require a reader that can continue between broker windows.
// Older checked readers reject v2; complete cursors retain their original format.
fn checked_cursor(state: &State) -> Result<bool> {
    if state_number(state, "parser_revision").unwrap_or(0.0) > limits().1 as f64 {
        return value("A newer Trail parser created this source cursor; update Trail before syncing");
    }
    match state.get("checked_ingest") {
        None => Ok(false),
        Some(version) if matches!(version.as_u64(), Some(1 | 2)) => Ok(true),
        Some(_) => value("Update Trail to read this checked source cursor"),
    }
}

/// Atomically advance a source cursor through full newline-terminated records.
pub fn sync_file(db: &Connection, harness: &str, path: &Path, opts: &SyncOptions) -> Result<(&'static str, u64)> {
    sync_source(db, harness, path, opts, None, TextRead::Normal, None)
}

/// A Mission can spend fuel on the basis of this read. Check every indexed
/// byte before reusing its calls, including those in a worker transcript.
/// An ignored path cannot refresh a previously indexed family member.
// spec[impl trail.settle.final]
pub(crate) fn sync_receipt_file(db: &Connection, harness: &str, path: &Path) -> Result<bool> {
    let (action, _) = sync_source(db, harness, path, &SyncOptions::default(), None, TextRead::Receipt, None)?;
    Ok(action != "ignored")
}

/// Check batches of storage-bound text before writing decoded records and their cursor.
/// The caller supplies the local redaction service. Checked records commit in
/// bounded batches up to the size at open. After an error a later call resumes
/// from the last verified batch. A rebuild keeps the previous source visible,
/// preserving its individual text choices, until a final transaction moves the
/// replacement rows. That publication transaction scales with the source size.
/// This library refuses unchecked ingestion for its checked cursors. Activating
/// a whole index also requires every writer to use a compatible version.
/// Older copies of the database or its journal can still contain earlier text.
// spec[impl connection.redact.known-value]
pub fn sync_file_checked(
    db: &Connection,
    harness: &str,
    path: &Path,
    opts: &SyncOptions,
    check: &TextCheck<'_>,
) -> Result<(&'static str, u64)> {
    sync_source(db, harness, path, opts, Some(check), TextRead::Normal, None)
}

#[cfg(unix)]
fn history_source_unchanged(path: &Path, file: &File, before: &fs::Metadata) -> io::Result<bool> {
    let version = |m: &fs::Metadata| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec());
    let named = fs::symlink_metadata(path)?;
    Ok(named.is_file() && version(before) == version(&named) && version(before) == version(&file.metadata()?))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextRead<'a> {
    Normal,
    Receipt,
    Prompts,
    Turn(crate::chapters::media::Read<'a>),
    Completion,
}

/// Replay just selected exchanges into a private memory database.
pub(crate) fn read_selected(
    db: &Connection,
    harness: &str,
    path: &Path,
    ids: &[String],
    mode: TextRead<'_>,
    prefix: Option<(u64, &str, &str)>,
) -> Result<()> {
    let opts = SyncOptions {
        read_exchange: Some(ids.to_vec()),
        ..Default::default()
    };
    sync_source(db, harness, path, &opts, None, mode, prefix)?;
    Ok(())
}

#[cfg(unix)]
pub(crate) fn open_replay_file(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

fn sync_source(
    db: &Connection,
    harness: &str,
    path: &Path,
    opts: &SyncOptions,
    check: Option<&TextCheck<'_>>,
    mode: TextRead<'_>,
    prefix: Option<(u64, &str, &str)>,
) -> Result<(&'static str, u64)> {
    let path = normalize(path);
    let live_key = key(&[harness, &path_str(&absolute(&path))]);
    let staging_key = format!("checked:{live_key}");
    #[cfg(windows)]
    let _parents = crate::windows::parents(&path, false)?;
    #[cfg(windows)]
    if is_symlink(&path) {
        return value("A link cannot supply an indexed transcript");
    }
    let snapshot = harness == "grok";
    if snapshot && (grok::session(&path).is_none() || !entry_metadata(&path)?.is_file()) {
        return value("Choose the meta.json file of a Grok Build session.");
    }
    let followed = path_metadata(&path)?;
    if followed.is_dir() {
        return Err(Error::Io(io::Error::new(
            io::ErrorKind::IsADirectory,
            format!("Is a directory: {}", py::repr_str(&path_str(&path))),
        )));
    }
    if !followed.is_file() {
        return Ok(("ignored", 0));
    }
    #[cfg(windows)]
    let mut f = crate::windows::source(&path)?;
    #[cfg(unix)]
    let mut f = if snapshot || mode != TextRead::Normal {
        open_replay_file(&path)?
    } else {
        File::open(&path)?
    };
    let info = f.metadata()?;
    if !info.is_file() {
        return Ok(("ignored", 0));
    }
    let size = info.len();
    let history = !matches!(mode, TextRead::Normal | TextRead::Receipt);
    if history && size > crate::history::MAX_SOURCE_BYTES {
        return value("History source exceeds the replay limit");
    }
    let grok = snapshot.then(|| grok::Snapshot::read(&path, &mut f)).transpose()?;
    if let (Some(native), Some((cursor, head, anchor))) = (&grok, prefix) {
        if size != cursor || native.head != head || native.anchor != anchor {
            return value("The completion source changed");
        }
    } else if let Some((cursor, head, anchor)) = prefix {
        if cursor > size
            || digest_at(&mut f, 0, ANCHOR.min(cursor))? != head
            || digest_at(&mut f, cursor.saturating_sub(ANCHOR), ANCHOR.min(cursor))? != anchor
        {
            return value("The completion source changed");
        }
    }
    #[cfg(unix)]
    let signature = {
        let mtime_ns = i128::from(info.mtime()) * 1_000_000_000 + i128::from(info.mtime_nsec());
        (info.dev().to_string(), info.ino().to_string(), size as i64, mtime_ns.to_string())
    };
    #[cfg(windows)]
    let revision = crate::windows::Revision::read(&f)?;
    let changed = |why: &str| -> Result<()> {
        if snapshot && mode == TextRead::Normal {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "Grok updated this session during sync. Try it again.").into());
        }
        value(why)
    };
    #[cfg(windows)]
    if revision.length() != size {
        changed("The source changed while opening; retry the file")?;
    }
    #[cfg(windows)]
    let signature = revision.signature();
    let verify_read = |file: &File| -> Result<()> {
        if let Some(native) = &grok {
            native.verify(&path)?;
        }
        #[cfg(windows)]
        if !revision.unchanged(&path, file, !snapshot && mode == TextRead::Normal)? {
            return changed("The source changed during ingestion; retry the file");
        }
        #[cfg(unix)]
        if (snapshot || mode != TextRead::Normal) && !history_source_unchanged(&path, file, &info)? {
            if mode == TextRead::Receipt {
                return changed("The source changed during ingestion; retry the file");
            }
            return changed("The source changed during history replay");
        }
        Ok(())
    };
    let keep_text = opts.keep_text;
    let mut chunk = || {
        transaction(db, "BEGIN IMMEDIATE", || {
            let writes = Writes::new(db, check);
            let live = db::first(db, "SELECT * FROM sources WHERE src=?", [&live_key])?;
            let live_s = |k: &str| live.as_ref().and_then(|p| db::s(p, k)).map(str::to_owned);
            let mut stage = db::first(db, "SELECT * FROM sources WHERE src=?", [&staging_key])?;
            if stage.is_some() && check.is_none() {
                return value("This source requires a text check before Trail can sync it");
            }
            // A stage is valid only for the same live cursor and retention/binding request.
            // Only their digest enters the checked rows. A changed active copy stays intact.
            let baseline = || {
                let snapshot = serde_json::json!([live, opts.keep_text, opts.rebuild, opts.account, opts.project, opts.read_exchange]);
                key(&[&snapshot.to_string()])
            };
            if let Some(row) = &stage {
                let saved: State = serde_json::from_str(db::s(row, "state").unwrap_or("{}"))?;
                checked_cursor(&saved)?;
                if saved.get("checked_base").and_then(Value::as_str) != Some(baseline().as_str()) {
                    db.execute("DELETE FROM sources WHERE src=?", [&staging_key])?;
                    stage = None;
                }
            }
            let previous = stage.as_ref().or(live.as_ref());
            let src = &live_key;
            let prev_s = |k: &str| previous.as_ref().and_then(|p| db::s(p, k)).map(str::to_owned);
            let prev_i = |k: &str| previous.as_ref().and_then(|p| db::i(p, k)).unwrap_or(0);
            if let (Some(_), Some(account), Some(stored)) = (&live, &opts.account, live_s("account")) {
                if !account.is_empty() && !stored.is_empty() && account != &stored {
                    return value("Conflicting account binding for an indexed source");
                }
            }
            if let (Some(_), Some(project), Some(stored)) = (&live, &opts.project, live_s("project")) {
                if !project.is_empty() && !stored.is_empty() && project != &stored {
                    return value("Conflicting project binding for an indexed source");
                }
            }
            let prior_state: State = match &previous {
                Some(p) => serde_json::from_str(db::s(p, "state").unwrap_or("{}"))?,
                None => State::new(),
            };
            let was_checked = checked_cursor(&prior_state)?;
            if was_checked && check.is_none() {
                return value("This source requires a text check before Trail can sync it");
            }
            let stored_revision = state_number(&prior_state, "parser_revision").unwrap_or(0.0);
            let (_, parser_revision) = limits();
            let enrich = previous.is_some() && keep_text && !py::truthy_opt(prior_state.get("text_complete"));
            let mut cursor = previous.as_ref().map(|_| prev_i("cursor")).unwrap_or(0) as u64;
            let mut receipt = (!snapshot && mode == TextRead::Receipt).then(Sha256::new);
            let prefix_changed = if let Some(hash) = &mut receipt {
                cursor > size || !receipt_prefix_matches(&mut f, cursor, &prior_state, hash)?
            } else {
                false
            };
            // Whole-file snapshots cannot resume at a byte offset. Save both
            // content digests as the source anchors, including on receipt reads.
            let replay = prefix_changed
                || grok.as_ref().is_some_and(|native| {
                    mode == TextRead::Receipt
                        || prev_s("head").as_ref() != Some(&native.head)
                        || prev_s("anchor").as_ref() != Some(&native.anchor)
                })
                || (opts.rebuild && stage.is_none())
                || stored_revision != parser_revision as f64
                || enrich
                || (check.is_some() && !was_checked);
            let same_signature = previous.as_ref().is_some_and(|p| {
                db::s(p, "dev") == Some(signature.0.as_str())
                    && db::s(p, "inode") == Some(signature.1.as_str())
                    && db::i(p, "size") == Some(signature.2)
                    && db::s(p, "mtime") == Some(signature.3.as_str())
            });
            let account_arg = opts.account.clone().filter(|a| !a.is_empty());
            let project_arg = opts.project.clone().filter(|p| !p.is_empty());
            // A partial last record can become complete without growing.
            let partial = receipt.is_some() && cursor != size;
            if same_signature && !replay && !partial && !py::truthy_opt(prior_state.get("checked_more")) {
                if snapshot || receipt.is_some() {
                    verify_read(&f)?;
                }
                if account_arg.is_some() || project_arg.is_some() {
                    verify_static_binding(db, prev_s("sid").as_deref(), account_arg.as_deref())?;
                    writes.execute(
                        "UPDATE sources SET account=coalesce(account,?), project=coalesce(project,?) WHERE src=?",
                        vec![opt_text(account_arg), opt_text(project_arg), text(src)],
                        None,
                    )?;
                    writes.flush()?;
                }
                return Ok(("unchanged", 0, false));
            }
            let grok_replay = grok
                .as_ref()
                .map(|native| native.replay(db, &live_key, live_s("anchor").as_deref()))
                .transpose()?;
            let resume = match &previous {
                Some(p) if !snapshot && !replay => {
                    db::s(p, "dev") == Some(signature.0.as_str())
                        && db::s(p, "inode") == Some(signature.1.as_str())
                        && cursor <= size
                        && size as i64 >= prev_i("size")
                        && (prev_i("size") != size as i64 || (cursor < size && (check.is_none() || same_signature)))
                        && db::s(p, "head").map(str::to_owned) == Some(digest_at(&mut f, 0, ANCHOR.min(cursor))?)
                        && db::s(p, "anchor").map(str::to_owned)
                            == Some(digest_at(&mut f, cursor.saturating_sub(ANCHOR), cursor.min(ANCHOR))?)
                }
                _ => false,
            };
            let staging = check.is_some() && (stage.is_some() || !resume);
            let src = if staging { &staging_key } else { &live_key };
            let old_sid = live_s("sid");
            let account = account_arg.or_else(|| live_s("account"));
            let project = project_arg.or_else(|| live_s("project"));
            let mut retained: Retained = HashMap::new();
            let (mut state, mut skipped, mut rows): (State, i64, i64);
            let retain_prior =
                !keep_text && opts.read_exchange.is_none() && live.as_ref().and_then(|r| db::i(r, "keep_text")).unwrap_or(0) != 0;
            if !staging && !resume && retain_prior {
                // Re-run the current privacy filters only for text individually
                // retained before the upgrade. Later private prompts stay absent.
                let mut statement = db.prepare(
                    "SELECT id,prompt IS NOT NULL,final IS NOT NULL FROM exchanges WHERE src=? AND blocked=0 \
                 AND (prompt IS NOT NULL OR final IS NOT NULL)",
                )?;
                let found = statement.query_map([&live_key], |r| {
                    Ok((r.get::<_, String>(0)?, (r.get::<_, bool>(1)?, r.get::<_, bool>(2)?)))
                })?;
                for item in found {
                    let (id, flags) = item?;
                    retained.insert(id, flags);
                }
            }
            if resume {
                state = prior_state.clone();
                skipped = prior_state
                    .get("checked_skipped")
                    .and_then(Value::as_i64)
                    .unwrap_or_else(|| prev_i("skipped"));
                rows = prev_i("complete_rows");
            } else {
                if let Some(hash) = &mut receipt {
                    hash.reset();
                }
                db.execute("DELETE FROM sources WHERE src=?", [src])?;
                writes.execute("INSERT INTO sources(src,harness) VALUES(?,?)", vec![text(src), text(harness)], None)?;
                writes.flush()?;
                cursor = 0;
                skipped = 0;
                rows = 0;
                state = State::new();
                state.insert("harness".into(), Value::String(harness.into()));
                state.insert("kind".into(), Value::String("parent".into()));
                let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let in_subagents = path.components().any(|c| c.as_os_str() == "subagents");
                state.insert("worker_file".into(), Value::Bool(file_name.starts_with("agent-") || in_subagents));
                let parent = path.parent().map(path_str).unwrap_or_else(|| ".".into());
                state.insert("mail_path".into(), Value::Bool(MAIL_PATH.is_match(&parent)));
            }
            if let Some(ids) = &opts.read_exchange {
                let file: String = db.query_row("PRAGMA database_list", [], |r| r.get(2))?;
                if !file.is_empty() {
                    return value("On-demand transcript text requires a memory-only database");
                }
                retained = ids.iter().map(|id| (id.clone(), (true, mode != TextRead::Prompts))).collect();
            }
            let retained_nonempty = !retained.is_empty() || (staging && retain_prior);
            let mut dec = Decoder::new(db, src.clone(), state, keep_text, retained);
            dec.writes = writes;
            dec.record_completions = mode == TextRead::Completion;
            dec.reply_media = match mode {
                TextRead::Turn(selection) => Some(selection),
                _ => None,
            };
            if staging && retain_prior {
                dec.retain_from(&live_key)?;
            }
            if harness == "antigravity" && !py::truthy_opt(dec.s.get("sid")) {
                let native = native_agy(&path);
                let public: String = native.chars().take(6).collect();
                dec.meta(harness, Some(&Value::String(native.clone())), "parent", None, Some(&public));
            }
            let start_cursor = cursor;
            // An overlong native line can span many transactions. Its private scan
            // offset is independent of the public complete-record cursor. Reuse it
            // only when both the previous record and the scanned tail still match.
            if let Some(native) = grok_replay {
                rows = native.decode(&path, &mut dec)?;
                cursor = size;
            }
            let mut skip_offset = None;
            if check.is_some() && resume {
                if let Some(pos) = prior_state
                    .get("checked_skip")
                    .and_then(Value::as_u64)
                    .filter(|pos| *pos > cursor && *pos <= size)
                {
                    let anchor = digest_at(&mut f, pos.saturating_sub(ANCHOR), pos.min(ANCHOR))?;
                    if prior_state.get("checked_skip_anchor").and_then(Value::as_str) == Some(&anchor) {
                        skip_offset = Some(pos);
                    }
                }
            }
            f.seek(SeekFrom::Start(skip_offset.unwrap_or(cursor)))?;
            let mut reader = BufReader::with_capacity(1 << 20, f.try_clone()?);
            let mut lines = 0;
            let mut more = false;
            const CHUNK_BYTES: u64 = 256 * 1024;
            while cursor < size {
                if check.is_some() && (lines >= 128 || cursor - start_cursor >= CHUNK_BYTES) {
                    more = true;
                    break;
                }
                let pos = cursor;
                let mut tell = skip_offset.unwrap_or(pos);
                let (line_limit, _) = limits();
                let scan_limit = if skip_offset.is_some() { CHUNK_BYTES } else { line_limit + 1 };
                let mut raw = readline(&mut reader, (size - tell).min(scan_limit), &mut tell)?;
                let oversized = skip_offset.is_some() || raw.len() as u64 > line_limit;
                if oversized && check.is_none() {
                    while !raw.is_empty() && raw.last() != Some(&b'\n') && tell < size {
                        raw = readline(&mut reader, (size - tell).min(1024 * 1024), &mut tell)?;
                    }
                }
                if raw.last() != Some(&b'\n') {
                    if oversized && check.is_some() {
                        skip_offset = Some(tell);
                        more = tell < size;
                    }
                    break;
                }
                skip_offset = None;
                cursor = tell;
                lines += 1;
                if oversized {
                    skipped += 1;
                    continue;
                }
                if let Some(hash) = &mut receipt {
                    hash.update(&raw);
                }
                match serde_json::from_slice::<Value>(&raw) {
                    Ok(Value::Object(row)) => {
                        match harness {
                            "codex" => dec.codex(&row, pos)?,
                            "claude" => dec.claude(&row, pos)?,
                            _ => dec.antigravity(&row, pos)?,
                        }
                        rows += 1;
                    }
                    Ok(_) => {}
                    Err(_) => skipped += 1,
                }
            }
            dec.writes.flush()?;
            let mut state = dec.s;
            for field in [
                "receipt_sha256",
                "checked_more",
                "checked_base",
                "checked_skipped",
                "checked_skip",
                "checked_skip_anchor",
            ] {
                state.shift_remove(field);
            }
            if more {
                state.insert("checked_more".into(), Value::Bool(true));
                if staging {
                    state.insert("checked_base".into(), Value::String(baseline()));
                    state.insert("checked_skipped".into(), Value::from(skipped));
                }
            }
            if let Some(pos) = skip_offset {
                let anchor = digest_at(&mut f, pos.saturating_sub(ANCHOR), pos.min(ANCHOR))?;
                state.insert("checked_skip".into(), Value::from(pos));
                state.insert("checked_skip_anchor".into(), Value::String(anchor));
            }
            if check.is_some() {
                state.insert(
                    "checked_ingest".into(),
                    Value::from(if more || skip_offset.is_some() { 2 } else { 1 }),
                );
            }
            state.insert("parser_revision".into(), Value::from(limits().1));
            let text_complete = keep_text || (resume && cursor == start_cursor && py::truthy_opt(prior_state.get("text_complete")));
            state.insert("text_complete".into(), Value::Bool(text_complete));
            // Only a receipt read can vouch for the complete prefix. Ordinary
            // syncs and older cursors remain usable and get verified on demand.
            if let Some(hash) = receipt.filter(|_| skipped == 0) {
                state.insert("receipt_sha256".into(), Value::String(format!("{:x}", hash.finalize())));
            }
            let sid = state.get("sid").and_then(Value::as_str).map(str::to_owned);
            verify_static_binding(db, sid.as_deref(), account.as_deref())?;
            // Context upgrades are explicit; money and account identity never follow the filename.
            let (head, anchor) = match &grok {
                Some(native) => (native.head.clone(), native.anchor.clone()),
                None => (
                    digest_at(&mut f, 0, ANCHOR.min(cursor))?,
                    digest_at(&mut f, cursor.saturating_sub(ANCHOR), ANCHOR.min(cursor))?,
                ),
            };
            let keep_column = keep_text || retained_nonempty || (resume && prev_i("keep_text") != 0);
            let hidden = staging && more;
            let mut destination = src;
            if staging && !more {
                // Publish the fully checked replacement in the same transaction as its final cursor.
                // The old rows remain visible in every earlier committed transaction.
                db.execute("DELETE FROM sources WHERE src=?", [&live_key])?;
                dec.writes.execute(
                    "INSERT INTO sources(src,harness) VALUES(?,?)",
                    vec![text(&live_key), text(harness)],
                    None,
                )?;
                dec.writes.flush()?;
                for sql in [
                    "UPDATE exchanges SET src=? WHERE src=?",
                    "UPDATE calls SET src=? WHERE src=?",
                    "UPDATE tools SET src=? WHERE src=?",
                    "UPDATE native_meter_segments SET src=? WHERE src=?",
                ] {
                    db.execute(sql, params![live_key, staging_key])?;
                }
                db.execute("DELETE FROM sources WHERE src=?", [&staging_key])?;
                destination = &live_key;
            }
            // Unpublished rows carry no session, parent, account, or skipped count in public
            // projections. Their verified decoder state carries the private replay position.
            let visible = |k: &str| if hidden { Sql::Null } else { bind_opt(state.get(k)) };
            dec.writes.execute(
                "UPDATE sources SET sid=?,session_key=?,parent=?,kind=?,account=?,project=?,state=?,
                cursor=?,dev=?,inode=?,size=?,mtime=?,anchor=?,head=?,keep_text=?,skipped=?,complete_rows=?
                WHERE src=?",
                vec![
                    visible("sid"),
                    visible("session_key"),
                    visible("parent"),
                    visible("kind"),
                    opt_text(account.filter(|_| !hidden)),
                    opt_text(project.filter(|_| !hidden)),
                    text(py::dumps(&Value::Object(state.clone()), py::COMPACT)),
                    int(cursor as i64),
                    text(&signature.0),
                    text(&signature.1),
                    int(signature.2),
                    text(&signature.3),
                    text(anchor),
                    text(head),
                    int(i64::from(keep_column)),
                    int(if hidden { 0 } else { skipped }),
                    int(rows),
                    text(destination),
                ],
                None,
            )?;
            dec.writes.flush()?;
            #[cfg(unix)]
            if check.is_some() {
                let now = fs::metadata(&path)?;
                if info.dev() != now.dev()
                    || info.ino() != now.ino()
                    || now.len() < size
                    || (now.len() == size && (info.mtime(), info.mtime_nsec()) != (now.mtime(), now.mtime_nsec()))
                {
                    changed("The source changed during checked ingestion; retry the file")?;
                }
            }
            verify_read(&f)?;
            let action = if staging || !resume { "indexed" } else { "appended" };
            if hidden {
                return Ok((action, cursor - start_cursor, true));
            }
            let sids: BTreeSet<String> = [old_sid, sid].into_iter().flatten().collect();
            for sid in sids {
                db.execute("UPDATE sources SET active=0 WHERE sid=? AND active!=0", [&sid])?;
                db.execute(
                    "UPDATE sources SET active=1 WHERE src=(SELECT src FROM sources WHERE sid=?
                    ORDER BY complete_rows DESC,cursor DESC,keep_text DESC,src ASC LIMIT 1)",
                    [&sid],
                )?;
            }
            Ok((action, cursor - start_cursor, more))
        })
    };
    // Read through the initial size of this descriptor. A busy writer can append
    // during a pass without expanding the amount of work promised by that pass.
    let mut first = None;
    let mut scanned = 0;
    loop {
        let (status, bytes, more) = chunk()?;
        scanned += bytes;
        first.get_or_insert(status);
        if !more {
            return Ok((first.unwrap_or(status), scanned));
        }
    }
}

static SAFE_ACCOUNT: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"^[A-Za-z0-9_-]{1,128}\z").unwrap());
static SAFE_PROJECT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"^[A-Za-z0-9_-]{1,80}\z").unwrap());
static SAFE_SESSION: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"^[A-Za-z0-9_-]{1,160}\z").unwrap());

pub fn safe_account(s: &str) -> bool {
    SAFE_ACCOUNT.is_match(s)
}

pub struct SyncArgs {
    pub codex: Vec<String>,
    pub claude: Vec<String>,
    pub agy: Vec<String>,
    pub rebuild: bool,
    pub include_text: bool,
    pub account: Option<String>,
    pub project: Option<String>,
}

pub fn cmd_sync(db: &Connection, args: &SyncArgs, out: &mut dyn Write) -> Result<()> {
    cmd_sync_with_grok(db, args, &[], out)
}

/// Sync the selected sources, including explicit Grok Build profiles.
/// With no explicit roots, both sync entry points discover every client.
pub fn cmd_sync_with_grok(db: &Connection, args: &SyncArgs, grok: &[String], out: &mut dyn Write) -> Result<()> {
    let provided: Vec<(&'static str, &String)> = args
        .codex
        .iter()
        .map(|p| ("codex", p))
        .chain(args.claude.iter().map(|p| ("claude", p)))
        .chain(args.agy.iter().map(|p| ("antigravity", p)))
        .chain(grok.iter().map(|p| ("grok", p)))
        .collect();
    let account = args.account.clone().filter(|a| !a.is_empty());
    let project = args.project.clone().filter(|p| !p.is_empty());
    if (account.is_some() || project.is_some()) && provided.len() != 1 {
        return value("Account and project bindings require one explicit, verified transcript root");
    }
    if let Some(a) = &account {
        if !SAFE_ACCOUNT.is_match(a) {
            return value("Use an opaque account label without email or path components");
        }
    }
    if let Some(p) = &project {
        if !SAFE_PROJECT.is_match(p) {
            return value("Project must be a public-safe short alias");
        }
    }
    for (_, p) in &provided {
        #[cfg(windows)]
        let _parents = {
            let path = expanduser(p);
            let held = crate::windows::parents(&path, false)?;
            if is_symlink(&path) {
                return value("Use a local transcript without a link or junction");
            }
            held
        };
        if entry_metadata(expanduser(p)).is_err() && path_metadata(expanduser(p)).is_err() {
            return value("Explicit transcript source does not exist");
        }
        if path_metadata(expanduser(p)).is_err() {
            return value("Explicit transcript source does not exist");
        }
    }
    let roots: Vec<(&str, PathBuf)> = if provided.is_empty() {
        default_roots()
    } else {
        provided.iter().map(|(h, p)| (*h, expanduser(p))).collect()
    };
    let mut counts: Map<String, Value> = Map::new();
    for k in ["indexed", "appended", "unchanged", "ignored", "unavailable", "bytes_processed"] {
        counts.insert(k.into(), Value::from(0));
    }
    let bump = |counts: &mut Map<String, Value>, k: &str, n: u64| {
        let current = counts.get(k).and_then(Value::as_u64).unwrap_or(0);
        counts.insert(k.into(), Value::from(current + n));
    };
    let mut seen = HashSet::new();
    let opts = SyncOptions {
        keep_text: args.include_text,
        account,
        project,
        rebuild: args.rebuild,
        read_exchange: None,
    };
    for (h, root) in roots {
        // A wrapper following one writer needs a failed read to remain eligible for retry.
        // A folder scan can keep indexing other sessions during a rewrite.
        let one_grok = h == "grok" && !normalize(&root).ends_with("agent-host/sessions");
        let paths = discover(h, &root);
        if one_grok && paths.is_empty() {
            return value("Choose the meta.json file of a Grok Build session.");
        }
        for path in paths {
            let source = (h, path_str(&absolute(&path)));
            if !seen.insert(source) {
                continue;
            }
            match sync_file(db, h, &path, &opts) {
                Ok((status, bytes)) => {
                    bump(&mut counts, status, 1);
                    bump(&mut counts, "bytes_processed", bytes);
                }
                Err(Error::Io(e))
                    if !one_grok
                        && (matches!(e.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound)
                            || (h == "grok" && matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::WouldBlock))) =>
                {
                    bump(&mut counts, "unavailable", 1);
                }
                Err(e) => return Err(e),
            }
        }
    }
    let skipped: i64 = db.query_row("SELECT coalesce(sum(skipped),0) FROM sources", [], |r| r.get(0))?;
    counts.insert("skipped_records".into(), Value::from(skipped));
    #[cfg(unix)]
    let indexed_any =
        counts.get("indexed").and_then(Value::as_u64).unwrap_or(0) > 0 || counts.get("appended").and_then(Value::as_u64).unwrap_or(0) > 0;
    #[cfg(unix)]
    if indexed_any {
        pricing::maybe_auto_refresh_rates(|| {
            has_unpriced_model(db)
                .unwrap_or(false)
                .then(|| recent_models_in_use(db).unwrap_or_default())
        });
    }
    writeln!(out, "{}", py::dumps(&Value::Object(counts), py::DEFAULT.sorted()))?;
    Ok(())
}

#[cfg(unix)]
fn has_unpriced_model(db: &Connection) -> Result<bool> {
    let mut stmt = db.prepare_cached(
        "SELECT DISTINCT s.harness, c.model \
         FROM calls c JOIN sources s ON s.src=c.src \
         WHERE s.active=1 AND c.model!='' AND c.model!='unknown'",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let provider = provider_for(&row.get::<_, String>(0)?);
        let model: String = row.get(1)?;
        if let Some(provider) = provider {
            if crate::pricing::reference_rates(Some(provider), Some(&model)).is_none() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(unix)]
pub(crate) fn recent_models_in_use(db: &Connection) -> Result<Vec<(String, String)>> {
    let max_ts: Option<f64> = db.query_row("SELECT max(timestamp) FROM calls", [], |r| r.get(0))?;
    let Some(latest) = max_ts else {
        return Ok(Vec::new());
    };
    let cutoff = latest - 30.0 * 86_400.0;
    let mut stmt = db.prepare_cached(
        "SELECT DISTINCT s.harness, c.model \
         FROM calls c JOIN sources s ON s.src=c.src \
         WHERE c.timestamp>=? AND s.active=1 AND c.model!='' AND c.model!='unknown'",
    )?;
    let mut rows = stmt.query([cutoff])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let provider = provider_for(&row.get::<_, String>(0)?);
        let model: String = row.get(1)?;
        if let Some(provider) = provider {
            out.push((provider.to_owned(), model));
        }
    }
    Ok(out)
}

/// `datetime.combine(date.fromisoformat(value), midnight, utc).timestamp()`.
pub fn validate_date(value: &str) -> Result<f64> {
    parser::iso_date(value).map(|days| (days * 86400) as f64).map_err(Error::Value)
}

#[derive(Default)]
pub struct Filters {
    pub since: Option<String>,
    pub until: Option<String>,
    pub project: Option<String>,
}

fn filters(args: &Filters, alias: &str) -> Result<(String, Vec<Sql>)> {
    let mut clauses = Vec::new();
    let mut values = Vec::new();
    if let Some(since) = args.since.as_deref().filter(|s| !s.is_empty()) {
        clauses.push(format!("{alias}.started>=?"));
        values.push(Sql::Real(validate_date(since)?));
    }
    if let Some(until) = args.until.as_deref().filter(|s| !s.is_empty()) {
        clauses.push(format!("{alias}.started<?"));
        values.push(Sql::Real(validate_date(until)?));
    }
    if let Some(project) = args.project.as_deref().filter(|s| !s.is_empty()) {
        clauses.push(format!("{alias}.project=?"));
        values.push(text(project));
    }
    let clause = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    Ok((clause, values))
}

/// Unknown or custom model names can contain private fine-tune slugs or gateway aliases.
fn public_model(model: &Value) -> Value {
    if let Some(name) = model.as_str() {
        if pricing::catalog()
            .values()
            .any(|models| models.as_object().is_some_and(|m| m.contains_key(name)))
        {
            return model.clone();
        }
    }
    Value::String("unknown".into())
}

fn add(entry: &mut Map<String, Value>, k: &str, n: i64) {
    let current = entry.get(k).and_then(Value::as_i64).unwrap_or(0);
    entry.insert(k.into(), Value::from(current + n));
}

fn sql_rows(db: &Connection, sql: &str, values: &[Sql]) -> Result<Vec<Vec<Value>>> {
    let mut statement = db.prepare(sql)?;
    let n = statement.column_count();
    let rows = statement.query_map(params_from_iter(values.iter()), |r| {
        (0..n).map(|i| Ok(db::cell(r.get_ref(i)?))).collect()
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn sort_key(v: &Value) -> String {
    v.as_str().map(str::to_owned).unwrap_or_default()
}

pub fn daily(db: &Connection, args: &Filters) -> Result<Value> {
    let (clause, values) = filters(args, "e")?;
    let mut totals: Vec<((String, String, String), Map<String, Value>)> = Vec::new();
    let mut index: HashMap<(String, String, String), usize> = HashMap::new();
    let mut group = |day: &Value, provider: &Value, model: &Value| -> usize {
        let public = public_model(model);
        let k = (sort_key(day), sort_key(provider), sort_key(&public));
        if let Some(i) = index.get(&k) {
            return *i;
        }
        let entry = object([
            ("day", day.clone()),
            ("provider", provider.clone()),
            ("model", public),
            ("exchanges", Value::from(0)),
            ("completed", Value::from(0)),
            ("calls", Value::from(0)),
            ("input", Value::from(0)),
            ("cache_read", Value::from(0)),
            ("cache_write", Value::from(0)),
            ("output", Value::from(0)),
            ("tool_calls", Value::from(0)),
            ("tool_ms", Value::from(0)),
            ("timed_tools", Value::from(0)),
        ]);
        totals.push((k.clone(), entry.as_object().unwrap().clone()));
        index.insert(k, totals.len() - 1);
        totals.len() - 1
    };
    let to_i = |v: &Value| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).unwrap_or(0);
    let selected = format!(" FROM trail_exchanges e{clause}");
    let rows = sql_rows(
        db,
        &format!("SELECT date(e.started,'unixepoch'), e.harness, e.model, count(*),\n          sum(e.status='completed'){selected} GROUP BY 1,2,3"),
        &values,
    )?;
    let mut pending = Vec::new();
    for r in rows {
        let i = group(&r[0], &r[1], &r[2]);
        pending.push((i, vec![("exchanges", to_i(&r[3])), ("completed", to_i(&r[4]))]));
    }
    let rows = sql_rows(
        db,
        &format!(
            "SELECT date(c.timestamp,'unixepoch'),e.harness,c.model,count(*),
           sum(c.input),sum(c.cache_read),sum(c.cache_write),sum(c.output)
           FROM trail_exchanges e JOIN trail_usage c ON c.exchange_id=e.id{clause} GROUP BY 1,2,3"
        ),
        &values,
    )?;
    for r in rows {
        let i = group(&r[0], &r[1], &r[2]);
        let fields = ["calls", "input", "cache_read", "cache_write", "output"];
        pending.push((i, fields.iter().zip(&r[3..]).map(|(k, v)| (*k, to_i(v))).collect()));
    }
    let rows = sql_rows(
        db,
        &format!(
            "SELECT date(t.started,'unixepoch'),e.harness,e.model,count(*),
           coalesce(round(sum((t.ended-t.started)*1000)),0),count(t.ended)
           FROM trail_exchanges e JOIN trail_tools t ON t.exchange_id=e.id{clause} GROUP BY 1,2,3"
        ),
        &values,
    )?;
    for r in rows {
        let i = group(&r[0], &r[1], &r[2]);
        let fields = ["tool_calls", "tool_ms", "timed_tools"];
        pending.push((i, fields.iter().zip(&r[3..]).map(|(k, v)| (*k, to_i(v))).collect()));
    }
    for (i, adds) in pending {
        for (k, n) in adds {
            add(&mut totals[i].1, k, n);
        }
    }
    totals.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(object([
        ("schema", Value::String("vapor-trail.buildlog.v1".into())),
        ("days", Value::Array(totals.into_iter().map(|(_, v)| Value::Object(v)).collect())),
        (
            "coverage",
            object([
                ("usage", Value::String("observed calls or cumulative deltas".into())),
                ("time", Value::String("UTC".into())),
                ("tool_ms", Value::String("sum of paired tool intervals".into())),
                ("scope", Value::String("selected local exchanges".into())),
            ]),
        ),
    ]))
}

fn f(m: &Map<String, Value>, k: &str) -> f64 {
    m.get(k).and_then(Value::as_f64).unwrap_or(0.0)
}

pub fn exchange_detail(db: &Connection, eid: &str, include_text: bool) -> Result<Map<String, Value>> {
    let Some(row) = db::first(db, "SELECT * FROM trail_exchanges WHERE id=?", [eid])? else {
        return value("Unknown exchange");
    };
    let segments =
        if db::s(&row, "harness") == Some("codex") && db::s(&row, "kind") != Some("worker") && py::truthy_opt(row.get("native_turn")) {
            db::maps(
                db,
                "SELECT * FROM trail_exchanges WHERE session_id=? AND native_turn=?
            ORDER BY started,(SELECT min(rowid) FROM exchanges WHERE id=trail_exchanges.id)",
                params_from_iter([bind_opt(row.get("session_id")), bind_opt(row.get("native_turn"))]),
            )?
        } else {
            vec![row]
        };
    let first = &segments[0];
    let last = &segments[segments.len() - 1];
    let ids: Vec<Value> = segments.iter().map(|r| r["id"].clone()).collect();
    let ids_json = py::dumps(&Value::Array(ids), py::DEFAULT);
    let mut result = first.clone();
    if Some(eid) != db::s(first, "id") {
        result.insert("selected_exchange_id".into(), Value::String(eid.into()));
    }
    let ended = segments.iter().map(|r| f(r, "ended")).fold(f64::NEG_INFINITY, f64::max);
    let ended_value = segments
        .iter()
        .map(|r| r["ended"].clone())
        .fold(None::<Value>, |best, v| match best {
            Some(b) if b.as_f64().unwrap_or(0.0) >= v.as_f64().unwrap_or(0.0) => Some(b),
            _ => Some(v),
        });
    result.insert("ended".into(), ended_value.unwrap_or_else(|| py::float_value(ended)));
    result.insert("status".into(), last["status"].clone());
    result.insert(
        "words".into(),
        Value::from(segments.iter().map(|r| db::i(r, "words").unwrap_or(0)).sum::<i64>()),
    );
    result.insert(
        "chars".into(),
        Value::from(segments.iter().map(|r| db::i(r, "chars").unwrap_or(0)).sum::<i64>()),
    );
    let mut prompts: Vec<Map<String, Value>> = segments
        .iter()
        .filter(|r| db::i(r, "words").unwrap_or(0) > 0)
        .map(|r| {
            object([
                ("id", r["id"].clone()),
                ("started", r["started"].clone()),
                ("words", r["words"].clone()),
                ("chars", r["chars"].clone()),
            ])
            .as_object()
            .unwrap()
            .clone()
        })
        .collect();
    if include_text {
        let content: HashMap<String, Map<String, Value>> = db::maps(
            db,
            "SELECT e.id,e.prompt,e.final FROM exchanges e
            JOIN sources s ON s.src=e.src WHERE e.id IN (SELECT value FROM json_each(?))
            AND s.active=1 AND e.blocked=0",
            [&ids_json],
        )?
        .into_iter()
        .map(|r| (db::s(&r, "id").unwrap_or_default().to_owned(), r))
        .collect();
        let lookup = |id: &Value, k: &str| -> Result<Value> {
            let id = id.as_str().unwrap_or_default();
            content.get(id).map(|r| r[k].clone()).ok_or_else(|| Error::Key(id.to_owned()))
        };
        for prompt in &mut prompts {
            let t = lookup(&prompt["id"], "prompt")?;
            prompt.insert("text".into(), t);
        }
        result.insert("prompts".into(), Value::Array(prompts.into_iter().map(Value::Object).collect()));
        result.insert("prompt".into(), lookup(&first["id"], "prompt")?);
        result.insert("final".into(), lookup(&last["id"], "final")?);
    } else {
        result.insert("prompts".into(), Value::Array(prompts.into_iter().map(Value::Object).collect()));
    }
    let usage = db::maps(
        db,
        "SELECT * FROM trail_usage
        WHERE exchange_id IN (SELECT value FROM json_each(?)) ORDER BY timestamp,call_id",
        [&ids_json],
    )?;
    result.insert("usage".into(), Value::Array(usage.into_iter().map(Value::Object).collect()));
    let tools = db::maps(
        db,
        "SELECT * FROM trail_tools
        WHERE exchange_id IN (SELECT value FROM json_each(?)) ORDER BY started,tool_id",
        [&ids_json],
    )?;
    let mut intervals: Vec<(f64, f64)> = tools
        .iter()
        .filter(|t| !t["ended"].is_null())
        .map(|t| (f(t, "started"), f(t, "ended")))
        .collect();
    intervals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let total_tools = tools.len();
    result.insert("tools".into(), Value::Array(tools.into_iter().map(Value::Object).collect()));
    let mut union = 0.0f64;
    let mut until = f64::NEG_INFINITY;
    for (start, end) in &intervals {
        union += 0.0f64.max(end - start.max(until));
        until = until.max(*end);
    }
    let started = f(&result, "started");
    let ended = f(&result, "ended");
    let completed = db::s(&result, "status") == Some("completed");
    let summed = py::sum_floats(intervals.iter().map(|(s, e)| e - s)).as_f64();
    result.insert(
        "timing".into(),
        object([
            (
                "observed_elapsed_ms",
                if ended > started || completed {
                    Value::from(py::round_int((ended - started) * 1000.0))
                } else {
                    Value::Null
                },
            ),
            (
                "summed_tool_ms",
                if intervals.is_empty() {
                    Value::Null
                } else {
                    Value::from(py::round_int(1000.0 * summed))
                },
            ),
            (
                "overlapping_tool_union_ms",
                if intervals.is_empty() {
                    Value::Null
                } else {
                    Value::from(py::round_int(1000.0 * union))
                },
            ),
            ("timed_tools", Value::from(intervals.len())),
            ("total_tools", Value::from(total_tools)),
        ]),
    );
    Ok(result)
}

fn on_demand_text(db: &Connection, record: &Map<String, Value>, source: Option<&str>) -> Result<Option<Map<String, Value>>> {
    let harness = db::s(record, "harness").unwrap_or_default().to_owned();
    let registered: HashSet<String> = db
        .prepare("SELECT src FROM sources WHERE sid=? AND harness=?")?
        .query_map(params_from_iter([bind_opt(record.get("session_id")), text(&harness)]), |r| {
            r.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<_>>()?;
    let paths: Vec<PathBuf> = match source {
        Some(s) => vec![expanduser(s)],
        None => default_roots()
            .into_iter()
            .filter(|(h, _)| *h == harness)
            .flat_map(|(h, root)| discover(h, &root))
            .collect(),
    };
    let prompt_ids: Vec<String> = record["prompts"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| p.get("id").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let record_id = db::s(record, "id").unwrap_or_default().to_owned();
    for p in paths {
        if !registered.contains(&key(&[&harness, &path_str(&absolute(&p))])) {
            continue;
        }
        if is_symlink(&p) || !path_metadata(&p).map(|m| m.is_file()).unwrap_or(false) {
            continue;
        }
        // Native adapters recheck the session ID, exchange ID, and mail exclusions.
        // Only this exchange's human prompt and final answer can enter the in-memory database.
        let tmp = open_db(":memory:")?;
        let ids = if prompt_ids.is_empty() {
            vec![record_id.clone()]
        } else {
            prompt_ids.clone()
        };
        sync_file(
            &tmp,
            &harness,
            &p,
            &SyncOptions {
                read_exchange: Some(ids.clone()),
                ..Default::default()
            },
        )?;
        let ids_json = py::dumps(&Value::Array(ids.iter().map(|i| Value::String(i.clone())).collect()), py::DEFAULT);
        let blocked: Option<i64> = tmp
            .query_row(
                "SELECT 1 FROM exchanges WHERE blocked=1 AND id IN (SELECT value FROM json_each(?))",
                [&ids_json],
                |r| r.get(0),
            )
            .optional()?;
        if blocked.is_some() {
            return value("The selected source is excluded by the transcript privacy filters");
        }
        let hit: Option<i64> = tmp
            .query_row(
                "SELECT 1 FROM trail_exchanges WHERE id=? AND session_id=?",
                params_from_iter([text(&record_id), bind_opt(record.get("session_id"))]),
                |r| r.get(0),
            )
            .optional()?;
        if hit.is_some() {
            let detail = exchange_detail(&tmp, &record_id, true)?;
            let ids_of = |v: &Value| -> Vec<Value> {
                v.as_array()
                    .map(|a| a.iter().map(|p| p.get("id").cloned().unwrap_or(Value::Null)).collect())
                    .unwrap_or_default()
            };
            if ids_of(&detail["prompts"]) != ids_of(&record["prompts"]) {
                return value("The source turn changed; sync the index before reading its text");
            }
            let mut text_fields = Map::new();
            for k in ["prompt", "prompts", "final"] {
                text_fields.insert(k.into(), detail[k].clone());
            }
            return Ok(Some(text_fields));
        }
    }
    if source.is_some() {
        return value("The selected source does not match this indexed exchange, is unavailable, or is excluded");
    }
    Ok(None)
}

pub fn cmd_show(db: &Connection, id: &str, include_text: bool, source: Option<&str>, out: &mut dyn Write) -> Result<()> {
    let source = source.filter(|s| !s.is_empty());
    if source.is_some() && !include_text {
        return value("--source requires --include-text");
    }
    let mut record = exchange_detail(db, id, include_text)?;
    if include_text {
        let missing_prompt = record["prompts"]
            .as_array()
            .is_some_and(|a| a.iter().any(|p| !py::truthy_opt(p.get("text"))));
        if source.is_some() || missing_prompt || !py::truthy_opt(record.get("final")) {
            match on_demand_text(db, &record, source)? {
                Some(fields) => {
                    for (k, v) in fields {
                        record.insert(k, v);
                    }
                    record.insert("text_source".into(), Value::String("on-demand".into()));
                }
                None => {
                    let retained = py::truthy_opt(record.get("prompt")) || py::truthy_opt(record.get("final"));
                    record.insert(
                        "text_source".into(),
                        Value::String(if retained { "retained" } else { "unavailable" }.into()),
                    );
                }
            }
        } else {
            record.insert("text_source".into(), Value::String("retained".into()));
        }
    }
    writeln!(out, "{}", py::dumps(&Value::Object(record), py::DEFAULT.unicode()))?;
    Ok(())
}

pub fn cmd_list(db: &Connection, args: &Filters, limit: i64, after: Option<&str>, out: &mut dyn Write) -> Result<()> {
    if !(1..=1000).contains(&limit) {
        return value("Limit must be between 1 and 1000");
    }
    let (mut clause, mut values) = filters(args, "e")?;
    if let Some(after) = after.filter(|a| !a.is_empty()) {
        let boundary: Option<(Sql, Sql)> = db
            .query_row("SELECT started,id FROM trail_exchanges WHERE id=?", [after], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let Some((started, id)) = boundary else {
            return value("Unknown pagination cursor");
        };
        clause.push_str(if clause.is_empty() { " WHERE " } else { " AND " });
        clause.push_str("(e.started,e.id)<(?,?)");
        values.push(started);
        values.push(id);
    }
    values.push(int(limit + 1));
    let mut statement = db.prepare(&format!(
        "SELECT e.* FROM trail_exchanges e{clause} ORDER BY e.started DESC,e.id DESC LIMIT ?"
    ))?;
    let names: Vec<String> = statement.column_names().into_iter().map(str::to_owned).collect();
    let rows: Vec<Map<String, Value>> = statement
        .query_map(params_from_iter(values.iter()), |r| db::row_map(r, &names))?
        .collect::<rusqlite::Result<_>>()?;
    let n = limit as usize;
    let next = if rows.len() > n { rows[n - 1]["id"].clone() } else { Value::Null };
    let exchanges: Vec<Value> = rows.into_iter().take(n).map(Value::Object).collect();
    writeln!(
        out,
        "{}",
        py::dumps(&object([("exchanges", Value::Array(exchanges)), ("next", next)]), py::DEFAULT)
    )?;
    Ok(())
}

pub struct ExportArgs {
    pub filters: Filters,
    pub format: String,
    pub scope: Option<String>,
    pub output: Option<String>,
    pub include_text: bool,
}

fn write_exchanges(db: &Connection, args: &ExportArgs, out: &mut dyn Write) -> Result<()> {
    let (clause, values) = filters(&args.filters, "e")?;
    let mut emitted: HashSet<(String, String)> = HashSet::new();
    let rows = sql_rows(
        db,
        &format!("SELECT e.id,e.session_id,e.native_turn,e.harness,e.kind FROM trail_exchanges e{clause} ORDER BY e.started,e.id"),
        &values,
    )?;
    for row in rows {
        let grouped = row[3].as_str() == Some("codex") && row[4].as_str() != Some("worker") && py::truthy(&row[2]);
        let group = grouped.then(|| (py::str_of(&row[1]), py::str_of(&row[2])));
        if let Some(g) = &group {
            if emitted.contains(g) {
                continue;
            }
        }
        let mut record = exchange_detail(db, row[0].as_str().unwrap_or_default(), args.include_text)?;
        if let Some(g) = group {
            emitted.insert(g);
            if record.contains_key("selected_exchange_id") {
                // Date filters select turns by their first prompt.
                let mut check = values.clone();
                check.push(bind(&record["id"]));
                let sql = format!(
                    "SELECT 1 FROM trail_exchanges e{clause}{}e.id=?",
                    if clause.is_empty() { " WHERE " } else { " AND " }
                );
                let root: Option<i64> = db.query_row(&sql, params_from_iter(check.iter()), |r| r.get(0)).optional()?;
                if root.is_none() {
                    continue;
                }
                record.shift_remove("selected_exchange_id");
            }
        }
        record.insert("schema".into(), Value::String("vapor-trail.exchange.v1".into()));
        writeln!(out, "{}", py::dumps(&Value::Object(record), py::COMPACT.unicode()))?;
    }
    Ok(())
}

/// Write to `path` through a synced temporary file in the same folder.
pub fn atomic_write(path: &Path, body: impl FnOnce(&mut dyn Write) -> Result<()>) -> Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    #[cfg(windows)]
    let _parents = {
        let held = crate::windows::parents(path, false)?;
        match path_metadata(path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Ok(meta) if meta.is_file() => {}
            _ => return value("Choose a regular local export file without links"),
        }
        held
    };
    let (scratch, file) = temp_file(parent, "tmp")?;
    let result = (|| -> Result<()> {
        let mut writer = io::BufWriter::new(file);
        body(&mut writer)?;
        let file = writer.into_inner().map_err(|e| Error::Io(e.into_error()))?;
        file.sync_all()?;
        drop(file);
        fs::rename(&scratch, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&scratch);
    }
    result
}

pub fn cmd_export(db: &Connection, args: &ExportArgs, out: &mut dyn Write) -> Result<()> {
    let scope = args.scope.as_deref().filter(|s| !s.is_empty());
    let has = |s: &Option<String>| s.as_deref().is_some_and(|s| !s.is_empty());
    if scope.is_some() && (args.format != "buildlog" || has(&args.filters.since) || has(&args.filters.until) || has(&args.filters.project))
    {
        return value("A reviewed buildlog scope sets its own observation boundaries");
    }
    if args.include_text && args.format != "exchanges" {
        return value("Text is available only in private exchanges export");
    }
    let data = if let Some(scope) = scope {
        let raw = fs::read_to_string(scope)?;
        Some(crate::buildlog::scoped_export(db, &serde_json::from_str(&raw)?)?)
    } else if args.format == "buildlog" {
        Some(daily(db, &args.filters)?)
    } else {
        None
    };
    let write = |w: &mut dyn Write| -> Result<()> {
        match &data {
            Some(d) => {
                writeln!(w, "{}", py::dumps(d, py::COMPACT.unicode()))?;
                Ok(())
            }
            None => write_exchanges(db, args, w),
        }
    };
    match args.output.as_deref().filter(|o| !o.is_empty()) {
        Some(output) => atomic_write(&expanduser(output), write),
        None => write(out),
    }
}

pub fn bind_window(db: &Connection, provider: &str, session: &str, account: &str, start: f64, end: f64, out: &mut dyn Write) -> Result<()> {
    if !SAFE_ACCOUNT.is_match(account) || !SAFE_SESSION.is_match(session) {
        return value("Use a native session ID and an opaque account alias");
    }
    let valid = |t: f64| t.is_finite() && (0.0..253402300800.0).contains(&t);
    if !valid(start) || !valid(end) || end <= start {
        return value("Invalid runner lease interval");
    }
    let Some(harness) = harness_for(provider) else {
        return value("Unknown provider for the billing window");
    };
    let sid = session_key(harness, session);
    transaction(db, "BEGIN IMMEDIATE", || {
        let conflict: Option<i64> = db
            .query_row(
                "SELECT 1 FROM billing_windows
            WHERE session=? AND start<? AND end>? AND account!=? LIMIT 1",
                params![sid, end, start, account],
                |r| r.get(0),
            )
            .optional()?;
        let static_conflict: Option<i64> = db
            .query_row(
                "SELECT 1 FROM sources WHERE sid=? AND account IS NOT NULL AND account!=?",
                params![sid, account],
                |r| r.get(0),
            )
            .optional()?;
        if conflict.is_some() || static_conflict.is_some() {
            return value("Conflicting verified account interval");
        }
        db.execute(
            "INSERT OR IGNORE INTO billing_windows VALUES(?,?,?,?)",
            params![sid, account, start, end],
        )?;
        Ok(())
    })?;
    let result = object([
        ("bound", Value::Bool(true)),
        ("session_key", Value::String(sid)),
        ("from", py::float_value(start)),
        ("until", py::float_value(end)),
    ]);
    writeln!(out, "{}", py::dumps(&result, py::DEFAULT))?;
    Ok(())
}

/// Python `sum()` over JSON numbers that are known to be floats.
pub fn sum_values<'a>(values: impl IntoIterator<Item = &'a Value>) -> Num {
    py::sum_floats(values.into_iter().filter_map(Value::as_f64))
}

#[cfg(test)]
#[path = "grok_tests.rs"]
mod grok_tests;
#[cfg(test)]
#[path = "index_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "meter_tests.rs"]
mod meter_tests;

// spec[verify fuel.price.catalog]
#[cfg(all(test, unix))]
#[test]
fn disabled_refresh_skips_model_scans_on_append() {
    use rusqlite::functions::FunctionFlags;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let dir = tests::Scratch::new();
    let path = dir.write("session.jsonl", &tests::native("rates"), false);
    let db = open_db(":memory:").unwrap();
    sync_file(&db, "codex", &path, &SyncOptions::default()).unwrap();
    db.execute("UPDATE calls SET model='unpriced-fixture'", []).unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&reads);
    db.create_scalar_function("count_read", 0, FunctionFlags::SQLITE_UTF8, move |_| {
        counter.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    })
    .unwrap();
    db.execute_batch("CREATE TEMP VIEW calls AS SELECT * FROM main.calls WHERE count_read()")
        .unwrap();
    assert!(has_unpriced_model(&db).unwrap());
    assert!(reads.swap(0, Ordering::Relaxed) > 0);

    // Unit tests disable automatic refresh. A bad row must still advance the cursor.
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"bad\n")
        .unwrap();
    let args = SyncArgs {
        codex: vec![path_str(&path)],
        claude: vec![],
        agy: vec![],
        include_text: false,
        account: None,
        project: None,
        rebuild: false,
    };
    let mut out = Vec::new();
    cmd_sync(&db, &args, &mut out).unwrap();
    let counts: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(counts["appended"], 1);
    assert_eq!(counts["skipped_records"], 1);
    assert_eq!(counts["bytes_processed"], 4);
    assert_eq!(reads.load(Ordering::Relaxed), 0);
}
