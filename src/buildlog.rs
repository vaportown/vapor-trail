// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Export measurements for an explicit Buildlog publication scope.
//!
//! The feed contains only pre-existing public event keys and numeric measurements.
//! This adapter never selects conversation text, tool names, paths, or arguments.

use crate::db;
use crate::error::{value, Result};
use crate::pricing::{price_call, BASIS};
use crate::py::{self, object};
use indexmap::IndexMap;
use regex::Regex;
use rusqlite::Connection;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

const SCOPE: &str = "vapor-trail.buildlog.scope.v1";
const FORMAT: &str = "vapor-trail.buildlog.scoped.v1";
const MAX_SAFE: i64 = (1 << 53) - 1;

static SHA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-f0-9]{64}\z").unwrap());
static PROJECT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9-]{0,79}\z").unwrap());
static EXCHANGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^e_[a-f0-9]{24}\z").unwrap());
static CODEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^codex:[a-f0-9]{24}\z").unwrap());
static CLAUDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^claude:[a-f0-9]{24}\z").unwrap());
static AGY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-f0-9]{6}\z").unwrap());

fn strict_keys(v: &Value, keys: &[&str]) -> Result<()> {
    let Some(map) = v.as_object() else {
        return value("Unexpected Buildlog scope fields.");
    };
    let actual: HashSet<&str> = map.keys().map(String::as_str).collect();
    let expected: HashSet<&str> = keys.iter().copied().collect();
    if actual != expected {
        return value("Unexpected Buildlog scope fields.");
    }
    Ok(())
}

fn integer(v: &Value) -> Option<i64> {
    py::is_int(v).then(|| v.as_i64()).flatten().filter(|i| (0..=MAX_SAFE).contains(i))
}

/// `_ms(timestamp)`: microsecond-rounded Unix seconds as whole milliseconds.
fn ms(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) if n.is_i64() || n.is_u64() => {
            let micros = i128::from(n.as_i64()?) * 1_000_000;
            Some(micros.div_euclid(1000) as i64)
        }
        Value::Number(n) => {
            let x = n.as_f64()?;
            if !x.is_finite() {
                return None;
            }
            Some(((x * 1_000_000.0).round_ties_even() as i64).div_euclid(1000))
        }
        Value::Bool(b) => Some(i64::from(*b) * 1000),
        _ => None,
    }
}

fn rows(db: &Connection, sql: &str, values: impl IntoIterator<Item = String>) -> Result<Vec<Map<String, Value>>> {
    let list = Value::Array(values.into_iter().map(Value::String).collect());
    db::maps(db, sql, [py::dumps(&list, py::DEFAULT)])
}

type Boundary = (String, String, i64);

fn read_scope(scope: &Value) -> Result<IndexMap<Boundary, Map<String, Value>>> {
    strict_keys(scope, &["schema", "eventsSha256", "events"])?;
    if scope["schema"].as_str() != Some(SCOPE) || !SHA.is_match(&py::str_of(&scope["eventsSha256"])) {
        return value("Invalid Buildlog scope version or digest.");
    }
    let Some(events) = scope["events"].as_array() else {
        return value("Invalid Buildlog event list.");
    };
    let mut boundaries = IndexMap::new();
    let mut identities = HashSet::new();
    for event in events {
        strict_keys(event, &["id", "provider", "sessionKey", "startMs", "endMs"])?;
        let session = event["sessionKey"].as_str();
        let (start, end) = (integer(&event["startMs"]), integer(&event["endMs"]));
        let provider = event["provider"].as_str();
        let pattern = match provider {
            Some("codex") => Some(&*CODEX),
            Some("claude") => Some(&*CLAUDE),
            Some("antigravity") => Some(&*AGY),
            _ => None,
        };
        let id = event["id"].as_str();
        let valid = match (pattern, session, start, end, id) {
            (Some(p), Some(s), Some(a), Some(b), Some(id)) if p.is_match(s) && b >= a => {
                let prefix = format!("{s}:{a}");
                id == prefix
                    || id
                        .strip_prefix(&prefix)
                        .and_then(|r| r.strip_prefix(':'))
                        .is_some_and(|d| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()))
            }
            _ => false,
        };
        if !valid {
            return value("Invalid public Buildlog turn boundary.");
        }
        let boundary = (provider.unwrap().to_owned(), session.unwrap().to_owned(), start.unwrap());
        let id = id.unwrap().to_owned();
        if boundaries.contains_key(&boundary) || identities.contains(&id) {
            return value("Ambiguous Buildlog turn boundary.");
        }
        boundaries.insert(boundary, event.as_object().unwrap().clone());
        identities.insert(id);
    }
    Ok(boundaries)
}

fn admitted_events(db: &Connection, scope: &Value) -> Result<Value> {
    strict_keys(scope, &["schema", "project", "exchangeIds"])?;
    let project = scope["project"].as_str().filter(|p| PROJECT.is_match(p));
    let Some(project) = project else {
        return value("Invalid reviewed project alias.");
    };
    let ids = scope["exchangeIds"].as_array();
    let valid_ids = ids.is_some_and(|ids| {
        (1..=1000).contains(&ids.len())
            && ids.iter().all(|i| i.as_str().is_some_and(|s| EXCHANGE.is_match(s)))
            && ids.iter().filter_map(Value::as_str).collect::<HashSet<_>>().len() == ids.len()
    });
    if !valid_ids {
        return value("Supply unique, reviewed Trail exchange IDs.");
    }
    let ids: Vec<String> = ids.unwrap().iter().filter_map(|v| v.as_str().map(str::to_owned)).collect();
    let found = rows(
        db,
        "
        SELECT id, harness, session_key, started, ended, words, chars, kind, status, project
        FROM trail_exchanges WHERE id IN (SELECT value FROM json_each(?))
    ",
        ids.clone(),
    )?;
    let tools: HashMap<String, Value> = rows(
        db,
        "
        SELECT e.id, COUNT(t.tool_id) AS calls FROM trail_exchanges e
        JOIN trail_tools t ON t.exchange_id=e.id AND t.started BETWEEN e.started AND e.ended
        WHERE e.id IN (SELECT value FROM json_each(?)) GROUP BY e.id
    ",
        ids.clone(),
    )?
    .into_iter()
    .map(|r| (py::str_of(&r["id"]), r["calls"].clone()))
    .collect();
    let mut events: Vec<Map<String, Value>> = Vec::new();
    let mut seen = HashSet::new();
    for row in found {
        let (started, ended) = (ms(&row["started"]), ms(&row["ended"]));
        let words = integer(&row["words"]);
        let ok = row["project"].as_str() == Some(project)
            && row["kind"].as_str() == Some("parent")
            && row["status"].as_str() == Some("completed")
            && matches!((started, ended), (Some(s), Some(e)) if e >= s)
            && words.is_some()
            && integer(&row["chars"]).is_some()
            && words.unwrap_or(0) >= 1;
        if !ok {
            return value("Only completed parent exchanges bound to the selected project may be admitted.");
        }
        let (started, ended) = (started.unwrap(), ended.unwrap());
        let event_id = format!("{}:{started}", py::str_of(&row["session_key"]));
        if !seen.insert(event_id.clone()) {
            return value("Ambiguous reviewed exchange identity.");
        }
        events.push(
            object([
                ("id", Value::String(event_id)),
                ("provider", row["harness"].clone()),
                ("sessionKey", row["session_key"].clone()),
                ("startMs", Value::from(started)),
                ("endMs", Value::from(ended)),
                ("words", row["words"].clone()),
                ("chars", row["chars"].clone()),
                ("toolCalls", tools.get(&py::str_of(&row["id"])).cloned().unwrap_or(Value::from(0))),
            ])
            .as_object()
            .unwrap()
            .clone(),
        );
    }
    if events.len() != ids.len() {
        return value("A selected exchange is missing or ambiguous.");
    }
    events.sort_by(|a, b| (a["startMs"].as_i64(), a["id"].as_str()).cmp(&(b["startMs"].as_i64(), b["id"].as_str())));
    let check: Vec<Value> = events
        .iter()
        .map(|e| {
            let mut m = e.clone();
            for k in ["words", "chars", "toolCalls"] {
                m.shift_remove(k);
            }
            Value::Object(m)
        })
        .collect();
    read_scope(&object([
        ("schema", Value::String(SCOPE.into())),
        ("eventsSha256", Value::String("0".repeat(64))),
        ("events", Value::Array(check)),
    ]))?;
    Ok(object([
        ("schema", Value::String("vapor-trail.buildlog.admitted.v1".into())),
        ("events", Value::Array(events.into_iter().map(Value::Object).collect())),
    ]))
}

pub fn scoped_export(db: &Connection, scope: &Value) -> Result<Value> {
    db.execute_batch("SAVEPOINT buildlog_capture")?;
    let result = if scope.get("schema").and_then(Value::as_str) == Some("vapor-trail.buildlog.admission.v1") {
        admitted_events(db, scope)
    } else {
        read_scope(scope).and_then(|b| export_snapshot(db, scope, &b))
    };
    db.execute_batch("RELEASE buildlog_capture")?;
    result
}

fn receipt(id: &str) -> Map<String, Value> {
    object([
        ("promptId", Value::String(id.into())),
        ("calls", Value::from(0)),
        ("workerCalls", Value::from(0)),
        ("pricedCalls", Value::from(0)),
        ("microfuel", Value::Null),
        ("toolCalls", Value::from(0)),
        ("timedTools", Value::from(0)),
        ("toolMs", Value::from(0)),
        ("tokenRecords", Value::from(0)),
        ("inputTokens", Value::from(0)),
        ("cachedInputTokens", Value::from(0)),
        ("outputTokens", Value::from(0)),
    ])
    .as_object()
    .unwrap()
    .clone()
}

fn bump(m: &mut Map<String, Value>, k: &str, n: i64) {
    let v = m.get(k).and_then(Value::as_i64).unwrap_or(0) + n;
    m.insert(k.into(), Value::from(v));
}

fn export_snapshot(db: &Connection, scope: &Value, boundaries: &IndexMap<Boundary, Map<String, Value>>) -> Result<Value> {
    let mut receipts: HashMap<String, Map<String, Value>> = HashMap::new();
    let mut parent_exchanges: IndexMap<String, Map<String, Value>> = IndexMap::new();
    let mut root_turns: IndexMap<(String, String), Option<Map<String, Value>>> = IndexMap::new();
    let mut repeated_roots: HashSet<(String, String)> = HashSet::new();
    let mut session_ids: HashMap<String, Value> = HashMap::new();
    let session_keys: Vec<String> = {
        let mut seen = Vec::new();
        for (_, s, _) in boundaries.keys() {
            if !seen.contains(s) {
                seen.push(s.clone());
            }
        }
        seen
    };
    let cutoff = boundaries.values().filter_map(|e| e["endMs"].as_i64()).max().unwrap_or(0);
    let parents = rows(
        db,
        "
        SELECT id, session_id, session_key, harness, native_turn, started
        FROM trail_exchanges WHERE kind='parent'
        AND session_key IN (SELECT value FROM json_each(?))
    ",
        session_keys,
    )?;
    for parent in parents {
        let session = py::str_of(&parent["session_key"]);
        let known = session_ids.entry(session.clone()).or_insert_with(|| parent["session_id"].clone());
        if *known != parent["session_id"] {
            return value("Ambiguous Buildlog session identity.");
        }
        let start = ms(&parent["started"]);
        let event = start
            .and_then(|s| boundaries.get(&(py::str_of(&parent["harness"]), session.clone(), s)))
            .cloned();
        if py::truthy(&parent["native_turn"]) {
            let k = (py::str_of(&parent["session_id"]), py::str_of(&parent["native_turn"]));
            if root_turns.contains_key(&k) {
                repeated_roots.insert(k.clone());
            }
            root_turns.insert(k, event.clone());
        }
        let Some(event) = event else { continue };
        let event_id = py::str_of(&event["id"]);
        if receipts.contains_key(&event_id) {
            return value("More than one source exchange matches a reviewed turn.");
        }
        parent_exchanges.insert(py::str_of(&parent["id"]), event);
        receipts.insert(event_id.clone(), receipt(&event_id));
    }
    // A direct worker link requires BOTH a matching parent session and a matching
    // root turn on the usage record. Timing or nearby launches alone cannot admit it.
    let root_turns: IndexMap<(String, String), Map<String, Value>> = root_turns
        .into_iter()
        .filter(|(k, e)| e.is_some() && !repeated_roots.contains(k))
        .map(|(k, e)| (k, e.unwrap()))
        .collect();
    let mut worker_sessions: Vec<String> = Vec::new();
    for (session, _) in root_turns.keys() {
        if !worker_sessions.contains(session) {
            worker_sessions.push(session.clone());
        }
    }
    let workers = rows(
        db,
        "
        SELECT id, parent_session FROM trail_exchanges WHERE kind='worker'
        AND parent_session IN (SELECT value FROM json_each(?))
    ",
        worker_sessions,
    )?;
    let mut worker_parent: IndexMap<String, Value> = IndexMap::new();
    for w in workers {
        worker_parent.insert(py::str_of(&w["id"]), w["parent_session"].clone());
    }
    let available: HashSet<String> = db
        .prepare("PRAGMA table_info(trail_usage)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<_>>()?;
    let mut columns = vec![
        "exchange_id",
        "model",
        "timestamp",
        "input",
        "cache_read",
        "cache_write",
        "output",
        "provider",
        "root_turn",
        "method",
        "cache_write_1h",
    ];
    if available.contains("cache_write_12h") {
        columns.push("cache_write_12h");
    }
    let ids: Vec<String> = parent_exchanges.keys().chain(worker_parent.keys()).cloned().collect();
    let usage = rows(
        db,
        &format!(
            "
        SELECT {} FROM trail_usage
        WHERE exchange_id IN (SELECT value FROM json_each(?))
    ",
            columns.join(", ")
        ),
        ids,
    )?;
    for row in usage {
        let exchange = py::str_of(&row["exchange_id"]);
        let parent = parent_exchanges.get(&exchange);
        let worker = parent.is_none();
        let event = match parent {
            Some(p) => Some(p),
            None => worker_parent
                .get(&exchange)
                .and_then(|session| root_turns.get(&(py::str_of(session), py::str_of(&row["root_turn"])))),
        };
        let stamp = ms(&row["timestamp"]);
        let Some(event) = event else { continue };
        let Some(stamp) = stamp else { continue };
        let start = event["startMs"].as_i64().unwrap_or(0);
        let limit = if worker { cutoff } else { event["endMs"].as_i64().unwrap_or(0) };
        if !(start <= stamp && stamp <= limit) {
            continue;
        }
        let event_id = py::str_of(&event["id"]);
        let result = receipts.get_mut(&event_id).expect("receipt for admitted event");
        bump(result, "calls", 1);
        bump(result, "workerCalls", i64::from(worker));
        let buckets: Vec<Option<i64>> = ["input", "cache_read", "cache_write", "output"]
            .iter()
            .map(|k| row.get(*k).and_then(integer))
            .collect();
        if buckets.iter().all(Option::is_some) {
            let (fresh, cached, written, output) = (buckets[0].unwrap(), buckets[1].unwrap(), buckets[2].unwrap(), buckets[3].unwrap());
            bump(result, "tokenRecords", 1);
            bump(result, "inputTokens", fresh + cached + written);
            bump(result, "cachedInputTokens", cached);
            bump(result, "outputTokens", output);
        }
        if let Some(fuel) = price_call(&row) {
            if !(0..=MAX_SAFE).contains(&fuel) {
                return value("Invalid fuel price.");
            }
            bump(result, "pricedCalls", 1);
            let total = result.get("microfuel").and_then(Value::as_i64).unwrap_or(0) + fuel;
            result.insert("microfuel".into(), Value::from(total));
            if !(0..=MAX_SAFE).contains(&total) {
                return value("Fuel exceeds the public integer range.");
            }
        }
    }
    let tools = rows(
        db,
        "
        SELECT exchange_id, started, ended FROM trail_tools
        WHERE exchange_id IN (SELECT value FROM json_each(?))
    ",
        parent_exchanges.keys().cloned(),
    )?;
    for tool in tools {
        let event = &parent_exchanges[&py::str_of(&tool["exchange_id"])];
        let (started, ended) = (ms(&tool["started"]), ms(&tool["ended"]));
        let (start, end) = (event["startMs"].as_i64().unwrap_or(0), event["endMs"].as_i64().unwrap_or(0));
        let Some(started) = started.filter(|s| start <= *s && *s <= end) else {
            continue;
        };
        let result = receipts.get_mut(&py::str_of(&event["id"])).expect("receipt");
        bump(result, "toolCalls", 1);
        if let Some(ended) = ended.filter(|e| started <= *e && *e <= end) {
            bump(result, "timedTools", 1);
            bump(result, "toolMs", ended - started);
        }
    }
    let ordered: Vec<Value> = scope["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| receipts.get(&py::str_of(&e["id"])).cloned().map(Value::Object))
        .collect();
    Ok(object([
        ("schema", Value::String(FORMAT.into())),
        ("eventsSha256", scope["eventsSha256"].clone()),
        ("basis", Value::String(BASIS.into())),
        ("receipts", Value::Array(ordered)),
    ]))
}
