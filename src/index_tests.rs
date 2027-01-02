// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Cases from the Trail 0.1 suite that patched module constants, which the
//! differential harness cannot replay in a separate process.

use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

#[test]
fn billing_windows_usage_and_rate_lookups_share_the_same_provider_names() {
    let db = open_db(":memory:").unwrap();
    for (harness, expected) in ALL_PROVIDERS {
        assert_eq!(harness_for(expected), Some(harness));
        assert_eq!(provider_for(harness), Some(expected));
        db.execute("INSERT INTO sources (src,harness,active) VALUES (?1,?1,1)", [harness])
            .unwrap();
        db.execute(
            "INSERT INTO exchanges (src,id,started,ended,status) VALUES (?1,?1,1,2,'completed')",
            [harness],
        )
        .unwrap();
        db.execute(
            "INSERT INTO calls (src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method)
             VALUES (?1,?1,?1,'sample',2,1,0,0,1,'receipt')",
            [harness],
        )
        .unwrap();
        let actual: String = db
            .query_row("SELECT provider FROM trail_usage WHERE exchange_id=?", [harness], |row| row.get(0))
            .unwrap();
        assert_eq!(actual, expected);
        assert!(!pricing::price_references(expected).is_empty());
        #[cfg(unix)]
        assert!(recent_models_in_use(&db).unwrap().contains(&(expected.into(), "sample".into())));
    }
    assert!(provider_for("unknown").is_none());
    assert!(harness_for("unknown").is_none());
}

pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("trail-unit-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&dir);
        #[cfg(unix)]
        fs::create_dir_all(&dir).unwrap();
        #[cfg(windows)]
        crate::windows::directories(&dir, true).unwrap();
        Scratch(dir)
    }

    pub fn write(&self, name: &str, rows: &[Value], append: bool) -> PathBuf {
        let path = self.0.join(name);
        let mut f = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(&path)
            .unwrap();
        for r in rows {
            writeln!(f, "{}", py::dumps(r, py::DEFAULT)).unwrap();
        }
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn moment(offset: i64) -> String {
    format!("2026-10-01T12:00:{offset:02}.000Z")
}

pub(super) fn codex(kind: &str, payload: Value, time: i64) -> Value {
    json!({"timestamp": moment(time), "type": kind, "payload": payload})
}

/// The same parent exchange the Trail 0.1 tests used.
pub fn native(thread: &str) -> Vec<Value> {
    vec![
        codex("session_meta", json!({"id": thread}), 0),
        codex("turn_context", json!({"turn_id": "turn", "model": "gpt-6.2-sol"}), 0),
        codex(
            "event_msg",
            json!({"type": "user_message", "message": "Please test this feature"}),
            1,
        ),
        codex(
            "response_item",
            json!({"type": "message", "role": "user", "content": "Please test this feature"}),
            1,
        ),
        codex(
            "response_item",
            json!({"type": "function_call", "call_id": "c", "name": "test", "arguments": "TOOL-ARG-SECRET"}),
            2,
        ),
        codex(
            "response_item",
            json!({"type": "function_call_output", "call_id": "c", "output": "TOOL-OUTPUT-SECRET"}),
            3,
        ),
        codex(
            "event_msg",
            json!({"type": "token_count", "info": {"total_token_usage": {"input_tokens": 15, "cached_input_tokens": 5, "output_tokens": 7}}}),
            3,
        ),
        codex(
            "token_usage_record",
            json!({"thread_id": thread, "turn_id": "turn", "root_turn_id": "turn", "response_id": format!("r{thread}"), "model": "gpt-6.2-sol",
                   "usage": {"input_tokens": 15, "cached_input_tokens": 4, "cache_write_input_tokens": 1, "output_tokens": 7, "reasoning_output_tokens": 3}}),
            3,
        ),
        codex(
            "response_item",
            json!({"type": "message", "role": "assistant", "phase": "commentary", "content": "intermediate"}),
            4,
        ),
        codex(
            "response_item",
            json!({"type": "message", "role": "assistant", "phase": "final_answer", "content": "Verified result."}),
            5,
        ),
    ]
}

pub(super) fn with_limits<T>(line: u64, revision: i64, f: impl FnOnce() -> T) -> T {
    TEST_LIMITS.with(|c| c.set((line, revision)));
    let result = f();
    TEST_LIMITS.with(|c| c.set((LINE_LIMIT, PARSER_REVISION)));
    result
}

fn sources(db: &Connection) -> Map<String, Value> {
    db::first(db, "SELECT * FROM sources", []).unwrap().unwrap()
}

#[test]
fn a_literal_tool_input_key_cannot_hide_usage() {
    let dir = Scratch::new();
    let db = open_db(&path_str(&dir.0.join("db.sqlite3"))).unwrap();
    let id = "11111111-1111-4111-8111-111111111111";
    let rows = [
        json!({"type":"user","sessionId":id,"timestamp":moment(1),"message":{"role":"user","content":"Read a file"}}),
        json!({"type":"assistant","sessionId":id,"timestamp":moment(2),"message":{
            "id":"m1","role":"assistant","model":"claude-sonnet-4-6","stop_reason":"tool_use",
            "content":[{"type":"tool_use","name":"Read","id":"t1","input":{"$serde_json::private::RawValue":"literal"}}],
            "usage":{"input_tokens":1000,"output_tokens":100}
        }}),
    ];
    let path = dir.write("parent.jsonl", &rows, false);
    sync_file(&db, "claude", &path, &SyncOptions::default()).unwrap();
    assert_eq!(db::i(&sources(&db), "skipped"), Some(0));
    let calls: i64 = db.query_row("SELECT count(*) FROM trail_usage", [], |r| r.get(0)).unwrap();
    assert_eq!(calls, 1);
}

#[test]
fn bounded_lines_replayed_at_tail() {
    let dir = Scratch::new();
    let db = open_db(&path_str(&dir.0.join("db.sqlite3"))).unwrap();
    let p = dir.write("big.jsonl", &[codex("session_meta", json!({"id": "big"}), 0)], false);
    fs::OpenOptions::new()
        .append(true)
        .open(&p)
        .unwrap()
        .write_all(&[b'X'; 350])
        .unwrap();
    with_limits(150, PARSER_REVISION, || {
        sync_file(&db, "codex", &p, &SyncOptions::default()).unwrap();
        let start = db::i(&sources(&db), "cursor").unwrap();
        assert!((start as u64) < fs::metadata(&p).unwrap().len());
        fs::OpenOptions::new().append(true).open(&p).unwrap().write_all(b"\n").unwrap();
        sync_file(&db, "codex", &p, &SyncOptions::default()).unwrap();
        let row = sources(&db);
        assert_eq!(db::i(&row, "skipped"), Some(1));
        assert_eq!(db::i(&row, "cursor").unwrap() as u64, fs::metadata(&p).unwrap().len());
    });
}

#[test]
fn parser_version_replay_retains_only_previously_captured_text() {
    let dir = Scratch::new();
    let db = open_db(&path_str(&dir.0.join("db.sqlite3"))).unwrap();
    let keep = SyncOptions {
        keep_text: true,
        ..Default::default()
    };
    let path = dir.write("old.jsonl", &native("t"), false);
    sync_file(&db, "codex", &path, &keep).unwrap();
    dir.write(
        "old.jsonl",
        &[codex(
            "event_msg",
            json!({"type": "user_message", "message": "metadata only private"}),
            20,
        )],
        true,
    );
    sync_file(&db, "codex", &path, &SyncOptions::default()).unwrap();
    with_limits(LINE_LIMIT, PARSER_REVISION + 1, || {
        assert_eq!(sync_file(&db, "codex", &path, &SyncOptions::default()).unwrap().0, "indexed");
        assert_eq!(sync_file(&db, "codex", &path, &SyncOptions::default()).unwrap().0, "unchanged");
        let content = db::maps(&db, "SELECT prompt,final FROM exchanges ORDER BY started", []).unwrap();
        assert_eq!(content[0]["prompt"], json!("Please test this feature"));
        assert_eq!(content[0]["final"], json!("Verified result."));
        assert_eq!(
            (content[1]["prompt"].clone(), content[1]["final"].clone()),
            (Value::Null, Value::Null)
        );
        assert_eq!(sync_file(&db, "codex", &path, &keep).unwrap().0, "indexed");
        let latest: String = db
            .query_row("SELECT prompt FROM exchanges ORDER BY started DESC LIMIT 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(latest, "metadata only private");
    });
    let err = sync_file(&db, "codex", &path, &SyncOptions::default()).unwrap_err().to_string();
    assert!(err.contains("newer"), "{err}");
}

#[test]
fn on_demand_text_located_in_standard_roots() {
    let dir = Scratch::new();
    let db = open_db(&path_str(&dir.0.join("db.sqlite3"))).unwrap();
    let p = dir.write("chosen.jsonl", &native("t"), false);
    sync_file(&db, "codex", &p, &SyncOptions::default()).unwrap();
    let id: String = db.query_row("SELECT id FROM trail_exchanges", [], |r| r.get(0)).unwrap();
    let mut out = Vec::new();
    cmd_show(&db, &id, true, Some(&path_str(&p)), &mut out).unwrap();
    let record: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(record["text_source"], json!("on-demand"));
    assert_eq!(record["prompt"], json!("Please test this feature"));
    let stored: Option<String> = db.query_row("SELECT prompt FROM exchanges", [], |r| r.get(0)).unwrap();
    assert_eq!(stored, None);
    let other = dir.write("other.jsonl", &native("t"), false);
    let err = cmd_show(&db, &id, true, Some(&path_str(&other)), &mut Vec::new())
        .unwrap_err()
        .to_string();
    assert!(err.contains("selected source"), "{err}");
    dir.write("chosen.jsonl", &native("different"), false);
    let err = cmd_show(&db, &id, true, Some(&path_str(&p)), &mut Vec::new())
        .unwrap_err()
        .to_string();
    assert!(err.contains("selected source"), "{err}");
}

// spec[verify connection.redact.known-value]
#[test]
fn checked_source_keeps_its_watermark_and_retries_from_the_native_file() {
    let dir = Scratch::new();
    let db = open_db(&path_str(&dir.0.join("checked.sqlite3"))).unwrap();
    let opts = SyncOptions {
        keep_text: true,
        ..Default::default()
    };
    let mut rows = native("local-fixture");
    let path = dir.write("source.jsonl", &rows[..2], false);
    sync_file_checked(&db, "codex", &path, &opts, &|texts| {
        Ok(texts.iter().map(|s| s.to_string()).collect())
    })
    .unwrap();
    let before = sources(&db);
    rows[2]["payload"]["message"] = json!("Prepare fixture-orchid-912");
    rows[3]["payload"]["content"] = json!("Prepare fixture-orchid-912");
    rows[9]["payload"]["content"] = json!("Result fixture-orchid-912");
    dir.write("source.jsonl", &rows[2..], true);
    let batches = std::cell::RefCell::new(Vec::new());
    let check = |input: &[&str]| -> Result<Vec<String>> {
        batches.borrow_mut().extend(input.iter().map(|s| (*s).to_owned()));
        Ok(input.iter().map(|s| s.replace("fixture-orchid-912", "[redacted]")).collect())
    };
    let interrupted = |input: &[&str]| -> Result<Vec<String>> {
        if input.iter().any(|s| s.starts_with("Result ")) {
            return value("Synthetic checker unavailable");
        }
        check(input)
    };
    assert!(sync_file_checked(&db, "codex", &path, &opts, &interrupted).is_err());
    assert_eq!(sources(&db), before);
    assert_eq!(
        db.query_row("SELECT count(*) FROM exchanges", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        0
    );
    sync_file_checked(&db, "codex", &path, &opts, &check).unwrap();
    let row = db::first(&db, "SELECT prompt, final, words, chars FROM exchanges", [])
        .unwrap()
        .unwrap();
    assert_eq!(row["prompt"], "Prepare [redacted]");
    assert_eq!(row["final"], "Result [redacted]");
    assert_eq!(row["words"], 2);
    assert_eq!(row["chars"], 26);
    assert_eq!(sources(&db)["cursor"], fs::metadata(&path).unwrap().len());
    let checked = batches.into_inner().join("\n");
    for excluded in ["TOOL-ARG-SECRET", "TOOL-OUTPUT-SECRET", "intermediate"] {
        assert!(!checked.contains(excluded));
    }
    for entry in fs::read_dir(&dir.0).unwrap().flatten().filter(|e| e.path() != path) {
        assert!(!fs::read(entry.path()).unwrap().windows(18).any(|v| v == b"fixture-orchid-912"));
    }
}

#[test]
fn checked_metadata_rebuild_and_same_source_binding_fail_closed() {
    let dir = Scratch::new();
    let db = open_db(":memory:").unwrap();
    let path = dir.write("fixture.jsonl", &native("fixture-thread"), false);
    let pass = |texts: &[&str]| Ok(texts.iter().map(|s| s.to_string()).collect());
    let check = |texts: &[&str]| Ok(texts.iter().map(|s| s.replace("fixture-identity-860", "[redacted]")).collect());
    let seen = std::cell::RefCell::new(String::new());
    let metadata = |texts: &[&str]| {
        seen.borrow_mut().push_str(&texts.join("\n"));
        pass(texts)
    };
    sync_file_checked(&db, "codex", &path, &SyncOptions::default(), &metadata).unwrap();
    let before = sources(&db);
    let rows = db::maps(&db, "SELECT * FROM exchanges", []).unwrap();
    assert!(rows[0]["prompt"].is_null() && rows[0]["final"].is_null());
    for excluded in ["Please test this feature", "Verified result.", "TOOL-ARG-SECRET", "intermediate"] {
        assert!(!seen.borrow().contains(excluded));
    }
    let project = SyncOptions {
        project: Some("fixture-identity-860".into()),
        ..Default::default()
    };
    assert!(sync_file_checked(&db, "codex", &path, &project, &check).is_err());
    assert_eq!(sources(&db), before);
    let mut changed = native("fixture-thread");
    changed[1]["payload"]["model"] = json!("fixture-identity-860");
    let path = dir.write("fixture.jsonl", &changed, false);
    let rebuild = SyncOptions {
        rebuild: true,
        ..Default::default()
    };
    assert!(sync_file_checked(&db, "codex", &path, &rebuild, &check).is_err());
    assert!(sync_file_checked(&db, "codex", &path, &rebuild, &|_| Ok(Vec::new())).is_err());
    assert_eq!(sources(&db), before);
    assert_eq!(db::maps(&db, "SELECT * FROM exchanges", []).unwrap(), rows);
}

#[test]
fn checked_source_bounds_batches_and_verifies_the_serialized_checkpoint() {
    let dir = Scratch::new();
    let db = open_db(":memory:").unwrap();
    let mut rows = native("fixture-batch");
    for counter in 10..60 {
        rows.push(codex(
            "event_msg",
            json!({"type":"user_message", "message":format!("prompt {counter}")}),
            counter,
        ));
    }
    let path = dir.write("fixture.jsonl", &rows, false);
    let opts = SyncOptions {
        keep_text: true,
        ..Default::default()
    };
    let sizes = std::cell::RefCell::new(Vec::new());
    let verify = |texts: &[&str]| -> Result<Vec<String>> {
        sizes.borrow_mut().push(texts.len());
        assert!((1..=64).contains(&texts.len()));
        assert!(serde_json::to_vec(&json!({"texts":texts}))?.len() <= 64 * 1024);
        Ok(texts.iter().map(|s| s.to_string()).collect())
    };
    let altered_state = |texts: &[&str]| -> Result<Vec<String>> {
        let mut out = verify(texts)?;
        for s in &mut out {
            if s.contains("\"parser_revision\"") {
                *s = "[redacted]".into();
            }
        }
        Ok(out)
    };
    assert!(sync_file_checked(&db, "codex", &path, &opts, &altered_state).is_err());
    assert_eq!(db.query_row("SELECT count(*) FROM sources", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    sync_file_checked(&db, "codex", &path, &opts, &verify).unwrap();
    assert!(sizes.into_inner().iter().any(|count| *count > 40));
    let before = sources(&db);
    // Escaping makes this field exceed the JSON route limit even though its UTF-8 fits.
    let oversized = "\\".repeat(40_000);
    dir.write(
        "fixture.jsonl",
        &[codex("event_msg", json!({"type":"user_message", "message":oversized}), 59)],
        true,
    );
    let err = sync_file_checked(&db, "codex", &path, &opts, &|s| Ok(s.iter().map(|s| s.to_string()).collect())).unwrap_err();
    assert!(err.to_string().contains("maximum size"));
    assert_eq!(sources(&db), before);
}

#[test]
fn checked_ingest_replays_older_cursors_and_preserves_text_choices() {
    let pass = |texts: &[&str]| Ok(texts.iter().map(|s| s.to_string()).collect());
    let redact = |texts: &[&str]| {
        Ok(texts
            .iter()
            .map(|s| {
                s.replace("Verified result.", "Checked answer")
                    .replace("Please test this feature", "Checked prompt")
            })
            .collect())
    };
    let dir = Scratch::new();
    for append in [false, true] {
        let db = open_db(":memory:").unwrap();
        let path = dir.write("prior.jsonl", &native("prior"), false);
        let keep = SyncOptions {
            keep_text: true,
            ..Default::default()
        };
        sync_file(&db, "codex", &path, &keep).unwrap();
        let before = sources(&db);
        if append {
            dir.write(
                "prior.jsonl",
                &[codex("event_msg", json!({"type":"user_message","message":"metadata only"}), 20)],
                true,
            );
        }
        assert!(sync_file_checked(&db, "codex", &path, &SyncOptions::default(), &|_| value("offline")).is_err());
        assert_eq!(sources(&db), before);
        assert_eq!(
            sync_file_checked(&db, "codex", &path, &SyncOptions::default(), &redact).unwrap().0,
            "indexed"
        );
        let kept = db::maps(&db, "SELECT prompt,final FROM exchanges ORDER BY started", []).unwrap();
        assert_eq!(kept[0]["prompt"], "Checked prompt");
        assert_eq!(kept[0]["final"], "Checked answer");
        if append {
            assert!(kept[1]["prompt"].is_null());
        }
        assert_eq!(
            sync_file_checked(&db, "codex", &path, &SyncOptions::default(), &pass).unwrap().0,
            "unchanged"
        );
        dir.write(
            "prior.jsonl",
            &[codex("event_msg", json!({"type":"user_message","message":"new person prompt"}), 30)],
            true,
        );
        let checked = sources(&db);
        assert!(sync_file(&db, "codex", &path, &keep).is_err());
        assert_eq!(sources(&db), checked);
    }
}

#[test]
fn a_long_checked_rebuild_progresses_across_broker_windows_without_replacing_live_rows_early() {
    use std::cell::Cell;
    let dir = Scratch::new();
    let database = path_str(&dir.0.join("store.sqlite3"));
    let db = open_db(&database).unwrap();
    let keep = SyncOptions {
        keep_text: true,
        ..Default::default()
    };
    let path = dir.write("long.jsonl", &native("long"), false);
    sync_file(&db, "codex", &path, &keep).unwrap();
    let original = sources(&db);
    let mut rows = Vec::new();
    for i in 0..1024 {
        rows.push(codex("turn_context", json!({"turn_id":format!("turn-{i}"),"model":"fixture"}), 1));
        rows.push(codex(
            "event_msg",
            json!({"type":"user_message","message":format!("Retained fixture text {i}")}),
            2,
        ));
        rows.push(codex(
            "response_item",
            json!({"type":"message","phase":"final_answer","role":"assistant","content":format!("Retained answer {i}")}),
            3,
        ));
    }
    dir.write("long.jsonl", &rows, true);
    let mut finished = false;
    drop(db);
    for window in 0..10 {
        let db = open_db(&database).unwrap();
        let batches = Cell::new(0);
        let result = sync_file_checked(&db, "codex", &path, &keep, &|texts| {
            batches.set(batches.get() + 1);
            if batches.get() > 60 {
                return value("Synthetic 429");
            }
            Ok(texts.iter().map(|s| s.replace("Retained fixture text", "Checked text")).collect())
        });
        let visible = db
            .query_row("SELECT count(*) FROM trail_exchanges", [], |r| r.get::<_, usize>(0))
            .unwrap();
        if result.is_ok() {
            assert!(window > 0);
            assert_eq!(visible, 1025);
            finished = true;
            break;
        }
        assert_eq!(batches.get(), 61);
        assert_eq!(visible, 1);
        assert_eq!(
            db::first(&db, "SELECT * FROM sources WHERE src=?", [original["src"].as_str().unwrap()])
                .unwrap()
                .unwrap(),
            original
        );
    }
    assert!(finished, "The same source exhausted every synthetic rate window");
    let db = open_db(&database).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM sources", [], |r| r.get::<_, usize>(0)).unwrap(),
        1
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM exchanges WHERE prompt LIKE 'Checked text %'", [], |r| r
            .get::<_, usize>(0))
            .unwrap(),
        1024
    );
}

#[test]
fn checked_ingestion_targets_one_snapshot_and_resumes_incomplete_oversized_records() {
    use std::cell::Cell;
    let dir = Scratch::new();
    let db = open_db(&path_str(&dir.0.join("store.sqlite3"))).unwrap();
    let path = dir.write("active.jsonl", &native("active"), false);
    let initial_size = fs::metadata(&path).unwrap().len();
    let once = Cell::new(false);
    sync_file_checked(&db, "codex", &path, &SyncOptions::default(), &|texts| {
        if !once.replace(true) {
            let mut f = fs::OpenOptions::new().append(true).open(&path)?;
            f.write_all(&vec![b'x'; 900_000])?;
        }
        Ok(texts.iter().map(|text| (*text).to_owned()).collect())
    })
    .unwrap();
    assert_eq!(db::i(&sources(&db), "size"), Some(initial_size as i64));
    with_limits(1024, PARSER_REVISION, || {
        let check = |texts: &[&str]| Ok(texts.iter().map(|text| (*text).to_owned()).collect());
        sync_file_checked(&db, "codex", &path, &SyncOptions::default(), &check).unwrap();
        let row = sources(&db);
        let saved: State = serde_json::from_str(db::s(&row, "state").unwrap()).unwrap();
        assert_eq!(db::i(&row, "cursor"), Some(initial_size as i64));
        assert_eq!(db::i(&row, "skipped"), Some(0));
        assert_eq!(saved["checked_skip"], initial_size + 900_000);
        assert_eq!(saved["checked_ingest"], 2);
        fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"\n").unwrap();
        dir.write("active.jsonl", &[codex("turn_context", json!({"turn_id":"after"}), 4)], true);
        sync_file_checked(&db, "codex", &path, &SyncOptions::default(), &check).unwrap();
        let row = sources(&db);
        let saved: State = serde_json::from_str(db::s(&row, "state").unwrap()).unwrap();
        assert_eq!(db::i(&row, "cursor"), Some(fs::metadata(&path).unwrap().len() as i64));
        assert_eq!(db::i(&row, "skipped"), Some(1));
        assert!(!saved.contains_key("checked_skip"));
        assert_eq!(saved["checked_ingest"], 1);
    });
}

#[test]
fn checked_rebuild_keeps_a_future_stage_and_restarts_after_a_source_replacement() {
    use std::cell::Cell;
    let dir = Scratch::new();
    let db = open_db(&path_str(&dir.0.join("store.sqlite3"))).unwrap();
    let path = dir.write("replace.jsonl", &native("original"), false);
    let keep = SyncOptions {
        keep_text: true,
        ..Default::default()
    };
    sync_file(&db, "codex", &path, &keep).unwrap();
    let original = sources(&db);
    let mut many = Vec::new();
    for i in 0..600 {
        many.push(codex("turn_context", json!({"turn_id":format!("t{i}")}), 3));
        many.push(codex(
            "event_msg",
            json!({"type":"user_message","message":"additional private text"}),
            3,
        ));
    }
    dir.write("replace.jsonl", &many, true);
    let calls = Cell::new(0);
    let check = |texts: &[&str]| Ok(texts.iter().map(|text| (*text).to_owned()).collect());
    assert!(sync_file_checked(&db, "codex", &path, &SyncOptions::default(), &|texts| {
        calls.set(calls.get() + 1);
        if calls.get() > 25 {
            return value("Synthetic busy");
        }
        check(texts)
    })
    .is_err());
    let stage = db::first(&db, "SELECT * FROM sources WHERE active=0", []).unwrap().unwrap();
    let stage_key = db::s(&stage, "src").unwrap();
    let stage_state = db::s(&stage, "state").unwrap();
    let mut future: State = serde_json::from_str(stage_state).unwrap();
    future.insert("checked_ingest".into(), Value::from(99));
    let unknown = serde_json::to_string(&future).unwrap();
    db.execute("UPDATE sources SET state=? WHERE src=?", params![unknown, stage_key])
        .unwrap();
    assert!(sync_file_checked(&db, "codex", &path, &keep, &check)
        .unwrap_err()
        .to_string()
        .contains("Update Trail"));
    let saved: String = db
        .query_row("SELECT state FROM sources WHERE src=?", [stage_key], |r| r.get(0))
        .unwrap();
    assert_eq!(saved, unknown);
    db.execute("UPDATE sources SET state=? WHERE src=?", params![stage_state, stage_key])
        .unwrap();
    let replaced = dir.write("new.jsonl", &native("replacement"), false);
    fs::rename(replaced, &path).unwrap();
    sync_file_checked(&db, "codex", &path, &SyncOptions::default(), &check).unwrap();
    assert_ne!(sources(&db)["sid"], original["sid"]);
    assert_eq!(db.query_row("SELECT count(*) FROM sources", [], |r| r.get::<_, u64>(0)).unwrap(), 1);
    assert_eq!(
        db.query_row("SELECT count(*) FROM exchanges WHERE prompt IS NOT NULL", [], |r| r
            .get::<_, u64>(0))
            .unwrap(),
        0
    );
}

#[cfg(unix)]
#[test]
fn history_source_version_rejects_an_append_replacement_or_symlink() {
    let dir = Scratch::new();
    let path = dir.write("source.jsonl", &[json!("first")], false);
    let descriptor = File::open(&path).unwrap();
    let first = descriptor.metadata().unwrap();
    assert!(history_source_unchanged(&path, &descriptor, &first).unwrap());
    dir.write("source.jsonl", &[json!("more")], true);
    assert!(!history_source_unchanged(&path, &descriptor, &first).unwrap());
    let second = descriptor.metadata().unwrap();
    let moved = dir.0.join("saved");
    fs::rename(&path, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &path).unwrap();
    assert!(!history_source_unchanged(&path, &descriptor, &second).unwrap());
    fs::remove_file(&path).unwrap();
    fs::copy(&moved, &path).unwrap();
    assert!(!history_source_unchanged(&path, &descriptor, &second).unwrap());
}

#[cfg(unix)]
#[test]
fn default_roots_include_vapor_managed_profiles_and_reject_symlinks() {
    let home = Scratch::new();
    let codex_profile = home.0.join(".config/vapor/profiles/codex/codex-5-2");
    let claude_profile = home.0.join(".config/vapor/profiles/claude/work");
    let grok_profile = home.0.join(".config/vapor/profiles/grok/work");
    fs::create_dir_all(&grok_profile).unwrap();
    let hidden_profile = home.0.join(".config/vapor/profiles/codex/.staging");
    let external = Scratch::new();
    fs::create_dir_all(&codex_profile).unwrap();
    fs::create_dir_all(&claude_profile).unwrap();
    fs::create_dir_all(&hidden_profile).unwrap();
    fs::write(home.0.join(".config/vapor/profiles/codex/notes.txt"), b"x").unwrap();
    std::os::unix::fs::symlink(&external.0, home.0.join(".config/vapor/profiles/codex/linked")).unwrap();

    let roots = default_roots_for(&home.0);
    assert!(roots.contains(&("codex", codex_profile.join("sessions"))));
    assert!(roots.contains(&("codex", codex_profile.join("archived_sessions"))));
    assert!(roots.contains(&("claude", claude_profile.join("projects"))));
    assert!(roots.contains(&("grok", home.0.join(".grok/agent-host/sessions"))));
    assert!(roots.contains(&("grok", grok_profile.join("agent-host/sessions"))));
    assert!(!roots.iter().any(|(_, p)| p.starts_with(&hidden_profile)));
    assert!(!roots.iter().any(|(_, p)| p.to_string_lossy().contains("linked")));
}

#[test]
fn buildlog_v2_exports_hourly_buckets_and_claude_and_antigravity_workers() {
    use crate::buildlog::scoped_export;
    let dir = Scratch::new();
    let db = open_db(&path_str(&dir.0.join("store.sqlite3"))).unwrap();

    // 1. Claude parent turn spanning a day boundary + sidechain Claude worker.
    let claude_sid = "11111111-1111-4111-8111-111111111111";
    fs::create_dir_all(dir.0.join("projects/proj")).unwrap();
    let claude_parent = dir.write(
        "projects/proj/parent.jsonl",
        &[
            json!({"type":"user","sessionId":claude_sid,"timestamp":"2026-12-12T23:30:00.000Z","message":{"role":"user","content":"Ship vapor fix"}}),
            json!({"type":"assistant","sessionId":claude_sid,"timestamp":"2026-12-12T23:40:00.000Z","message":{"id":"m1","role":"assistant","model":"claude-fable-5-2","content":[{"type":"text","text":"Working"}],"usage":{"input_tokens":1000,"cache_read_input_tokens":2000,"cache_creation_input_tokens":0,"output_tokens":100}}}),
            json!({"type":"assistant","sessionId":claude_sid,"timestamp":"2026-12-13T00:15:00.000Z","message":{"id":"m2","role":"assistant","model":"claude-fable-5-2","stop_reason":"end_turn","content":[{"type":"text","text":"Done"}],"usage":{"input_tokens":500,"cache_read_input_tokens":3000,"cache_creation_input_tokens":0,"output_tokens":200}}}),
        ],
        false,
    );
    let claude_worker = dir.write(
        "projects/proj/agent-w1.jsonl",
        &[
            json!({"type":"user","isSidechain":true,"agentId":"w1","sessionId":claude_sid,"timestamp":"2026-12-12T23:45:00.000Z","message":{"role":"user","content":"Audit module"}}),
            json!({"type":"assistant","isSidechain":true,"agentId":"w1","sessionId":claude_sid,"timestamp":"2026-12-13T01:10:00.000Z","message":{"id":"mw1","role":"assistant","model":"claude-fable-5-2","stop_reason":"end_turn","content":[{"type":"text","text":"Checked"}],"usage":{"input_tokens":400,"cache_read_input_tokens":1600,"cache_creation_input_tokens":0,"output_tokens":50}}}),
        ],
        false,
    );
    sync_file(&db, "claude", &claude_parent, &SyncOptions::default()).unwrap();
    sync_file(&db, "claude", &claude_worker, &SyncOptions::default()).unwrap();

    // 2. Antigravity parent turn + subagent worker that is later repurposed by a human turn.
    let agy_parent_uuid = "aaaa1111-2222-4333-8444-555555555555";
    let agy_worker_uuid = "bbbb1111-2222-4333-8444-555555555555";
    fs::create_dir_all(dir.0.join(format!("brain/{agy_parent_uuid}/.system_generated/logs"))).unwrap();
    fs::create_dir_all(dir.0.join(format!("brain/{agy_worker_uuid}/.system_generated/logs"))).unwrap();
    let agy_parent = dir.write(
        &format!("brain/{agy_parent_uuid}/.system_generated/logs/transcript.jsonl"),
        &[
            json!({"source":"USER_EXPLICIT","type":"USER_INPUT","step_index":0,"created_at":"2026-12-13T10:00:00.000Z","content":"<USER_REQUEST>Check vapor trail</USER_REQUEST>"}),
            json!({"source":"MODEL","type":"PLANNER_RESPONSE","step_index":1,"created_at":"2026-12-13T10:05:00.000Z","model":"gemini-4-hydrogen-tiered-xhigh","input_tokens":2000,"cache_read_tokens":8000,"output_tokens":300,"status":"DONE","content":"Done"}),
        ],
        false,
    );
    let agy_worker = dir.write(
        &format!("brain/{agy_worker_uuid}/.system_generated/logs/transcript.jsonl"),
        &[
            json!({"source":"SYSTEM","type":"SYSTEM_MESSAGE","step_index":0,"created_at":"2026-12-13T10:01:00.000Z","content":"Subagent brief"}),
            json!({"source":"MODEL","type":"PLANNER_RESPONSE","step_index":1,"created_at":"2026-12-13T10:02:00.000Z","model":"gemini-4-neon-xhigh","input_tokens":1500,"cache_read_tokens":4500,"output_tokens":150,"status":"DONE","content":"Worker output"}),
            json!({"source":"USER_EXPLICIT","type":"USER_INPUT","step_index":2,"created_at":"2026-12-13T10:04:00.000Z","content":"<USER_REQUEST>Repurposed by owner</USER_REQUEST>"}),
            json!({"source":"MODEL","type":"PLANNER_RESPONSE","step_index":3,"created_at":"2026-12-13T10:04:30.000Z","model":"gemini-4-neon-xhigh","input_tokens":9999,"cache_read_tokens":0,"output_tokens":999,"status":"DONE","content":"Post-takeover"}),
        ],
        false,
    );
    sync_file(&db, "antigravity", &agy_parent, &SyncOptions::default()).unwrap();
    sync_file(&db, "antigravity", &agy_worker, &SyncOptions::default()).unwrap();

    let claude_key = parser::session_key("claude", claude_sid);
    let agy_worker_sid = parser::session_key("antigravity", agy_worker_uuid);
    let digest = "a".repeat(64);
    let c_start = 1_797_118_200_000_i64; // 2026-12-12T23:30:00Z
    let c_end = 1_797_120_900_000_i64; // 2026-12-13T00:15:00Z
    let a_start = 1_797_156_000_000_i64; // 2026-12-13T10:00:00Z
    let a_end = 1_797_156_300_000_i64; // 2026-12-13T10:05:00Z

    // v1 stays byte-compatible (no hours, rejects workers field).
    let bad_v1 = json!({
        "schema": "vapor-trail.buildlog.scope.v1",
        "eventsSha256": digest,
        "events": [{"id": format!("aaaa11:{a_start}:0"), "provider": "antigravity", "sessionKey": "aaaa11", "startMs": a_start, "endMs": a_end, "workers": []}]
    });
    assert!(scoped_export(&db, &bad_v1).is_err());

    let scope_v2 = json!({
        "schema": "vapor-trail.buildlog.scope.v2",
        "eventsSha256": digest,
        "events": [
            {
                "id": format!("{claude_key}:{c_start}"),
                "provider": "claude",
                "sessionKey": claude_key,
                "startMs": c_start,
                "endMs": c_end
            },
            {
                "id": format!("aaaa11:{a_start}:0"),
                "provider": "antigravity",
                "sessionKey": "aaaa11",
                "startMs": a_start,
                "endMs": a_end,
                "workers": [{"sessionId": agy_worker_sid, "startMs": a_start + 60_000}]
            }
        ]
    });
    let exported = scoped_export(&db, &scope_v2).unwrap();
    assert_eq!(exported["schema"], "vapor-trail.buildlog.scoped.v2");
    let receipts = exported["receipts"].as_array().unwrap();
    assert_eq!(receipts.len(), 2);

    // Claude receipt spans 3 distinct UTC hours (23:00Z parent, 00:00Z parent, 01:00Z worker).
    let crec = &receipts[0];
    assert_eq!(crec["calls"], 3);
    assert_eq!(crec["workerCalls"], 1);
    assert_eq!(crec["pricedCalls"], 3);
    assert_eq!(crec["inputTokens"], 3000 + 3500 + 2000);
    assert_eq!(crec["outputTokens"], 100 + 200 + 50);
    let chours = crec["hours"].as_array().unwrap();
    assert_eq!(chours.len(), 3);
    assert_eq!(chours[0]["hourMs"], 1_797_116_400_000_i64);
    assert_eq!(chours[1]["hourMs"], 1_797_120_000_000_i64);
    assert_eq!(chours[2]["hourMs"], 1_797_123_600_000_i64);
    assert_eq!(chours[2]["workerCalls"], 1);
    let sum_in: i64 = chours.iter().map(|h| h["inputTokens"].as_i64().unwrap()).sum();
    let sum_fuel: i64 = chours.iter().map(|h| h["microfuel"].as_i64().unwrap()).sum();
    assert_eq!(Some(sum_in), crec["inputTokens"].as_i64());
    assert_eq!(Some(sum_fuel), crec["microfuel"].as_i64());

    // Antigravity receipt prices both -tiered-xhigh parent and -xhigh worker, excluding post-takeover turn.
    let arec = &receipts[1];
    assert_eq!(arec["calls"], 2);
    assert_eq!(arec["workerCalls"], 1);
    assert_eq!(arec["pricedCalls"], 2);
    assert_eq!(arec["inputTokens"], 10_000 + 6_000);
    assert_eq!(arec["outputTokens"], 300 + 150);
    assert!(arec["microfuel"].as_i64().unwrap() > 0);

    // Negative v2 boundary checks: workers on non-Antigravity, out-of-range worker startMs,
    // duplicate worker sessionId across events, and parent/worker sessionId collision.
    let non_agy_workers = json!({
        "schema": "vapor-trail.buildlog.scope.v2",
        "eventsSha256": digest,
        "events": [{
            "id": format!("{claude_key}:{c_start}"),
            "provider": "claude",
            "sessionKey": claude_key,
            "startMs": c_start,
            "endMs": c_end,
            "workers": [{"sessionId": agy_worker_sid, "startMs": c_start}]
        }]
    });
    assert!(scoped_export(&db, &non_agy_workers).is_err());

    let out_of_window_worker = json!({
        "schema": "vapor-trail.buildlog.scope.v2",
        "eventsSha256": digest,
        "events": [{
            "id": format!("aaaa11:{a_start}:0"),
            "provider": "antigravity",
            "sessionKey": "aaaa11",
            "startMs": a_start,
            "endMs": a_end,
            "workers": [{"sessionId": agy_worker_sid, "startMs": a_start - 1}]
        }]
    });
    assert!(scoped_export(&db, &out_of_window_worker).is_err());

    let duplicate_worker = json!({
        "schema": "vapor-trail.buildlog.scope.v2",
        "eventsSha256": digest,
        "events": [
            {
                "id": format!("aaaa11:{a_start}:0"),
                "provider": "antigravity",
                "sessionKey": "aaaa11",
                "startMs": a_start,
                "endMs": a_end,
                "workers": [{"sessionId": agy_worker_sid, "startMs": a_start + 60_000}]
            },
            {
                "id": format!("aaaa11:{}:2", a_end + 1000),
                "provider": "antigravity",
                "sessionKey": "aaaa11",
                "startMs": a_end + 1000,
                "endMs": a_end + 2000,
                "workers": [{"sessionId": agy_worker_sid, "startMs": a_end + 1500}]
            }
        ]
    });
    assert!(scoped_export(&db, &duplicate_worker).is_err());

    let parent_worker_collision = json!({
        "schema": "vapor-trail.buildlog.scope.v2",
        "eventsSha256": digest,
        "events": [
            {
                "id": format!("aaaa11:{a_start}:0"),
                "provider": "antigravity",
                "sessionKey": "aaaa11",
                "startMs": a_start,
                "endMs": a_end,
                "workers": [{"sessionId": agy_worker_sid, "startMs": a_start + 60_000}]
            },
            {
                "id": format!("bbbb11:{}:2", a_start + 240_000),
                "provider": "antigravity",
                "sessionKey": "bbbb11",
                "startMs": a_start + 240_000,
                "endMs": a_start + 270_000
            }
        ]
    });
    assert!(scoped_export(&db, &parent_worker_collision).is_err());

    // 3. Codex multi-steering root turn + non-human subagent wake + unadmitted human boundary cutoff
    // (v2 attributes worker calls across steered turns and past 0-word subagent notification wakes in
    // the same root_turn while stopping before an unadmitted human parent turn; v1 keeps repeated_roots
    // suppression intact).
    let codex_parent_id = "cccc1111-2222-4333-8444-555555555555";
    let codex_worker_id = "dddd1111-2222-4333-8444-555555555555";
    let codex_parent_file = dir.write(
        "codex_parent.jsonl",
        &[
            codex("session_meta", json!({"id": codex_parent_id}), 0),
            codex("turn_context", json!({"turn_id": "shared-root", "model": "gpt-6.2-sol"}), 0),
            codex("event_msg", json!({"type": "user_message", "message": "Start swarm"}), 10),
            codex(
                "token_usage_record",
                json!({"thread_id": codex_parent_id, "turn_id": "shared-root", "root_turn_id": "shared-root", "response_id": "rp1", "model": "gpt-6.2-sol",
                       "usage": {"input_tokens": 1000, "cached_input_tokens": 500, "cache_write_input_tokens": 0, "output_tokens": 100, "reasoning_output_tokens": 0}}),
                12,
            ),
            // Non-human subagent notification wake on a new turn_id (words = 0, chars = 0) must not truncate running workers.
            codex("turn_context", json!({"turn_id": "subagent-wake-1", "model": "gpt-6.2-sol"}), 16),
            codex(
                "event_msg",
                json!({"type": "user_message", "message": "<subagent_notification>{\"agent_id\":\"w1\",\"status\":\"completed\"}</subagent_notification>"}),
                16,
            ),
            codex(
                "token_usage_record",
                json!({"thread_id": codex_parent_id, "turn_id": "subagent-wake-1", "root_turn_id": "shared-root", "response_id": "rp_wake1", "model": "gpt-6.2-sol",
                       "usage": {"input_tokens": 500, "cached_input_tokens": 0, "cache_write_input_tokens": 0, "output_tokens": 50, "reasoning_output_tokens": 0}}),
                17,
            ),
            // Reset back onto shared-root for mid-turn human steering.
            codex("turn_context", json!({"turn_id": "shared-root", "model": "gpt-6.2-sol"}), 20),
            codex("event_msg", json!({"type": "user_message", "message": "Keep going"}), 20),
            codex(
                "token_usage_record",
                json!({"thread_id": codex_parent_id, "turn_id": "shared-root", "root_turn_id": "shared-root", "response_id": "rp2", "model": "gpt-6.2-sol",
                       "usage": {"input_tokens": 2000, "cached_input_tokens": 1000, "cache_write_input_tokens": 0, "output_tokens": 200, "reasoning_output_tokens": 0}}),
                22,
            ),
            codex("turn_context", json!({"turn_id": "subagent-wake-2", "model": "gpt-6.2-sol"}), 23),
            codex(
                "event_msg",
                json!({"type": "user_message", "message": "<subagent_notification>{\"agent_id\":\"w2\",\"status\":\"completed\"}</subagent_notification>"}),
                23,
            ),
            codex(
                "token_usage_record",
                json!({"thread_id": codex_parent_id, "turn_id": "subagent-wake-2", "root_turn_id": "shared-root", "response_id": "rp_wake2", "model": "gpt-6.2-sol",
                       "usage": {"input_tokens": 500, "cached_input_tokens": 0, "cache_write_input_tokens": 0, "output_tokens": 50, "reasoning_output_tokens": 0}}),
                24,
            ),
            codex("turn_context", json!({"turn_id": "off-project-turn", "model": "gpt-6.2-sol"}), 30),
            codex("event_msg", json!({"type": "user_message", "message": "Off-project turn"}), 30),
        ],
        false,
    );
    let codex_worker_file = dir.write(
        "codex_worker.jsonl",
        &[
            codex(
                "session_meta",
                json!({"id": codex_worker_id, "thread_source": "subagent", "parent_thread_id": codex_parent_id}),
                11,
            ),
            codex("turn_context", json!({"turn_id": "wturn1", "model": "gpt-6.2-sol"}), 11),
            codex(
                "token_usage_record",
                json!({"thread_id": codex_worker_id, "turn_id": "wturn1", "root_turn_id": "shared-root", "response_id": "rw1", "model": "gpt-6.2-sol",
                       "usage": {"input_tokens": 3000, "cached_input_tokens": 1500, "cache_write_input_tokens": 0, "output_tokens": 300, "reasoning_output_tokens": 0}}),
                15,
            ),
            codex(
                "token_usage_record",
                json!({"thread_id": codex_worker_id, "turn_id": "wturn1", "root_turn_id": "shared-root", "response_id": "rw1b_after_wake", "model": "gpt-6.2-sol",
                       "usage": {"input_tokens": 700, "cached_input_tokens": 0, "cache_write_input_tokens": 0, "output_tokens": 70, "reasoning_output_tokens": 0}}),
                18,
            ),
            codex(
                "token_usage_record",
                json!({"thread_id": codex_worker_id, "turn_id": "wturn1", "root_turn_id": "shared-root", "response_id": "rw2", "model": "gpt-6.2-sol",
                       "usage": {"input_tokens": 4000, "cached_input_tokens": 2000, "cache_write_input_tokens": 0, "output_tokens": 400, "reasoning_output_tokens": 0}}),
                25,
            ),
            codex(
                "token_usage_record",
                json!({"thread_id": codex_worker_id, "turn_id": "wturn1", "root_turn_id": "shared-root", "response_id": "rw3_after_unadmitted", "model": "gpt-6.2-sol",
                       "usage": {"input_tokens": 9000, "cached_input_tokens": 0, "cache_write_input_tokens": 0, "output_tokens": 900, "reasoning_output_tokens": 0}}),
                32,
            ),
        ],
        false,
    );
    sync_file(&db, "codex", &codex_parent_file, &SyncOptions::default()).unwrap();
    sync_file(&db, "codex", &codex_worker_file, &SyncOptions::default()).unwrap();

    let codex_key = parser::session_key("codex", codex_parent_id);
    let t0 = 1_790_856_000_000_i64; // 2026-10-01T12:00:00Z
    let codex_events = json!([
        {"id": format!("{codex_key}:{}", t0 + 10_000), "provider": "codex", "sessionKey": codex_key, "startMs": t0 + 10_000, "endMs": t0 + 18_500},
        {"id": format!("{codex_key}:{}", t0 + 20_000), "provider": "codex", "sessionKey": codex_key, "startMs": t0 + 20_000, "endMs": t0 + 40_000}
    ]);
    let codex_v1 = scoped_export(
        &db,
        &json!({"schema": "vapor-trail.buildlog.scope.v1", "eventsSha256": digest, "events": codex_events}),
    )
    .unwrap();
    assert_eq!(codex_v1["receipts"][0]["workerCalls"], 0);
    assert_eq!(codex_v1["receipts"][1]["workerCalls"], 0);

    let codex_v2 = scoped_export(
        &db,
        &json!({"schema": "vapor-trail.buildlog.scope.v2", "eventsSha256": digest, "events": codex_events}),
    )
    .unwrap();
    assert_eq!(codex_v2["receipts"][0]["calls"], 3);
    assert_eq!(codex_v2["receipts"][0]["workerCalls"], 2);
    assert_eq!(codex_v2["receipts"][0]["inputTokens"], 1000 + 3000 + 700);
    assert_eq!(codex_v2["receipts"][1]["calls"], 2);
    assert_eq!(codex_v2["receipts"][1]["workerCalls"], 1);
    assert_eq!(codex_v2["receipts"][1]["inputTokens"], 2000 + 4000);
}

#[test]
fn buildlog_v2_exports_vapor_notice_exchanges_with_zero_person_words() {
    use crate::buildlog::scoped_export;
    let dir = Scratch::new();
    let db = open_db(&path_str(&dir.0.join("store.sqlite3"))).unwrap();

    let sid = "22222222-2222-4222-8222-222222222222";
    fs::create_dir_all(dir.0.join("projects/proj")).unwrap();
    let transcript = dir.write(
        "projects/proj/landing.jsonl",
        &[
            json!({"type":"user","uuid":"u1","sessionId":sid,"timestamp":"2026-12-13T10:00:00.000Z","message":{"role":"user","content":"Land PR 178"}}),
            json!({"type":"assistant","uuid":"a1","sessionId":sid,"timestamp":"2026-12-13T10:01:00.000Z","message":{"id":"m1","role":"assistant","model":"claude-fable-5-2","stop_reason":"end_turn","content":[{"type":"text","text":"Waiting on CI"}],"usage":{"input_tokens":1000,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"output_tokens":100}}}),
            json!({"type":"user","uuid":"u2","sessionId":sid,"timestamp":"2026-12-13T10:05:00.000Z","message":{"role":"user","content":"Vapor: The check Fast-Linux failed on pull request #178 at commit abc1234."}}),
            json!({"type":"assistant","uuid":"a2","sessionId":sid,"timestamp":"2026-12-13T10:08:00.000Z","message":{"id":"m2","role":"assistant","model":"claude-fable-5-2","stop_reason":"end_turn","content":[{"type":"text","text":"Fixed CI"}],"usage":{"input_tokens":2500,"cache_read_input_tokens":500,"cache_creation_input_tokens":0,"output_tokens":200}}}),
            json!({"type":"user","uuid":"u3","sessionId":sid,"timestamp":"2026-12-13T10:12:00.000Z","message":{"role":"user","content":"Vapor: Pull request #178 merged."}}),
            json!({"type":"assistant","uuid":"a3","sessionId":sid,"timestamp":"2026-12-13T10:12:30.000Z","message":{"id":"m3","role":"assistant","model":"claude-fable-5-2","stop_reason":"end_turn","content":[{"type":"text","text":"Merged."}],"usage":{"input_tokens":300,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"output_tokens":20}}}),
        ],
        false,
    );
    sync_file(&db, "claude", &transcript, &SyncOptions::default()).unwrap();

    // Trail records all 3 exchanges for fuel/token accounting, with only 1 carrying person words.
    let (total, human): (i64, i64) = db
        .query_row(
            "SELECT count(*), sum(CASE WHEN words > 0 THEN 1 ELSE 0 END) FROM trail_exchanges",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((total, human), (3, 1));

    // Exporting scope_v2 with the human exchange plus the Vapor: exchanges preserves every
    // call's tokens and fuel while words == 0 marks the Vapor: exchanges as non-human.
    let skey = parser::session_key("claude", sid);
    let t1 = 1_797_156_000_000_i64; // 2026-12-13T10:00:00Z
    let t2 = 1_797_156_300_000_i64; // 2026-12-13T10:05:00Z
    let t3 = 1_797_156_720_000_i64; // 2026-12-13T10:12:00Z
    let scope_v2 = json!({
        "schema": "vapor-trail.buildlog.scope.v2",
        "eventsSha256": "b".repeat(64),
        "events": [
            {"id": format!("{skey}:{t1}"), "provider": "claude", "sessionKey": skey, "startMs": t1, "endMs": t1 + 60_000},
            {"id": format!("{skey}:{t2}"), "provider": "claude", "sessionKey": skey, "startMs": t2, "endMs": t2 + 180_000},
            {"id": format!("{skey}:{t3}"), "provider": "claude", "sessionKey": skey, "startMs": t3, "endMs": t3 + 30_000}
        ]
    });
    let exported = scoped_export(&db, &scope_v2).unwrap();
    let receipts = exported["receipts"].as_array().unwrap();
    assert_eq!(receipts.len(), 3);
    assert_eq!(receipts[0]["inputTokens"], 1000);
    assert_eq!(receipts[1]["inputTokens"], 3000);
    assert_eq!(receipts[2]["inputTokens"], 300);
}
