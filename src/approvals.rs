// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Approval requests that Vapor writes into the trail: `trail record-approvals` and
//! `trail approvals`.
//!
//! The Vapor wrapper reads a client's approval request off the screen, asks a judge,
//! and reports each change as an `ApprovalRecord` (`approval_updated` on Vapor's
//! `/v1/events`). Vapor appends those records here, one row per approval and state,
//! under the trail event kind `vapor.approval`.
//!
//! The table is created on first use and the database version does not change, so a
//! Trail that predates it still opens the database and ignores the table.
//!
//! Text stays out by default, as `trail sync` keeps prompts out: the command line,
//! the client's reason, the working folder, and the judge's reason are stored only
//! when the caller passes `--include-text`.

use crate::error::{value, Result};
use crate::py::object;
use rusqlite::types::Value as Sql;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde_json::{Map, Value};
use std::sync::LazyLock;

/// The trail event kind of an approval row, under Vapor's namespace.
pub const EVENT_KIND: &str = "vapor.approval";

const PROVIDERS: [&str; 3] = ["claude", "codex", "antigravity"];
const KINDS: [&str; 4] = ["command", "edit", "fetch", "tool"];
const STATES: [&str; 5] = ["reviewing", "approved", "escalated", "answered", "withdrawn"];
const MAX_ROWS: usize = 4096;
const MAX_PAYLOAD: u64 = 1_048_576;
const MAX_TEXT: usize = 4096;
/// The latest time Trail accepts, as `bind-window` does: the end of year 9999.
const MAX_SECS: u64 = 253_402_300_799;

static SAFE_ID: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^[A-Za-z0-9_.:@+-]{1,160}\z").unwrap());

// Each state occurs at most once per ID. An answer outranks an inferred withdrawal,
// and the first recorded answer wins even when later reports carry a later clock.
const CURRENT_APPROVALS: &str = "SELECT a.rowid AS seq,a.* FROM vapor_approvals a WHERE a.rowid=(
 SELECT b.rowid FROM vapor_approvals b WHERE b.approval_id=a.approval_id
 ORDER BY CASE b.state WHEN 'reviewing' THEN 0 WHEN 'escalated' THEN 1 WHEN 'withdrawn' THEN 2 ELSE 3 END DESC,
 b.rowid ASC LIMIT 1)";

pub fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS vapor_approvals (
         approval_id TEXT NOT NULL, state TEXT NOT NULL, session TEXT NOT NULL,
         provider TEXT NOT NULL, account TEXT NOT NULL, kind TEXT NOT NULL,
         summary TEXT, client_reason TEXT, cwd TEXT,
         judge_provider TEXT, judge_model TEXT, judge_account TEXT, rationale TEXT,
         requested_at INTEGER NOT NULL, decided_at INTEGER,
         PRIMARY KEY(approval_id,state));
        CREATE INDEX IF NOT EXISTS vapor_approvals_session ON vapor_approvals(session,requested_at);
    ",
    )?;
    let view = format!("CREATE VIEW trail_approvals AS {CURRENT_APPROVALS}");
    let installed: Option<String> = db
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE type='view' AND name='trail_approvals'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if installed.as_ref() != Some(&view) {
        db.execute_batch("SAVEPOINT approval_view")?;
        if let Err(err) = db.execute_batch(&format!("DROP VIEW IF EXISTS trail_approvals; {view}")) {
            db.execute_batch("ROLLBACK TO approval_view; RELEASE approval_view")?;
            return Err(err.into());
        }
        db.execute_batch("RELEASE approval_view")?;
    }
    Ok(())
}

/// One validated approval record, ready to insert.
struct Row {
    approval_id: String,
    state: &'static str,
    session: String,
    provider: &'static str,
    account: String,
    kind: &'static str,
    summary: Option<String>,
    client_reason: Option<String>,
    cwd: Option<String>,
    judge: Option<(&'static str, String, String)>,
    rationale: Option<String>,
    requested_at: u64,
    decided_at: Option<u64>,
}

fn one_of(m: &Map<String, Value>, key: &str, set: &[&'static str]) -> Result<&'static str> {
    match m.get(key).and_then(Value::as_str) {
        Some(v) => match set.iter().find(|s| **s == v) {
            Some(s) => Ok(s),
            None => value(format!("unknown {key}")),
        },
        None => value(format!("missing {key}")),
    }
}

fn id(m: &Map<String, Value>, key: &str) -> Result<String> {
    match m.get(key).and_then(Value::as_str) {
        Some(v) if SAFE_ID.is_match(v) => Ok(v.to_owned()),
        _ => value(format!("invalid {key}")),
    }
}

/// Text from the record, kept only when text is included, without control characters
/// and cut to a fixed length.
fn text(m: &Map<String, Value>, key: &str, keep: bool) -> Result<Option<String>> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(keep.then(|| s.chars().filter(|c| !c.is_control()).take(MAX_TEXT).collect())),
        Some(_) => value(format!("invalid {key}")),
    }
}

fn secs(m: &Map<String, Value>, key: &str) -> Result<Option<u64>> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_u64() {
            Some(n) if n <= MAX_SECS => Ok(Some(n)),
            _ => value(format!("invalid {key}")),
        },
    }
}

fn parse(record: &Value, include_text: bool) -> Result<Row> {
    let Some(m) = record.as_object() else {
        return value("expected an approval record object");
    };
    let session = id(m, "session_id")?;
    let approval_id = match m.get("approval_id").and_then(Value::as_str) {
        Some(a)
            if a.len() <= 200
                && a.strip_prefix(session.as_str())
                    .and_then(|r| r.strip_prefix('/'))
                    .is_some_and(|n| !n.is_empty() && n.len() <= 20 && n.bytes().all(|b| b.is_ascii_digit())) =>
        {
            a.to_owned()
        }
        _ => return value("approval_id must be the session id, a slash, and a sequence number"),
    };
    let judge = match m.get("judge") {
        None | Some(Value::Null) => None,
        Some(Value::Object(j)) => {
            let model = match j.get("model").and_then(Value::as_str) {
                Some(s) if !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control) => s.to_owned(),
                _ => return value("invalid judge model"),
            };
            Some((one_of(j, "provider", &PROVIDERS)?, model, id(j, "account_id")?))
        }
        Some(_) => return value("invalid judge"),
    };
    let requested_at = secs(m, "requested_at_secs")?.map_or_else(|| value("missing requested_at_secs"), Ok)?;
    let decided_at = secs(m, "decided_at_secs")?;
    if decided_at.is_some_and(|d| d < requested_at) {
        return value("decided_at_secs is before requested_at_secs");
    }
    Ok(Row {
        approval_id,
        state: one_of(m, "state", &STATES)?,
        session,
        provider: one_of(m, "provider", &PROVIDERS)?,
        account: id(m, "account_id")?,
        kind: one_of(m, "kind", &KINDS)?,
        summary: text(m, "summary", include_text)?,
        client_reason: text(m, "client_reason", include_text)?,
        cwd: text(m, "cwd", include_text)?,
        judge,
        rationale: text(m, "rationale", include_text)?,
        requested_at,
        decided_at,
    })
}

/// Appends approval records from a JSON array. Each `(approval_id, state)` is stored
/// once: a repeated record leaves the trail unchanged. The batch is validated whole and
/// stored in one transaction, or not at all.
pub fn record(db: &Connection, payload: &[u8], include_text: bool) -> Result<Value> {
    if payload.len() as u64 > MAX_PAYLOAD {
        return value("approval batch exceeds 1 MiB");
    }
    let rows = crate::cli::loads(payload)?;
    let rows = match rows.as_array() {
        Some(r) if r.len() <= MAX_ROWS => r,
        _ => return value("expected an array of at most 4096 approval records"),
    };
    let rows = rows.iter().map(|r| parse(r, include_text)).collect::<Result<Vec<_>>>()?;
    schema(db)?;
    db.execute_batch("SAVEPOINT record_approvals")?;
    let result = (|| -> Result<usize> {
        let mut stmt = db.prepare_cached("INSERT OR IGNORE INTO vapor_approvals VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")?;
        let mut added = 0;
        for r in &rows {
            let (jp, jm, ja) = match &r.judge {
                Some((p, m, a)) => (Some(*p), Some(m.as_str()), Some(a.as_str())),
                None => (None, None, None),
            };
            added += stmt.execute(params![
                r.approval_id,
                r.state,
                r.session,
                r.provider,
                r.account,
                r.kind,
                r.summary,
                r.client_reason,
                r.cwd,
                jp,
                jm,
                ja,
                r.rationale,
                r.requested_at as i64,
                r.decided_at.map(|d| d as i64),
            ])?;
        }
        Ok(added)
    })();
    match result {
        Ok(added) => {
            db.execute_batch("RELEASE record_approvals")?;
            Ok(object([
                ("recorded", Value::from(added)),
                ("unchanged", Value::from(rows.len() - added)),
            ]))
        }
        Err(e) => {
            db.execute_batch("ROLLBACK TO record_approvals; RELEASE record_approvals")?;
            Err(e)
        }
    }
}

/// Lists approval requests as `vapor.approval` trail events, oldest first. Without
/// `all`, each request appears once, in its latest state.
pub fn list(db: &Connection, session: Option<&str>, all: bool) -> Result<Value> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='view' AND name='trail_approvals')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(Value::Array(Vec::new()));
    }
    // A read-only trail may still have the view from an older writer.
    let projection = if all {
        "SELECT rowid AS seq,* FROM vapor_approvals"
    } else {
        CURRENT_APPROVALS
    };
    let mut sql = format!(
        "SELECT approval_id,state,session,provider,account,kind,summary,client_reason,cwd,
         judge_provider,judge_model,judge_account,rationale,requested_at,decided_at FROM ({projection})"
    );
    let mut args: Vec<Sql> = Vec::new();
    if let Some(s) = session {
        sql.push_str(" WHERE session=?");
        args.push(Sql::Text(s.to_owned()));
    }
    // The sequence after the slash orders a session's approvals: s/2 before s/10.
    sql.push_str(" ORDER BY requested_at, session, CAST(substr(approval_id, instr(approval_id,'/')+1) AS INTEGER), seq");
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |r| {
        let opt = |i: usize| -> rusqlite::Result<Value> { Ok(r.get::<_, Option<String>>(i)?.map_or(Value::Null, Value::String)) };
        let judge = match r.get::<_, Option<String>>(9)? {
            Some(p) => object([("provider", Value::String(p)), ("model", opt(10)?), ("account_id", opt(11)?)]),
            None => Value::Null,
        };
        Ok(object([
            ("event", Value::String(EVENT_KIND.to_owned())),
            ("approval_id", Value::String(r.get(0)?)),
            ("state", Value::String(r.get(1)?)),
            ("session_id", Value::String(r.get(2)?)),
            ("provider", Value::String(r.get(3)?)),
            ("account_id", Value::String(r.get(4)?)),
            ("kind", Value::String(r.get(5)?)),
            ("summary", opt(6)?),
            ("client_reason", opt(7)?),
            ("cwd", opt(8)?),
            ("judge", judge),
            ("rationale", opt(12)?),
            ("requested_at_secs", Value::from(r.get::<_, i64>(13)?)),
            ("decided_at_secs", r.get::<_, Option<i64>>(14)?.map_or(Value::Null, Value::from)),
        ]))
    })?;
    Ok(Value::Array(rows.collect::<rusqlite::Result<Vec<_>>>()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        schema(&db).unwrap();
        db
    }

    fn record_json(state: &str) -> Value {
        serde_json::json!({
            "type": "approval_updated",
            "approval_id": "vapor-1-2/3",
            "session_id": "vapor-1-2",
            "provider": "antigravity",
            "account_id": "agy-work",
            "kind": "command",
            "summary": "npm run seo:indexnow",
            "client_reason": "Notifies search engines",
            "cwd": "/work/site",
            "state": state,
            "judge": {"provider": "codex", "model": "sol", "account_id": "codex:managed:a"},
            "rationale": "Part of the SEO work the person asked for.",
            "requested_at_secs": 100,
            "decided_at_secs": 104
        })
    }

    fn batch(records: &[Value]) -> Vec<u8> {
        serde_json::to_vec(&Value::Array(records.to_vec())).unwrap()
    }

    // Pending the spec pin: trail.approval.recorded (vapor-spec#7).
    #[test]
    fn records_each_state_once_and_lists_the_latest() {
        let db = db();
        let mut reviewing = record_json("reviewing");
        reviewing["judge"] = Value::Null;
        reviewing["decided_at_secs"] = Value::Null;
        let out = record(&db, &batch(&[reviewing, record_json("approved")]), true).unwrap();
        assert_eq!(out, serde_json::json!({"recorded": 2, "unchanged": 0}));

        let listed = list(&db, Some("vapor-1-2"), false).unwrap();
        let rows = listed.as_array().unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row["event"], "vapor.approval");
        assert_eq!(row["state"], "approved");
        assert_eq!(row["summary"], "npm run seo:indexnow");
        assert_eq!(
            row["judge"],
            serde_json::json!({"provider": "codex", "model": "sol", "account_id": "codex:managed:a"})
        );
        assert_eq!(row["rationale"], "Part of the SEO work the person asked for.");
        assert_eq!(row["decided_at_secs"], 104);
        assert_eq!(list(&db, None, true).unwrap().as_array().unwrap().len(), 2);
        assert_eq!(list(&db, Some("other"), false).unwrap(), serde_json::json!([]));
    }

    // spec[verify trail.event.append-once]
    #[test]
    fn a_repeated_record_leaves_the_trail_unchanged() {
        let db = db();
        record(&db, &batch(&[record_json("escalated")]), true).unwrap();
        let before = list(&db, None, true).unwrap();
        let mut changed = record_json("escalated");
        changed["rationale"] = Value::String("different".into());
        let out = record(&db, &batch(&[record_json("escalated"), changed]), true).unwrap();
        assert_eq!(out, serde_json::json!({"recorded": 0, "unchanged": 2}));
        assert_eq!(list(&db, None, true).unwrap(), before);
    }

    #[test]
    fn a_final_state_wins_over_a_later_escalation_report() {
        let db = db();
        record(&db, &batch(&[record_json("answered"), record_json("escalated")]), true).unwrap();
        assert_eq!(list(&db, None, false).unwrap()[0]["state"], "answered");
    }

    #[test]
    fn approval_outranks_a_later_withdrawal_and_the_first_answer_stands() {
        let db = db();
        let mut withdrawn = record_json("withdrawn");
        withdrawn["decided_at_secs"] = serde_json::json!(200);
        record(&db, &batch(&[record_json("approved"), withdrawn]), true).unwrap();
        assert_eq!(list(&db, None, false).unwrap()[0]["state"], "approved");

        let db2 = Connection::open_in_memory().unwrap();
        schema(&db2).unwrap();
        let mut answered = record_json("answered");
        answered["decided_at_secs"] = serde_json::json!(90 + 20);
        record(&db2, &batch(&[answered, record_json("approved")]), true).unwrap();
        assert_eq!(list(&db2, None, false).unwrap()[0]["state"], "answered");
    }

    #[test]
    fn first_answer_survives_conflicting_receipts_in_an_existing_trail() {
        let db = db();
        // This is the view installed by older releases. Reading history must work
        // before the next writer upgrades it, including on a read-only connection.
        db.execute_batch(
            "DROP VIEW trail_approvals; CREATE VIEW trail_approvals AS
             SELECT a.rowid AS seq,a.* FROM vapor_approvals a WHERE a.rowid=(
              SELECT b.rowid FROM vapor_approvals b WHERE b.approval_id=a.approval_id
              ORDER BY CASE b.state WHEN 'reviewing' THEN 0 WHEN 'escalated' THEN 1 WHEN 'withdrawn' THEN 2 ELSE 3 END DESC,
              coalesce(b.decided_at,b.requested_at) DESC, b.rowid DESC LIMIT 1);",
        )
        .unwrap();
        for (state, when) in [("withdrawn", 120), ("answered", 110), ("approved", 130), ("escalated", 150)] {
            db.execute(
                "INSERT INTO vapor_approvals(approval_id,state,session,provider,account,kind,requested_at,decided_at)
                 VALUES('s/1',?,'s','claude','account','command',100,?)",
                params![state, when],
            )
            .unwrap();
        }
        db.execute_batch("PRAGMA query_only=ON").unwrap();
        assert_eq!(list(&db, Some("s"), false).unwrap()[0]["state"], "answered");
        assert_eq!(list(&db, Some("s"), true).unwrap().as_array().unwrap().len(), 4);
        db.execute_batch("PRAGMA query_only=OFF").unwrap();
        schema(&db).unwrap();
        let state: String = db.query_row("SELECT state FROM trail_approvals", [], |r| r.get(0)).unwrap();
        assert_eq!(state, "answered");
    }

    #[test]
    fn approvals_list_in_sequence_order_not_text_order() {
        let db = db();
        let mut second = record_json("approved");
        second["approval_id"] = Value::String("vapor-1-2/10".into());
        let mut first = record_json("approved");
        first["approval_id"] = Value::String("vapor-1-2/2".into());
        record(&db, &batch(&[second, first]), true).unwrap();
        let ids: Vec<_> = list(&db, None, false)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["approval_id"].clone())
            .collect();
        assert_eq!(ids, vec![serde_json::json!("vapor-1-2/2"), serde_json::json!("vapor-1-2/10")]);
    }

    #[test]
    fn listing_a_database_without_approvals_creates_nothing() {
        let db = Connection::open_in_memory().unwrap();
        assert_eq!(list(&db, None, false).unwrap(), serde_json::json!([]));
        let tables: i64 = db.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0)).unwrap();
        assert_eq!(tables, 0);
    }

    #[test]
    fn text_is_stored_only_when_included() {
        let db = db();
        record(&db, &batch(&[record_json("approved")]), false).unwrap();
        let row = &list(&db, None, false).unwrap()[0];
        for key in ["summary", "client_reason", "cwd", "rationale"] {
            assert_eq!(row[key], Value::Null, "{key}");
        }
        assert_eq!(row["judge"]["model"], "sol");
        assert_eq!(row["kind"], "command");
    }

    #[test]
    fn one_bad_record_stores_nothing() {
        let db = db();
        let mut bad = record_json("approved");
        bad["approval_id"] = Value::String("someone-else/1".into());
        assert!(record(&db, &batch(&[record_json("escalated"), bad]), true).is_err());
        // A record that passes validation but fails at insert rolls back the whole batch.
        db.execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON vapor_approvals WHEN NEW.state='approved'
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .unwrap();
        assert!(record(&db, &batch(&[record_json("escalated"), record_json("approved")]), true).is_err());
        db.execute_batch("DROP TRIGGER refuse").unwrap();
        for (key, v) in [
            ("state", serde_json::json!("declined")),
            ("provider", serde_json::json!("gemini")),
            ("kind", serde_json::json!("shell")),
            ("session_id", serde_json::json!("has space")),
            ("requested_at_secs", serde_json::json!(-1)),
            ("decided_at_secs", serde_json::json!(99)),
            ("summary", serde_json::json!(5)),
        ] {
            let mut r = record_json("approved");
            if key == "session_id" {
                r["approval_id"] = Value::String("has space/3".into());
            }
            r[key] = v;
            assert!(record(&db, &batch(&[r]), true).is_err(), "{key}");
        }
        assert_eq!(list(&db, None, true).unwrap(), serde_json::json!([]));
        assert!(record(&db, b"{}", true).is_err());
    }

    #[test]
    fn control_characters_never_reach_the_trail() {
        let db = db();
        let mut r = record_json("approved");
        r["summary"] = Value::String("rm -rf x\u{1b}]0;title\u{7}\nnext".into());
        record(&db, &batch(&[r]), true).unwrap();
        assert_eq!(list(&db, None, false).unwrap()[0]["summary"], "rm -rf x]0;titlenext");
    }

    #[test]
    fn the_table_does_not_change_the_database_version() {
        let dir = std::env::temp_dir().join(format!("trail-approvals-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("trail.sqlite3");
        let db = crate::index::open_db(&path.to_string_lossy()).unwrap();
        record(&db, &batch(&[record_json("approved")]), false).unwrap();
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, crate::index::VERSION);
        drop(db);
        let db = crate::index::open_db(&path.to_string_lossy()).unwrap();
        assert_eq!(list(&db, None, false).unwrap().as_array().unwrap().len(), 1);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
