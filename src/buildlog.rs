// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Export measurements for an explicit Buildlog publication scope.
//!
//! The feed contains only pre-existing public event keys and numeric measurements.
//! This adapter never selects conversation text, tool names, paths, or arguments.

use crate::db;
use crate::error::{value, Result};
use crate::pricing::PriceBasis;
use crate::py::{self, object};
use indexmap::IndexMap;
use regex::Regex;
use rusqlite::Connection;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

const SCOPE: &str = "vapor-trail.buildlog.scope.v1";
const FORMAT: &str = "vapor-trail.buildlog.scoped.v1";
const SCOPE_V2: &str = "vapor-trail.buildlog.scope.v2";
const FORMAT_V2: &str = "vapor-trail.buildlog.scoped.v2";
const MAX_SAFE: i64 = (1 << 53) - 1;

static SHA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-f0-9]{64}\z").unwrap());
static PROJECT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9-]{0,79}\z").unwrap());
static EXCHANGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^e_[a-f0-9]{24}\z").unwrap());
static CODEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^codex:[a-f0-9]{24}\z").unwrap());
static CLAUDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^claude:[a-f0-9]{24}\z").unwrap());
static GROK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^grok:[a-f0-9]{24}\z").unwrap());
static AGY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-f0-9]{6}\z").unwrap());
static AGY_SID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^antigravity:[a-f0-9]{24}\z").unwrap());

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

fn read_scope(scope: &Value, v2: bool) -> Result<IndexMap<Boundary, Map<String, Value>>> {
    strict_keys(scope, &["schema", "eventsSha256", "events"])?;
    let expected_schema = if v2 { SCOPE_V2 } else { SCOPE };
    if scope["schema"].as_str() != Some(expected_schema) || !SHA.is_match(&py::str_of(&scope["eventsSha256"])) {
        return value("Invalid Buildlog scope version or digest.");
    }
    let Some(events) = scope["events"].as_array() else {
        return value("Invalid Buildlog event list.");
    };
    let mut boundaries = IndexMap::new();
    let mut identities = HashSet::new();
    let mut seen_workers = HashSet::new();
    for event in events {
        let has_workers = v2 && event.as_object().is_some_and(|m| m.contains_key("workers"));
        if has_workers {
            strict_keys(event, &["id", "provider", "sessionKey", "startMs", "endMs", "workers"])?;
        } else {
            strict_keys(event, &["id", "provider", "sessionKey", "startMs", "endMs"])?;
        }
        let session = event["sessionKey"].as_str();
        let (start, end) = (integer(&event["startMs"]), integer(&event["endMs"]));
        let provider = event["provider"].as_str();
        let pattern = match provider {
            Some("codex") => Some(&*CODEX),
            Some("claude") => Some(&*CLAUDE),
            Some("grok") => Some(&*GROK),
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
        let (a, b) = (start.unwrap(), end.unwrap());
        if has_workers {
            let Some(workers) = event["workers"].as_array() else {
                return value("Invalid Buildlog worker list.");
            };
            if !workers.is_empty() && provider != Some("antigravity") {
                return value("Explicit Buildlog worker links require an Antigravity parent turn.");
            }
            for worker in workers {
                strict_keys(worker, &["sessionId", "startMs"])?;
                let wsid = worker["sessionId"].as_str();
                let wstart = integer(&worker["startMs"]);
                let Some(wsid) = wsid.filter(|s| AGY_SID.is_match(s)) else {
                    return value("Invalid Buildlog worker session identifier.");
                };
                if !wstart.is_some_and(|ws| a <= ws && ws <= b) {
                    return value("Invalid Buildlog worker spawn boundary.");
                }
                if !seen_workers.insert(wsid.to_owned()) {
                    return value("Ambiguous Buildlog worker session link.");
                }
            }
        }
        let boundary = (provider.unwrap().to_owned(), session.unwrap().to_owned(), a);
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
    read_scope(
        &object([
            ("schema", Value::String(SCOPE.into())),
            ("eventsSha256", Value::String("0".repeat(64))),
            ("events", Value::Array(check)),
        ]),
        false,
    )?;
    Ok(object([
        ("schema", Value::String("vapor-trail.buildlog.admitted.v1".into())),
        ("events", Value::Array(events.into_iter().map(Value::Object).collect())),
    ]))
}

pub fn scoped_export(db: &Connection, scope: &Value) -> Result<Value> {
    db.execute_batch("SAVEPOINT buildlog_capture")?;
    let schema = scope.get("schema").and_then(Value::as_str);
    let result = if schema == Some("vapor-trail.buildlog.admission.v1") {
        admitted_events(db, scope)
    } else {
        let v2 = schema == Some(SCOPE_V2);
        read_scope(scope, v2).and_then(|b| export_snapshot(db, scope, &b, v2))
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

fn hour_bucket(hour_ms: i64) -> Map<String, Value> {
    object([
        ("hourMs", Value::from(hour_ms)),
        ("calls", Value::from(0)),
        ("workerCalls", Value::from(0)),
        ("pricedCalls", Value::from(0)),
        ("microfuel", Value::Null),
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

fn export_snapshot(db: &Connection, scope: &Value, boundaries: &IndexMap<Boundary, Map<String, Value>>, v2: bool) -> Result<Value> {
    let mut receipts: HashMap<String, Map<String, Value>> = HashMap::new();
    let mut hours_by_event: HashMap<String, BTreeMap<i64, Map<String, Value>>> = HashMap::new();
    let mut parent_exchanges: IndexMap<String, Map<String, Value>> = IndexMap::new();
    let mut root_turns: IndexMap<(String, String), Option<Map<String, Value>>> = IndexMap::new();
    let mut repeated_roots: HashSet<(String, String)> = HashSet::new();
    let mut v2_root_turns_raw: IndexMap<(String, String), Vec<(i64, Map<String, Value>)>> = IndexMap::new();
    let mut excluded_parent_starts: HashMap<String, Vec<i64>> = HashMap::new();
    let mut claude_turns: HashMap<String, Vec<(i64, i64, Map<String, Value>)>> = HashMap::new();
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
    let exchange_cols: HashSet<String> = db
        .prepare("PRAGMA table_info(trail_exchanges)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<_>>()?;
    let has_word_counts = exchange_cols.contains("words") && exchange_cols.contains("chars");
    let parent_sql = if v2 && has_word_counts {
        "
        SELECT id, session_id, session_key, harness, native_turn, started, words, chars
        FROM trail_exchanges WHERE kind='parent'
        AND session_key IN (SELECT value FROM json_each(?))
    "
    } else {
        "
        SELECT id, session_id, session_key, harness, native_turn, started
        FROM trail_exchanges WHERE kind='parent'
        AND session_key IN (SELECT value FROM json_each(?))
    "
    };
    let parents = rows(db, parent_sql, session_keys)?;
    for parent in parents {
        let session = py::str_of(&parent["session_key"]);
        let known = session_ids.entry(session.clone()).or_insert_with(|| parent["session_id"].clone());
        if *known != parent["session_id"] {
            return value("Ambiguous Buildlog session identity.");
        }
        let sid = py::str_of(&parent["session_id"]);
        let start = ms(&parent["started"]);
        let event = start
            .and_then(|s| boundaries.get(&(py::str_of(&parent["harness"]), session.clone(), s)))
            .cloned();
        if v2 && event.is_none() {
            let human_turn = if has_word_counts {
                let words = integer(&parent["words"]).unwrap_or(0);
                let chars = integer(&parent["chars"]).unwrap_or(0);
                words > 0 || chars > 0
            } else {
                true
            };
            if human_turn {
                if let Some(s) = start {
                    excluded_parent_starts.entry(sid.clone()).or_default().push(s);
                }
            }
        }
        if py::truthy(&parent["native_turn"]) {
            let k = (sid.clone(), py::str_of(&parent["native_turn"]));
            if root_turns.contains_key(&k) {
                repeated_roots.insert(k.clone());
            }
            root_turns.insert(k.clone(), event.clone());
            if v2 {
                if let Some(ref ev) = event {
                    v2_root_turns_raw
                        .entry(k)
                        .or_default()
                        .push((ev["startMs"].as_i64().unwrap_or(0), ev.clone()));
                }
            }
        }
        let Some(event) = event else { continue };
        let event_id = py::str_of(&event["id"]);
        if receipts.contains_key(&event_id) {
            return value("More than one source exchange matches a reviewed turn.");
        }
        if v2 && parent["harness"].as_str() == Some("claude") {
            let t_start = event["startMs"].as_i64().unwrap_or(0);
            let t_end = event["endMs"].as_i64().unwrap_or(0);
            claude_turns
                .entry(py::str_of(&parent["session_id"]))
                .or_default()
                .push((t_start, t_end, event.clone()));
        }
        parent_exchanges.insert(py::str_of(&parent["id"]), event);
        receipts.insert(event_id.clone(), receipt(&event_id));
    }
    for turns in claude_turns.values_mut() {
        turns.sort_by(|a, b| (a.0, a.2["id"].as_str()).cmp(&(b.0, b.2["id"].as_str())));
    }
    for starts in excluded_parent_starts.values_mut() {
        starts.sort_unstable();
        starts.dedup();
    }
    let mut v2_root_turns: IndexMap<(String, String), Vec<(i64, i64, Map<String, Value>)>> = IndexMap::new();
    if v2 {
        for ((sid, rturn), mut group) in v2_root_turns_raw {
            group.sort_by(|a, b| (a.0, a.1["id"].as_str()).cmp(&(b.0, b.1["id"].as_str())));
            let excluded = excluded_parent_starts.get(&sid);
            let mut bounded = Vec::with_capacity(group.len());
            for (start_ms, ev) in group {
                let next_excluded = excluded.and_then(|u| u.iter().copied().find(|s| *s > start_ms));
                let limit = match next_excluded {
                    Some(s) => cutoff.min(s - 1),
                    None => cutoff,
                };
                if start_ms <= limit {
                    bounded.push((start_ms, limit, ev));
                }
            }
            if !bounded.is_empty() {
                v2_root_turns.insert((sid, rturn), bounded);
            }
        }
    }
    // A direct worker link requires BOTH a matching parent session and a matching
    // root turn on the usage record. Timing or nearby launches alone cannot admit it.
    let root_turns: IndexMap<(String, String), Map<String, Value>> = root_turns
        .into_iter()
        .filter(|(k, e)| e.is_some() && !repeated_roots.contains(k))
        .map(|(k, e)| (k, e.unwrap()))
        .collect();
    let mut worker_sessions: Vec<String> = Vec::new();
    let root_keys: Box<dyn Iterator<Item = &(String, String)>> = if v2 {
        Box::new(v2_root_turns.keys())
    } else {
        Box::new(root_turns.keys())
    };
    for (session, _) in root_keys {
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
    let mut direct_workers: IndexMap<String, (Map<String, Value>, i64, i64)> = IndexMap::new();
    if v2 {
        if !claude_turns.is_empty() {
            let mut claude_parents: Vec<String> = claude_turns.keys().cloned().collect();
            claude_parents.sort();
            let cworkers = rows(
                db,
                "
                SELECT id, parent_session, started FROM trail_exchanges
                WHERE kind='worker' AND harness='claude'
                AND parent_session IN (SELECT value FROM json_each(?))
            ",
                claude_parents,
            )?;
            for w in cworkers {
                let Some(spawn_ms) = ms(&w["started"]).filter(|s| *s <= cutoff) else {
                    continue;
                };
                let parent_sid = py::str_of(&w["parent_session"]);
                if let Some((_, _, ev)) = claude_turns
                    .get(&parent_sid)
                    .and_then(|turns| turns.iter().rfind(|(s, e, _)| *s <= spawn_ms && spawn_ms <= *e))
                {
                    direct_workers.insert(py::str_of(&w["id"]), (ev.clone(), spawn_ms, cutoff));
                }
            }
        }
        let known_parent_sids: HashSet<String> = session_ids.values().map(py::str_of).collect();
        let mut agy_links: IndexMap<String, (i64, Map<String, Value>)> = IndexMap::new();
        for ev in boundaries.values() {
            if let Some(list) = ev.get("workers").and_then(Value::as_array) {
                for w in list {
                    let wsid = py::str_of(&w["sessionId"]);
                    if known_parent_sids.contains(&wsid) {
                        return value("A parent session cannot also be linked as a worker.");
                    }
                    let wstart = integer(&w["startMs"]).unwrap_or(0);
                    agy_links.insert(wsid, (wstart, ev.clone()));
                }
            }
        }
        if !agy_links.is_empty() {
            let agy_exchanges = rows(
                db,
                "
                SELECT id, session_id, started, words, chars FROM trail_exchanges
                WHERE harness='antigravity'
                AND session_id IN (SELECT value FROM json_each(?))
            ",
                agy_links.keys().cloned(),
            )?;
            let mut takeover_by_sid: HashMap<String, i64> = HashMap::new();
            let mut unattributed_ids: HashSet<(String, String)> = HashSet::new();
            for ex in agy_exchanges {
                let sid = py::str_of(&ex["session_id"]);
                let words = integer(&ex["words"]).unwrap_or(0);
                let chars = integer(&ex["chars"]).unwrap_or(0);
                if words > 0 || chars > 0 {
                    if let Some(t) = ms(&ex["started"]) {
                        takeover_by_sid.entry(sid).and_modify(|cur| *cur = (*cur).min(t)).or_insert(t);
                    }
                } else {
                    unattributed_ids.insert((sid, py::str_of(&ex["id"])));
                }
            }
            for (wsid, (wstart, ev)) in agy_links {
                let expected_id = format!("e_{}", crate::parser::key(&[&wsid, "unattributed"]));
                if unattributed_ids.contains(&(wsid.clone(), expected_id.clone())) {
                    let limit = takeover_by_sid.get(&wsid).map_or(cutoff, |t| cutoff.min(*t - 1));
                    if limit >= wstart {
                        direct_workers.insert(expected_id, (ev, wstart, limit));
                    }
                }
            }
        }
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
    let mut basis = PriceBasis::default();
    let mut ids: Vec<String> = Vec::new();
    let mut seen_ids = HashSet::new();
    for id in parent_exchanges.keys().chain(worker_parent.keys()).chain(direct_workers.keys()) {
        if seen_ids.insert(id.clone()) {
            ids.push(id.clone());
        }
    }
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
        let stamp = ms(&row["timestamp"]);
        let Some(stamp) = stamp else { continue };
        let matched = if let Some(p) = parent_exchanges.get(&exchange) {
            Some((p, false, p["startMs"].as_i64().unwrap_or(0), p["endMs"].as_i64().unwrap_or(0)))
        } else if let Some((ev, wstart, wlimit)) = direct_workers.get(&exchange) {
            Some((ev, true, *wstart, *wlimit))
        } else if v2 {
            worker_parent
                .get(&exchange)
                .and_then(|session| v2_root_turns.get(&(py::str_of(session), py::str_of(&row["root_turn"]))))
                .and_then(|turns| turns.iter().rfind(|(s, limit, _)| *s <= stamp && stamp <= *limit))
                .map(|(s, limit, ev)| (ev, true, *s, *limit))
        } else {
            worker_parent
                .get(&exchange)
                .and_then(|session| root_turns.get(&(py::str_of(session), py::str_of(&row["root_turn"]))))
                .map(|ev| (ev, true, ev["startMs"].as_i64().unwrap_or(0), cutoff))
        };
        let Some((event, worker, start, limit)) = matched else {
            continue;
        };
        if !(start <= stamp && stamp <= limit) {
            continue;
        }
        let event_id = py::str_of(&event["id"]);
        let result = receipts.get_mut(&event_id).expect("receipt for admitted event");
        let hour_ms = stamp.div_euclid(3_600_000) * 3_600_000;
        let mut hbucket = v2.then(|| {
            hours_by_event
                .entry(event_id.clone())
                .or_default()
                .entry(hour_ms)
                .or_insert_with(|| hour_bucket(hour_ms))
        });
        bump(result, "calls", 1);
        bump(result, "workerCalls", i64::from(worker));
        if let Some(hb) = hbucket.as_deref_mut() {
            bump(hb, "calls", 1);
            bump(hb, "workerCalls", i64::from(worker));
        }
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
            if let Some(hb) = hbucket.as_deref_mut() {
                bump(hb, "tokenRecords", 1);
                bump(hb, "inputTokens", fresh + cached + written);
                bump(hb, "cachedInputTokens", cached);
                bump(hb, "outputTokens", output);
            }
        }
        if let Some(fuel) = basis.price_call(&row) {
            if !(0..=MAX_SAFE).contains(&fuel) {
                return value("Invalid fuel price.");
            }
            bump(result, "pricedCalls", 1);
            let total = result.get("microfuel").and_then(Value::as_i64).unwrap_or(0) + fuel;
            result.insert("microfuel".into(), Value::from(total));
            if !(0..=MAX_SAFE).contains(&total) {
                return value("Fuel exceeds the public integer range.");
            }
            if let Some(hb) = hbucket {
                bump(hb, "pricedCalls", 1);
                let htotal = hb.get("microfuel").and_then(Value::as_i64).unwrap_or(0) + fuel;
                hb.insert("microfuel".into(), Value::from(htotal));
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
    if v2 {
        for (event_id, rec) in &mut receipts {
            let hours: Vec<Value> = hours_by_event
                .remove(event_id)
                .map(|m| m.into_values().map(Value::Object).collect())
                .unwrap_or_default();
            rec.insert("hours".into(), Value::Array(hours));
        }
    }
    let ordered: Vec<Value> = scope["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| receipts.get(&py::str_of(&e["id"])).cloned().map(Value::Object))
        .collect();
    Ok(object([
        ("schema", Value::String(if v2 { FORMAT_V2 } else { FORMAT }.into())),
        ("eventsSha256", scope["eventsSha256"].clone()),
        ("basis", Value::from(basis.label())),
        ("receipts", Value::Array(ordered)),
    ]))
}
