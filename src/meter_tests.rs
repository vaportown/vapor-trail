//! Metering cases where Trail 0.2.2 departs from Trail 0.1 on purpose. Each test
//! fails on 0.2.1 and names the defect it covers. `parity/departures.py` lists the
//! same departures for the differential harness.

use super::tests::{codex, with_limits, Scratch};
use super::*;
use crate::mission::{self, Unsettled};
use crate::pricing::price_call;
use serde_json::json;

const SESSION: &str = "0b5e7c1d-8f4a-4c2e-9a71-3d6f2b8e4c10";

fn scratch() -> (Scratch, Connection) {
    let mut dir = Scratch::new();
    // Mission receipts accept only resolved paths, and temporary folders may sit behind a link.
    dir.0 = fs::canonicalize(&dir.0).unwrap();
    let db = open_db(&path_str(&dir.0.join("db.sqlite3"))).unwrap();
    (dir, db)
}

fn claude(kind: &str, i: i64, message: Value, worker: Option<&str>) -> Value {
    let mut row = json!({
        "type": kind,
        "timestamp": format!("2026-10-01T12:00:{i:02}.000Z"),
        "uuid": format!("u{i}"),
        "sessionId": SESSION,
        "message": message,
    });
    if let Some(agent) = worker {
        row["isSidechain"] = json!(true);
        row["agentId"] = json!(agent);
    }
    row
}

fn usage() -> Value {
    json!({"input_tokens": 1200, "cache_read_input_tokens": 9000, "cache_creation_input_tokens": 300, "output_tokens": 450})
}

fn reply(id: &str, stop: &str, content: Value) -> Value {
    json!({"id": id, "model": "claude-opus-5-5", "usage": usage(), "stop_reason": stop, "content": content})
}

fn receipt(db: &Connection, path: &Path, started: i64) -> Value {
    let manifest = json!({"started_at_secs": started, "sources": [{"harness": "claude", "id": SESSION, "path": path_str(path)}]});
    let result = mission::receipt(db, &manifest).unwrap();
    if !db.is_autocommit() {
        db.execute_batch("ROLLBACK").unwrap();
    }
    result
}

fn priced(db: &Connection) -> Vec<(String, Option<i64>)> {
    db::maps(db, "SELECT * FROM trail_usage ORDER BY timestamp", [])
        .unwrap()
        .iter()
        .map(|row| (db::s(row, "model").unwrap().to_owned(), price_call(row)))
        .collect()
}

fn model_less_codex(thread: &str, turn_model: Option<&str>) -> Vec<Value> {
    let mut context = json!({"turn_id": "t1"});
    if let Some(m) = turn_model {
        context["model"] = json!(m);
    }
    let receipt = |turn: &str, response: &str, at: i64| {
        codex(
            "token_usage_record",
            json!({"thread_id": thread, "turn_id": turn, "response_id": response,
                   "usage": {"input_tokens": 5000, "cached_input_tokens": 4000, "output_tokens": 300}}),
            at,
        )
    };
    vec![
        codex("session_meta", json!({"id": thread}), 0),
        codex("turn_context", context, 1),
        codex(
            "event_msg",
            json!({"type": "user_message", "message": "Rename the config loader"}),
            2,
        ),
        receipt("t1", "r1", 3),
        codex("event_msg", json!({"type": "task_complete", "turn_id": "t1"}), 4),
        // A later turn whose context names no model.
        codex("turn_context", json!({"turn_id": "t2"}), 5),
        codex("event_msg", json!({"type": "user_message", "message": "Now update the tests"}), 6),
        receipt("t2", "r2", 7),
        codex("event_msg", json!({"type": "task_complete", "turn_id": "t2"}), 8),
    ]
}

/// Defect 1: a Codex receipt without `model` was stored as `unknown` and left unpriced.
#[test]
fn codex_receipt_without_a_model_takes_its_turns_model() {
    let (dir, db) = scratch();
    let path = dir.write("rollout-known.jsonl", &model_less_codex("known", Some("gpt-6.2-sol")), false);
    sync_file(&db, "codex", &path, &SyncOptions::default()).unwrap();
    let calls = priced(&db);
    assert_eq!(calls.len(), 2);
    for (model, price) in &calls {
        assert_eq!(model, "gpt-6.2-sol");
        assert!(price.is_some_and(|p| p > 0), "{calls:?}");
    }

    // With no model anywhere in the session the receipt stays unknown and unpriced.
    let (dir, db) = scratch();
    let path = dir.write("rollout-none.jsonl", &model_less_codex("none", None), false);
    sync_file(&db, "codex", &path, &SyncOptions::default()).unwrap();
    assert_eq!(priced(&db), vec![("unknown".into(), None), ("unknown".into(), None)]);
}

/// Defect 2: a worker that hands back through a tool never completed, so the
/// Mission receipt for its parent stayed null.
#[test]
fn claude_worker_handback_settles_the_worker() {
    let (dir, db) = scratch();
    let delegate = |id: &str| json!([{"type": "tool_use", "id": id, "name": "Agent", "input": {}}]);
    let parent = dir.write(
        &format!("{SESSION}.jsonl"),
        &[
            claude("user", 1, json!({"role": "user", "content": "Write the release notes"}), None),
            claude("assistant", 2, reply("m1", "tool_use", delegate("d1")), None),
            claude(
                "user",
                3,
                json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "d1", "content": "ok"}]}),
                None,
            ),
            claude("assistant", 4, reply("m2", "tool_use", delegate("d2")), None),
            claude(
                "user",
                5,
                json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "d2", "content": "ok"}]}),
                None,
            ),
            claude(
                "assistant",
                6,
                reply("m3", "end_turn", json!([{"type": "text", "text": "Done."}])),
                None,
            ),
        ],
        false,
    );
    let workers = dir.0.join(SESSION).join("subagents");
    fs::create_dir_all(&workers).unwrap();
    for (agent, tool) in [("w1", "SubagentHandback"), ("w2", "StructuredOutput")] {
        let rows = [
            claude("user", 2, json!({"role": "user", "content": "Draft one section"}), Some(agent)),
            claude(
                "assistant",
                3,
                reply(
                    &format!("{agent}-m"),
                    "tool_use",
                    json!([{"type": "tool_use", "id": format!("{agent}-h"), "name": tool, "input": {}}]),
                ),
                Some(agent),
            ),
        ];
        dir.write(&format!("{SESSION}/subagents/agent-{agent}.jsonl"), &rows, false);
    }
    let result = receipt(&db, &parent, 0);
    assert!(result["microfuel"].as_i64().is_some_and(|n| n > 0), "{result}");
    assert_eq!(result.as_object().unwrap().len(), 1, "a settled receipt has no reason: {result}");
    let open: i64 = db
        .query_row(
            "SELECT count(*) FROM trail_exchanges WHERE kind='worker' AND status!='completed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(open, 0);
}

/// Defect 3: Vapor's continuation and Mission prompts counted as a person's prompt.
#[test]
fn vapor_prompts_do_not_count_as_a_persons_prompt() {
    let continuation = "You are continuing an active coding session in `/w/app` after an automatic rotation.\nRead the handoff bundle.";
    let pass =
        "Mission: Keep the docs current\nOwner's instructions:\nFix stale links\n\nPrevious work and Forum answers are context only:\n{}";
    for injected in [continuation, pass] {
        assert_eq!(parser::human(Some(&json!(injected))), "", "{injected}");
    }
    // A person's own words stay theirs, even when they mention the same phrases.
    for own in [
        "You are continuing the refactor from yesterday",
        "Mission: ship the docs today",
        "Please check why it says You are continuing an active coding session in the log",
    ] {
        assert_eq!(parser::human(Some(&json!(own))), own);
    }

    let (dir, db) = scratch();
    let path = dir.write(
        &format!("{SESSION}.jsonl"),
        &[
            claude("user", 1, json!({"role": "user", "content": pass}), None),
            claude(
                "assistant",
                2,
                reply("m1", "end_turn", json!([{"type": "text", "text": "Done."}])),
                None,
            ),
        ],
        false,
    );
    let result = receipt(&db, &path, 0);
    let words: i64 = db
        .query_row("SELECT coalesce(sum(words),0) FROM exchanges", [], |r| r.get(0))
        .unwrap();
    assert_eq!(words, 0);
    // The pass is still metered and settles under an exchange without a person's prompt.
    assert!(result["microfuel"].as_i64().is_some_and(|n| n > 0), "{result}");
}

/// Defect 4: a null Mission receipt gave no cause.
// spec[verify trail.settle.final]
#[test]
fn null_receipt_states_its_reason() {
    // One session per case, each in its own database.
    let case = |reply: Value, started: i64| {
        let (dir, db) = scratch();
        let prompt = claude("user", 1, json!({"role": "user", "content": "Write the release notes"}), None);
        let path = dir.write(&format!("{SESSION}.jsonl"), &[prompt, claude("assistant", 2, reply, None)], false);
        receipt(&db, &path, started)
    };
    let text = json!([{"type": "text", "text": "Done."}]);
    assert_eq!(
        case(reply("m1", "tool_use", text.clone()), 0),
        json!({"microfuel": null, "reason": "open_exchange"})
    );
    assert_eq!(
        case(reply("m1", "end_turn", text.clone()), 1_900_000_000)["reason"],
        json!("exchange_before_start")
    );
    let mut unknown = reply("m1", "end_turn", text.clone());
    unknown["model"] = json!("claude-unlisted");
    assert_eq!(case(unknown, 0)["reason"], json!("unpriced_call"));

    let (dir, db) = scratch();
    let path = dir.write(&format!("{SESSION}.jsonl"), &[], false);
    let manifest = json!({"started_at_secs": 0, "sources": [{"harness": "cursor", "id": SESSION, "path": path_str(&path)}]});
    assert_eq!(
        mission::receipt(&db, &manifest).unwrap(),
        json!({"microfuel": null, "reason": "unsupported_source"})
    );

    let names: HashSet<&str> = Unsettled::ALL.iter().map(|r| r.as_str()).collect();
    assert_eq!(names.len(), Unsettled::ALL.len());
    assert!(names.iter().all(|n| n.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')));
}

/// Raising the parser revision re-reads sources indexed by 0.2.1 (revision 4) and
/// leaves the schema version alone.
#[test]
fn upgrade_from_revision_4_reindexes_without_a_schema_change() {
    let (dir, db) = scratch();
    let path = dir.write("rollout-upgrade.jsonl", &model_less_codex("upgrade", Some("gpt-6.2-sol")), false);
    let schema = || db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap();
    let revision = || {
        let state: String = db.query_row("SELECT state FROM sources", [], |r| r.get(0)).unwrap();
        serde_json::from_str::<Value>(&state).unwrap()["parser_revision"].clone()
    };
    with_limits(LINE_LIMIT, 4, || {
        assert_eq!(sync_file(&db, "codex", &path, &SyncOptions::default()).unwrap().0, "indexed");
    });
    assert_eq!((schema(), revision()), (5, json!(4)));
    assert_eq!(sync_file(&db, "codex", &path, &SyncOptions::default()).unwrap().0, "indexed");
    assert_eq!((schema(), revision()), (5, json!(PARSER_REVISION)));
    assert_eq!(VERSION, 5);
    assert!(priced(&db).iter().all(|(model, price)| model == "gpt-6.2-sol" && price.is_some()));
    assert_eq!(sync_file(&db, "codex", &path, &SyncOptions::default()).unwrap().0, "unchanged");
}
