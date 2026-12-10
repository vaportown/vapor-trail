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
