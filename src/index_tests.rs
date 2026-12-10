// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Cases from the Trail 0.1 suite that patched module constants, which the
//! differential harness cannot replay in a separate process.

use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("trail-unit-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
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
