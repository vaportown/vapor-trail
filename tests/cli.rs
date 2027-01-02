// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The `trail` command-line contract: output, exit status, atomic batches, and installation.

use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("trail-cli-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn indexed(&self) -> rusqlite::Connection {
        // Keep the WAL connection live while a second command sees test edits.
        // Windows must reserve those names with the same explicit owner.
        #[cfg(windows)]
        return vapor_trail::index::open_db(&self.db()).unwrap();
        #[cfg(unix)]
        rusqlite::Connection::open(self.db()).unwrap()
    }

    fn db(&self) -> String {
        #[cfg(unix)]
        let folder = self.0.clone();
        #[cfg(windows)]
        let folder = self.0.join("private");
        folder.join("trail.sqlite3").to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn trail(home: &Path, args: &[&str], stdin: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_trail"))
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("TRAIL_DB")
        .env_remove("GROK_HOME")
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

// Summary fixtures use Null when a command has no request. Sending the
// literal bytes "null" can race an early exit from list or chapters.
fn summary_stdin(body: &serde_json::Value) -> Vec<u8> {
    if body.is_null() {
        Vec::new()
    } else {
        serde_json::to_vec(body).unwrap()
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[test]
fn citation_names_the_package_version() {
    let version = include_str!("../CITATION.cff")
        .lines()
        .filter_map(|line| line.strip_prefix("version: "))
        .collect::<Vec<_>>();
    assert_eq!(version, [concat!("\"", env!("CARGO_PKG_VERSION"), "\"")]);
}

// spec[ref mission.fuel.stop]
// spec[verify fuel.price.basis]
#[test]
fn observed_mission_spend_never_settles_an_open_exchange() {
    use serde_json::{json, Value};
    let home = Scratch::new();
    let id = "0b5e7c1d-8f4a-4c2e-9a71-3d6f2b8e4c10";
    let path = home.0.join(format!("{id}.jsonl"));
    let row = |kind: &str, i: usize, message: Value| {
        json!({"type":kind, "sessionId":id, "uuid":format!("row-{i}"),
               "timestamp":format!("2026-10-01T12:00:0{i}.000Z"), "message":message})
        .to_string()
    };
    let prompt = row("user", 1, json!({"role":"user","content":"Check the example"}));
    let measured = row(
        "assistant",
        2,
        json!({"id":"m1","model":"claude-opus-5-5",
        "usage":{"input_tokens":1200,"output_tokens":450}, "stop_reason":"tool_use",
        "content":[{"type":"tool_use","name":"Read","input":{},"id":"t1"}]}),
    );
    fs::write(&path, format!("{prompt}\n{measured}\n")).unwrap();
    let manifest = json!({"started_at_secs":0, "sources":[{"harness":"claude","id":id,
        "path":vapor_trail::mission::resolve(&path)}]})
    .to_string();
    let db = home.db();
    let read = |live| {
        let mut args = vec!["--db", &db, "mission-receipt"];
        if live {
            args.push("--live");
        }
        let output = trail(&home.0, &args, manifest.as_bytes());
        assert!(output.status.success(), "{}", text(&output.stderr));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let incomplete = json!({"microfuel":null, "reason":"open_exchange"});
    assert_eq!(read(false), incomplete);
    let live = read(true);
    assert!(live.get("microfuel").is_none());
    let amount = live["observed_microfuel"].as_i64().unwrap();
    assert!(amount > 0);
    assert_eq!(live["basis"], vapor_trail::pricing::BASIS);
    assert_eq!(read(true), live);
    assert_eq!(read(false), incomplete);
    let tool = row(
        "user",
        3,
        json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}),
    );
    let done = row(
        "assistant",
        4,
        json!({"id":"m2","model":"claude-opus-5-5",
        "usage":{"input_tokens":1200,"output_tokens":450}, "stop_reason":"end_turn",
        "content":[{"type":"text","text":"Done"}]}),
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(format!("{tool}\n{done}\n").as_bytes())
        .unwrap();
    assert_eq!(read(true)["observed_microfuel"], amount * 2);
    assert_eq!(read(false), json!({"microfuel":amount*2,"basis":live["basis"]}));
}

// spec[verify trail.settle.final]
// spec[ref mission.fuel.stop]
#[test]
fn mission_readings_follow_revised_usage_even_when_the_file_looks_unchanged() {
    use serde_json::{json, Value};
    let home = Scratch::new();
    let id = "0b5e7c1d-8f4a-4c2e-9a71-3d6f2b8e4c10";
    let path = home.0.join(format!("{id}.jsonl"));
    let turn = |i: u32, units: u32| {
        let timestamp = format!("2026-10-01T12:00:0{i}.000Z");
        let prompt = json!({"type":"user","sessionId":id,"uuid":format!("p-{i}"),"timestamp":timestamp,
            "message":{"role":"user","content":"p".repeat(512)}});
        let answer = json!({"type":"assistant","sessionId":id,"uuid":format!("a-{i}"),"timestamp":timestamp,
            "message":{"id":format!("m-{i}"),"model":"claude-opus-5-5",
            "usage":{"input_tokens":1000*units,"output_tokens":100*units},"stop_reason":"end_turn",
            "content":[{"type":"text","text":"a".repeat(512)}]}});
        format!("{prompt}\n{answer}\n")
    };
    let manifest = json!({"started_at_secs":0,"sources":[{"harness":"claude","id":id,
        "path":vapor_trail::mission::resolve(&path)}]})
    .to_string();
    let db = home.db();
    let read = |live| {
        let mut args = vec!["--db", &db, "mission-receipt"];
        if live {
            args.push("--live");
        }
        let output = trail(&home.0, &args, manifest.as_bytes());
        assert!(output.status.success(), "{}", text(&output.stderr));
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        result[if live { "observed_microfuel" } else { "microfuel" }].as_i64().unwrap()
    };
    let original = turn(1, 1);
    let revised = turn(1, 2);
    assert_eq!(original.len(), revised.len());
    fs::write(&path, &original).unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let unit = read(true);
    assert!(unit > 0);
    fs::write(&path, revised).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    let corrected = (read(true), read(false));

    // Change the middle of the old prefix and append a second turn. Both
    // 256-byte cursor anchors from the first turn remain the same.
    fs::write(&path, turn(1, 3) + &turn(2, 1)).unwrap();
    let appended = (read(false), read(true));
    assert_eq!([corrected, appended], [(2 * unit, 2 * unit), (4 * unit, 4 * unit)]);
}

// spec[test session.timeline.not-stored]
#[test]
fn chapters_read_revised_turns_without_an_index() {
    use serde_json::{json, Value};
    let home = Scratch::new();
    let digest = |turn, revision, previous_revision, starts_chapter, text: &str| {
        json!({"turn":turn, "revision":revision, "previous_revision":previous_revision,
               "starts_chapter":starts_chapter, "turn_summary":text, "chapter_summary":format!("Chapter: {text}")})
    };
    let first = digest(1, 1, 0, true, "Found the missing attachment");
    let second = digest(2, 1, 1, false, "Restored the file");
    let third = digest(3, 1, 1, true, "Drafted the release announcement");
    let run = |rows: Vec<Value>, args: &[&str]| {
        let input = json!({"finished_turns":3,"digests":rows});
        let out = trail(&home.0, args, input.to_string().as_bytes());
        assert!(out.status.success(), "{}", text(&out.stderr));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let chapters = ["chapters"];
    let ordered = run(vec![first.clone(), second.clone(), third.clone()], &chapters);
    assert_eq!(ordered["chapters"].as_array().unwrap().len(), 2);
    assert_eq!(
        ordered["chapters"][0],
        json!({"first_turn":1,"last_turn":2,"summary":"Chapter: Restored the file"})
    );
    assert_eq!(ordered["latest_turn"]["turn"], 3);
    assert!(ordered["pending_from"].is_null());
    assert_eq!(
        ordered,
        run(vec![third.clone(), first.clone(), first.clone(), second.clone()], &chapters)
    );
    let expanded = run(vec![first.clone(), second.clone(), third.clone()], &["chapters", "--expand", "3"]);
    assert!(expanded["latest_turn"].is_null());
    assert_eq!(
        expanded["chapters"][1]["turns"],
        json!([{"turn":3,"summary":"Drafted the release announcement"}])
    );

    let revised = digest(1, 2, 0, true, "Located the missing attachment");
    let stale = run(vec![third.clone(), first.clone(), revised.clone(), second.clone()], &chapters);
    assert_eq!(stale["pending_from"], 2);
    assert_eq!(stale["latest_turn"]["turn"], 1);
    let repaired = run(vec![third, revised, digest(2, 2, 2, false, "Restored the file")], &chapters);
    assert_eq!(repaired["pending_from"], 3);
    assert_eq!(repaired["chapters"][0]["last_turn"], 2);
    let gap = run(vec![first, digest(3, 1, 1, true, "Out of order")], &chapters);
    assert_eq!(gap["pending_from"], 2);
    assert_eq!(fs::read_dir(&home.0).unwrap().count(), 0);
}

#[test]
fn invalid_chapter_input_cannot_emit_partial_text() {
    use serde_json::json;
    let home = Scratch::new();
    let row = json!({"turn":1,"revision":1,"previous_revision":0,"starts_chapter":true,
                     "turn_summary":"Private example","chapter_summary":"First"});
    let mut other = row.clone();
    other["turn_summary"] = json!("Different content");
    for input in [
        json!({"finished_turns":1,"digests":[&row,other]}),
        json!({"finished_turns":0,"digests":[&row]}),
        json!({"finished_turns":1,"digests":[{"Private example":true}]}),
    ] {
        let out = trail(&home.0, &["chapters"], input.to_string().as_bytes());
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert!(!text(&out.stderr).contains("Private example"));
    }
    let empty = br#"{"finished_turns":0,"digests":[]}"#;
    let out = trail(&home.0, &["chapters", "--expand", "8"], empty);
    assert_eq!(out.status.code(), Some(1));
    let out = trail(&home.0, &["chapters"], empty);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
        json!({"chapters":[],"latest_turn":null,"pending_from":null})
    );
}

#[test]
fn version_and_default_status() {
    let s = Scratch::new();
    let out = trail(&s.0, &["--version"], b"");
    assert_eq!(text(&out.stdout), format!("vapor-trail {}\n", env!("CARGO_PKG_VERSION")));
    let out = trail(&s.0, &[], b"");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).starts_with("Vapor Trail  ·  since "));
    assert!(s.0.join(".local/share/vapor-trail/trail.sqlite3").is_file());
}

#[test]
fn status_and_fuel_print_the_even_decimal_at_a_tie() {
    let s = Scratch::new();
    let db = s.db();
    assert!(trail(&s.0, &["--db", &db, "fuel"], b"").status.success());
    let conn = s.indexed();
    conn.execute_batch(
        "INSERT INTO sources(src,harness,active) VALUES ('s','antigravity',1);
         INSERT INTO exchanges(src,id,started,ended,status) VALUES ('s','e',1800000000,1800000001,'completed');
         INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method)
         VALUES ('s','e','c','gemini-4-carbon-medium',1800000000,0,0,0,4503599627370406,'step');",
    )
    .unwrap();
    for command in [&["fuel"][..], &["status", "--json", "--since", "2026-01-01"]] {
        let args = [&["--db", &db][..], command].concat();
        let out = trail(&s.0, &args, b"");
        assert!(out.status.success(), "{}", text(&out.stderr));
        let body = text(&out.stdout);
        assert!(body.contains(r#""priced_fuel": 9007199254740.812,"#), "{body}");
    }
}

#[test]
fn usage_errors_exit_2_and_failures_exit_1() {
    let s = Scratch::new();
    assert_eq!(trail(&s.0, &["--db", &s.db(), "forecast"], b"").status.code(), Some(2));
    assert_eq!(
        trail(
            &s.0,
            &[
                "--db",
                &s.db(),
                "meter",
                "--account",
                "a",
                "--provider",
                "x",
                "--bucket",
                "b",
                "--used",
                "1",
                "--reset",
                "2"
            ],
            b""
        )
        .status
        .code(),
        Some(2)
    );
    let absent = trail(&s.0, &["--db", &s.db(), "turn-fuel", "absent"], b"");
    assert_eq!(absent.status.code(), Some(1));
    assert_eq!(text(&absent.stderr), "trail: unknown exchange\n");
    let out = trail(&s.0, &["--db", &s.db(), "fuel", "--month", "2026-13"], b"");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stderr), "trail: unconverted data remains: 3\n");
    let out = trail(&s.0, &["--db", &s.db(), "show", "e_000000000000000000000000"], b"");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).starts_with("trail: "));
}

#[test]
fn meter_batch_is_atomic() {
    let s = Scratch::new();
    let good = r#"{"account":"P","provider":"openai","bucket":"weekly","used":10,"reset":2000,"at":1000,"plan":"pro"}"#;
    let bad = r#"{"account":"P","provider":"openai","bucket":"weekly","used":101,"reset":2000,"at":1001}"#;
    let out = trail(&s.0, &["--db", &s.db(), "meter-batch"], format!("[{good},{bad}]").as_bytes());
    assert_eq!(out.status.code(), Some(1));
    let out = trail(&s.0, &["--db", &s.db(), "accounts"], b"");
    assert_eq!(text(&out.stdout), "{\"meters\": []}\n");
    let out = trail(&s.0, &["--db", &s.db(), "meter-batch"], format!("[{good}]").as_bytes());
    assert_eq!(text(&out.stdout), "{\"recorded\": 1}\n");
    let out = trail(&s.0, &["--db", &s.db(), "accounts"], b"");
    assert!(text(&out.stdout).contains("\"observations\": 1"));
}

#[test]
fn approval_records_round_trip_through_the_command_line() {
    let s = Scratch::new();
    let rec = r#"{"type":"approval_updated","approval_id":"vapor-7-1/1","session_id":"vapor-7-1","provider":"claude","account_id":"claude:work","kind":"edit","summary":"src/main.rs","cwd":"/w","state":"escalated","rationale":"Off the work.","requested_at_secs":10,"decided_at_secs":12}"#;
    let out = trail(
        &s.0,
        &["--db", &s.db(), "record-approvals", "--include-text"],
        format!("[{rec},{rec}]").as_bytes(),
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "{\"recorded\": 1, \"unchanged\": 1}\n");
    let out = trail(&s.0, &["--db", &s.db(), "approvals", "--session", "vapor-7-1"], b"");
    let listed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(listed[0]["event"], "vapor.approval");
    assert_eq!(listed[0]["state"], "escalated");
    assert_eq!(listed[0]["summary"], "src/main.rs");
    let out = trail(&s.0, &["--db", &s.db(), "record-approvals"], b"[{\"state\":\"approved\"}]");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).starts_with("trail: "));
}

// spec[test trail.event.vapor-text]
#[test]
fn history_replays_only_requested_human_words_and_distinguishes_suppression_from_an_outage() {
    use serde_json::{json, Value};
    let home = Scratch::new();
    let sessions = home.0.join(".codex/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let file = sessions.join("rollout-history.jsonl");
    let source = |prompt: &str| {
        let rows = [
            ("session_meta", json!({"id":"sample-history"})),
            ("turn_context", json!({"turn_id":"turn","model":"sample-model"})),
            ("event_msg", json!({"type":"user_message","message":prompt})),
            (
                "response_item",
                json!({"type":"message","role":"assistant","phase":"final_answer","content":"Assistant content fixture"}),
            ),
            (
                "response_item",
                json!({"type":"function_call_output","call_id":"tool","output":"Tool content fixture"}),
            ),
        ];
        rows.iter()
            .enumerate()
            .map(|(i, (kind, payload))| {
                json!({"timestamp":format!("2026-10-01T12:00:0{i}.000Z"),"type":kind,"payload":payload}).to_string() + "\n"
            })
            .collect::<String>()
    };
    let first = source("Compare the nightly forecasts.");
    fs::write(&file, &first).unwrap();
    let sync = || {
        let out = trail(
            &home.0,
            &["--db", &home.db(), "sync", "--codex", file.to_str().unwrap(), "--project", "sample"],
            b"",
        );
        assert!(out.status.success(), "{}", text(&out.stderr));
    };
    sync();
    let list = trail(&home.0, &["--db", &home.db(), "list"], b"");
    let visible: Value = serde_json::from_slice(&list.stdout).unwrap();
    let exchange = &visible["exchanges"][0];
    let sid = exchange["session_id"].as_str().unwrap();
    let id = exchange["id"].as_str().unwrap();
    let absent = "e_000000000000000000000000";
    let run = |request: Value| {
        let out = trail(&home.0, &["--db", &home.db(), "history-documents"], request.to_string().as_bytes());
        assert!(out.status.success(), "{}", text(&out.stderr));
        let body = text(&out.stdout);
        for blocked in ["Assistant content fixture", "Tool content fixture", ".jsonl", "example.test"] {
            assert!(!body.contains(blocked));
        }
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let input = |expected: Option<&str>| {
        let message = json!({"session_id":sid,"exchange_id":id,"expected_revision":expected});
        let out = trail(&home.0, &["--db", &home.db(), "summary-input"], message.to_string().as_bytes());
        assert!(out.status.success(), "{}", text(&out.stderr));
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(!text(&out.stdout).contains("Tool content fixture"));
        result
    };
    let ready = input(None);
    assert_eq!(ready["action"], "ready");
    assert_eq!(ready["turn"], 1);
    assert!(ready["previous_exchange_id"].is_null());
    assert_eq!(
        ready["segments"],
        json!([{"prompt":"Compare the nightly forecasts.","final_reply":"Assistant content fixture"}])
    );
    let revision = ready["source_revision"].as_str().unwrap();
    assert_eq!(input(Some(revision)), json!({"action":"verified","revision":revision}));
    assert_eq!(input(Some(&"0".repeat(64)))["reason"], "revision_changed");
    let request = json!({"session_id":sid,"exchange_ids":[id,absent]});
    let docs = run(request.clone());
    assert_eq!(docs["session_id"], sid);
    assert_eq!(docs["harness"], "codex");
    assert_eq!(docs["project"], "sample");
    assert_eq!(docs["counts"], json!({"requested":2,"upsert":1,"suppress":1,"unavailable":0}));
    assert_eq!(docs["documents"][0]["action"], "upsert");
    assert_eq!(docs["documents"][0]["human_prompt"], "Compare the nightly forecasts.");
    assert!(docs["documents"][0]["started"].as_f64().is_some());
    assert_eq!(docs["documents"][1]["reason"], "absent_from_verified_source");
    let db = home.indexed();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM exchanges WHERE prompt IS NOT NULL OR final IS NOT NULL",
            [],
            |r| r.get::<_, usize>(0)
        )
        .unwrap(),
        0
    );
    db.execute("INSERT INTO sources(src,harness,sid,active) VALUES('other','codex','other',1)", [])
        .unwrap();
    db.execute(
        "INSERT INTO exchanges(src,id,started,ended,status) VALUES('other',?,1,1,'completed')",
        [absent],
    )
    .unwrap();
    assert_eq!(run(request.clone())["documents"][1]["reason"], "ambiguous_exchange");
    db.execute("UPDATE sources SET active=0 WHERE src='other'", []).unwrap();
    let wrong_path = run(json!({"session_id":sid,"source":sessions.join("wrong.jsonl"),"exchange_ids":[id]}));
    assert_eq!(wrong_path["documents"][0]["action"], "unavailable");

    let parked = home.0.join("temporarily-offline");
    fs::rename(&file, &parked).unwrap();
    assert_eq!(run(request.clone())["counts"]["unavailable"], 2);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&parked, &file).unwrap();
    #[cfg(windows)]
    fs::hard_link(&parked, &file).unwrap();
    assert_eq!(run(request.clone())["counts"]["unavailable"], 2);
    fs::remove_file(&file).unwrap();
    fs::rename(&parked, &file).unwrap();

    fs::write(&file, first.clone() + "{").unwrap();
    assert_eq!(run(request.clone())["counts"]["unavailable"], 2);
    fs::write(&file, first.replace("Assistant content fixture", "Subject: private example.test")).unwrap();
    assert_eq!(run(request.clone())["documents"][0]["reason"], "privacy_filter");
    // This change maintains the exchange's position and ID but makes the prompt private.
    fs::write(&file, source("Subject: private fixture from example.test")).unwrap();
    let blocked = run(request.clone());
    assert_eq!(blocked["documents"][0]["reason"], "privacy_filter");
    assert_eq!(blocked["documents"][1]["action"], "unavailable");
    sync();
    fs::rename(&file, &parked).unwrap();
    assert_eq!(input(Some(revision)), json!({"action":"suppress","reason":"privacy_filter"}));
    let indexed = run(request.clone());
    assert_eq!(indexed["documents"][0]["action"], "suppress");
    assert_eq!(indexed["documents"][1]["action"], "unavailable");

    let rejected = trail(
        &home.0,
        &["--db", &home.db(), "history-documents"],
        json!({"session_id":sid,"exchange_ids":[id,id]}).to_string().as_bytes(),
    );
    assert!(!rejected.status.success() && rejected.stdout.is_empty());
}

#[test]
fn show_finds_text_in_the_standard_roots() {
    let s = Scratch::new();
    let sessions = s.0.join(".codex/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let rows = [
        r#"{"timestamp": "2026-10-01T12:00:00.000Z", "type": "session_meta", "payload": {"id": "t"}}"#,
        r#"{"timestamp": "2026-10-01T12:00:00.000Z", "type": "turn_context", "payload": {"turn_id": "turn", "model": "gpt-6.2-sol"}}"#,
        r#"{"timestamp": "2026-10-01T12:00:01.000Z", "type": "event_msg", "payload": {"type": "user_message", "message": "Please test this feature"}}"#,
        r#"{"timestamp": "2026-10-01T12:00:03.000Z", "type": "token_usage_record", "payload": {"thread_id": "t", "turn_id": "turn", "root_turn_id": "turn", "response_id": "r", "model": "gpt-6.2-sol", "usage": {"input_tokens": 15, "cached_input_tokens": 4, "output_tokens": 7}}}"#,
        r#"{"timestamp": "2026-10-01T12:00:05.000Z", "type": "response_item", "payload": {"type": "message", "role": "assistant", "phase": "final_answer", "content": "Verified result."}}"#,
    ];
    fs::write(sessions.join("rollout-t.jsonl"), rows.join("\n") + "\n").unwrap();
    let out = trail(&s.0, &["--db", &s.db(), "sync"], b"");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let list = trail(&s.0, &["--db", &s.db(), "list"], b"");
    let id = text(&list.stdout).split("\"id\": \"").nth(1).unwrap()[..26].to_owned();
    let out = trail(&s.0, &["--db", &s.db(), "show", &id, "--include-text"], b"");
    let shown = text(&out.stdout);
    assert!(shown.contains("\"text_source\": \"on-demand\""), "{shown}");
    assert!(shown.contains("\"prompt\": \"Please test this feature\""), "{shown}");
}

#[test]
fn exchange_exports_require_opt_in_and_exclude_tool_payloads_and_mail() {
    use serde_json::{json, Value};

    let home = Scratch::new();
    let db = home.db();
    let source = home.0.join("sessions");
    fs::create_dir(&source).unwrap();
    for (session, cwd) in [("visible", "/project/postmail"), ("filtered", "/project/inbox")] {
        let rows = [
            ("session_meta", json!({"id":session,"cwd":cwd})),
            ("turn_context", json!({"turn_id":"turn","model":"gpt-6.2-sol"})),
            (
                "event_msg",
                json!({"type":"user_message","message":format!("Saved prompt {session}")}),
            ),
            ("response_item", json!({"type":"reasoning","text":"private reasoning"})),
            (
                "response_item",
                json!({"type":"function_call","call_id":"tool","name":"apply_patch","arguments":"private diff"}),
            ),
            (
                "response_item",
                json!({"type":"function_call_output","call_id":"tool","output":"excerpt and private output"}),
            ),
            (
                "response_item",
                json!({"type":"message","role":"assistant","phase":"final_answer","content":"Answer with excerpt"}),
            ),
        ];
        let mut file = fs::File::create(source.join(format!("rollout-{session}.jsonl"))).unwrap();
        for (i, (kind, payload)) in rows.into_iter().enumerate() {
            let time = format!("2026-12-01T00:00:0{i}Z");
            writeln!(file, "{}", json!({"type":kind,"timestamp":time,"payload":payload})).unwrap();
        }
    }

    let run = |args: &[&str]| {
        let output = trail(&home.0, &[&["--db", db.as_str()][..], args].concat(), b"");
        assert!(output.status.success(), "{}", text(&output.stderr));
        text(&output.stdout)
    };
    let root = source.to_str().unwrap();
    let export = ["export", "--format", "exchanges", "--include-text"];
    run(&["sync", "--codex", root]);
    let unsaved: Value = serde_json::from_str(&run(&export)).unwrap();
    assert_eq!(unsaved.get("prompt"), Some(&Value::Null));
    assert_eq!(unsaved.get("final"), Some(&Value::Null));

    run(&["sync", "--codex", root, "--rebuild", "--include-text"]);
    for (with_text, args) in [(false, &export[..3]), (true, &export[..])] {
        let body = run(args);
        for excluded in ["private diff", "private output", "private reasoning", "Saved prompt filtered"] {
            assert!(!body.contains(excluded), "unexpected {excluded}");
        }
        // Exactly one row is visible. The inbox exchange is absent even with text enabled.
        let row: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(row["tools"][0]["name"], "apply_patch");
        assert_eq!(row["tools"][0]["status"], "returned");
        if with_text {
            assert_eq!(row["prompt"], "Saved prompt visible");
            assert_eq!(row["final"], "Answer with excerpt");
        } else {
            assert!(!body.contains("Saved prompt") && !body.contains("excerpt"));
            assert!(row.get("prompt").is_none() && row.get("final").is_none());
            assert!(row["prompts"][0].get("text").is_none());
        }
    }
    let rejected = trail(&home.0, &["--db", &db, "export", "--format", "buildlog", "--include-text"], b"");
    assert_eq!(rejected.status.code(), Some(1));
    assert!(rejected.stdout.is_empty());
}

#[cfg(unix)]
#[test]
fn installs_exact_bytes_and_preserves_foreign_executable() {
    let s = Scratch::new();
    let binary = fs::read(env!("CARGO_BIN_EXE_trail")).unwrap();
    let sha: String = Sha256::digest(&binary).iter().map(|b| format!("{b:02x}")).collect();
    let prefix = s.0.join("prefix");
    let prefix_arg = prefix.to_string_lossy().into_owned();
    let out = trail(&s.0, &["install", "--sha256", "bad", "--prefix", &prefix_arg], b"");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stderr), "trail: release checksum mismatch\n");
    let out = trail(&s.0, &["install", "--sha256", &sha.to_uppercase(), "--prefix", &prefix_arg], b"");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let target = fs::canonicalize(&prefix).unwrap().join("bin/trail");
    assert_eq!(fs::read(&target).unwrap(), binary);
    assert!(text(&out.stdout).starts_with("vapor-trail "));
    // A prior 0.1 zipapp is replaced; another application's executable is not.
    fs::write(&target, b"#!/usr/bin/env python3\nPK...trail/cli.py...").unwrap();
    assert!(trail(&s.0, &["install", "--sha256", &sha, "--prefix", &prefix_arg], b"")
        .status
        .success());
    assert_eq!(fs::read(&target).unwrap(), binary);
    fs::write(&target, b"other executable").unwrap();
    let out = trail(&s.0, &["install", "--sha256", &sha, "--prefix", &prefix_arg], b"");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(fs::read(&target).unwrap(), b"other executable");
}

// First on PATH, so the installer never reaches a job of the person who runs these tests.
// `loaded` exists while the job is loaded, and each line of `states` is what one `print` finds
// before the job is idle. As launchd does, `bootout` answers at once and leaves the job loaded
// while a run ends. `late` is such a run, which started after the installer last looked.
#[cfg(target_os = "macos")]
const LAUNCHCTL: &str = r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
touch states
case "$1" in
print)
  [ -f loaded ] || exit 113
  state=$(head -n 1 states)
  sed -i '' 1d states
  [ "$state" != gone ] || { rm loaded; exit 113; }
  printf 'gui/0/job = {\n\tstate = %s\n\n\tdomain = {\n\t\tstate = not running\n\t}\n}\n' "${state:-not running}"
  exit
  ;;
bootstrap) [ ! -f refused ] && [ ! -f loaded ] && [ -f "$3" ] && touch loaded || exit 5 ;;
bootout)
  [ -f loaded ] || exit 3
  [ ! -s states ] || echo interrupted >>calls
  if [ -f late ]; then mv late states; else rm loaded; fi
  ;;
*) exit 64 ;;
esac
echo "$1" >>calls
"#;

#[cfg(target_os = "macos")]
#[test]
fn replacing_the_program_loads_its_scheduled_job_again() {
    use std::os::unix::fs::PermissionsExt;
    let s = Scratch::new();
    let tools = s.0.join("tools");
    fs::create_dir(&tools).unwrap();
    fs::write(tools.join("launchctl"), LAUNCHCTL).unwrap();
    fs::set_permissions(tools.join("launchctl"), fs::Permissions::from_mode(0o755)).unwrap();
    let binary = fs::read(env!("CARGO_BIN_EXE_trail")).unwrap();
    let sha: String = Sha256::digest(&binary).iter().map(|b| format!("{b:02x}")).collect();
    let earlier = [&binary[..], b"earlier release"].concat();
    let prefix = s.0.join("prefix");
    let run = |flags: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_trail"))
            .args(["install", "--sha256", &sha, "--prefix"])
            .arg(&prefix)
            .args(flags)
            .env("HOME", &s.0)
            .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
            .output()
            .unwrap();
        // The calls that changed the job.
        let calls = fs::read_to_string(tools.join("calls")).unwrap_or_default();
        let _ = fs::remove_file(tools.join("calls"));
        (out, calls.lines().map(str::to_owned).collect::<Vec<_>>())
    };
    let install = |flags: &[&str]| {
        let (out, calls) = run(flags);
        assert!(out.status.success(), "{}", text(&out.stderr));
        calls
    };
    let loaded = || tools.join("loaded").exists();
    let none: [&str; 0] = [];
    let background = &["--background"][..];
    assert_eq!(install(background), ["bootstrap"]);
    let program = fs::canonicalize(&prefix).unwrap().join("bin/trail");
    // The same program leaves the job as it is.
    assert_eq!(install(background), none);
    assert_eq!(install(&[]), none);
    // launchd holds a loaded job to the program it had. Let a run finish, then load it again.
    for flags in [background, &[]] {
        fs::write(&program, &earlier).unwrap();
        fs::write(tools.join("states"), "spawning\nrunning\nrunning\n").unwrap();
        assert_eq!(install(flags), ["bootout", "bootstrap"], "{flags:?}");
        assert_eq!(fs::read(&program).unwrap(), binary);
        // A run can start after the last look. Its job stays loaded until the run has ended.
        fs::write(&program, &earlier).unwrap();
        fs::write(tools.join("late"), "SIGTERMed\nSIGTERMed\ngone\n").unwrap();
        assert_eq!(install(flags), ["bootout", "bootstrap"], "{flags:?}");
        assert!(loaded());
    }
    // launchd can refuse to load it. The error says how to go on, because the schedule is off.
    fs::write(&program, &earlier).unwrap();
    fs::write(tools.join("refused"), "").unwrap();
    let (out, calls) = run(&[]);
    assert_eq!((out.status.code(), &calls[..]), (Some(1), &["bootout".to_owned()][..]));
    assert!(
        text(&out.stderr).contains("install again with --background"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(fs::read(&program).unwrap(), binary);
    fs::remove_file(tools.join("refused")).unwrap();
    assert_eq!(install(background), ["bootstrap"]);
    // A job with other arguments belongs to the person who changed it.
    let job = s.0.join("Library/LaunchAgents/town.vapor.trail.index.plist");
    let ours = fs::read_to_string(&job).unwrap();
    fs::write(&job, ours.replace("<string>sync</string>", "<string>status</string>")).unwrap();
    fs::write(&program, &earlier).unwrap();
    assert_eq!(install(&[]), none);
    // The installer loads no linked file, so it leaves that job loaded, too.
    let kept = s.0.join("kept.plist");
    fs::write(&kept, &ours).unwrap();
    fs::remove_file(&job).unwrap();
    std::os::unix::fs::symlink(&kept, &job).unwrap();
    fs::write(&program, &earlier).unwrap();
    assert_eq!(install(&[]), none);
    fs::write(&program, &earlier).unwrap();
    let (out, calls) = run(background);
    assert_eq!(text(&out.stderr), "trail: unexpected existing launch agent\n");
    assert_eq!(calls, none);
    assert!(loaded());
    // A job that was unloaded stays unloaded without --background.
    fs::remove_file(&job).unwrap();
    fs::write(&job, ours).unwrap();
    fs::remove_file(tools.join("loaded")).unwrap();
    fs::write(&program, &earlier).unwrap();
    assert_eq!(install(&[]), none);
}

#[cfg(target_os = "linux")]
#[test]
fn foreign_systemd_unit_is_preserved() {
    let s = Scratch::new();
    let binary = fs::read(env!("CARGO_BIN_EXE_trail")).unwrap();
    let sha: String = Sha256::digest(&binary).iter().map(|b| format!("{b:02x}")).collect();
    let units = s.0.join(".config/systemd/user");
    fs::create_dir_all(&units).unwrap();
    fs::write(units.join("town.vapor.trail.index.timer"), b"[Timer]\nforeign\n").unwrap();
    let prefix = s.0.join("prefix").to_string_lossy().into_owned();
    let out = trail(&s.0, &["install", "--sha256", &sha, "--prefix", &prefix, "--background"], b"");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stderr), "trail: existing user unit belongs to another application\n");
    assert_eq!(fs::read(units.join("town.vapor.trail.index.timer")).unwrap(), b"[Timer]\nforeign\n");
}

#[test]
fn estimate_reports_validation_only_when_requested() {
    let scratch = Scratch::new();
    let path = scratch.db();
    for validate in [false, true] {
        let mut args = vec!["--db", &path, "estimate", "--kind", "docs"];
        if validate {
            args.push("--validate-fuel");
        }
        let out = trail(&scratch.0, &args, b"");
        assert!(out.status.success(), "{}", text(&out.stderr));
        let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result.get("fuel_validation").is_some(), validate);
    }
}

// spec[test session.timeline.not-stored]
#[test]
fn indexed_chapters_verify_identity_before_showing_a_digest() {
    use rusqlite::params;
    use serde_json::{json, Value};

    let home = Scratch::new();
    let db_path = home.db();
    assert!(trail(&home.0, &["--db", &db_path, "list"], b"").status.success());
    let db = home.indexed();
    db.execute_batch(
        "INSERT INTO sources(src,harness,sid,kind,size,cursor,active,keep_text)
        VALUES('private path','codex','session','parent',10,10,1,1)",
    )
    .unwrap();
    let id = |n| format!("e_{n:024x}");
    for (n, native, status) in [
        (1, "a", "superseded"),
        (2, "a", "completed"),
        (3, "b", "interrupted"),
        (4, "c", "open"),
        (5, "d", "completed"),
    ] {
        db.execute(
            "INSERT INTO exchanges(src,id,native_turn,started,ended,status,prompt,final)
            VALUES('private path',?1,?2,?3,?3,?4,'private prompt','private final')",
            params![id(n), native, n, status],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO tools(src,exchange_id,tool_id,name,started,status)
        VALUES('private path',?,'one','private tool',2,'completed')",
        [id(2)],
    )
    .unwrap();
    db.execute(
        "INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method)
        VALUES('private path',?,'cid','private model',1,1,0,0,1,'receipt')",
        [id(1)],
    )
    .unwrap();
    let run = |extra: &[&str], input: &[u8]| {
        let mut args = vec!["--db", &db_path, "chapters", "--from-session", "session"];
        args.extend_from_slice(extra);
        trail(&home.0, &args, input)
    };
    let report = |extra: &[&str], input: &[u8]| {
        let out = run(extra, input);
        assert!(out.status.success(), "{}", text(&out.stderr));
        assert!(!text(&out.stdout).contains("private"));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let expanded = report(&["--expand", "1"], b"");
    assert_eq!(expanded["source"], "indexed_activity");
    assert_eq!(expanded["pending_from"], 3);
    assert!(expanded["latest_turn"].is_null());
    assert_eq!(
        expanded["chapters"][0]["turns"],
        json!([
            {"turn":1,"exchange_id":id(1),"summary":"Completed. Recorded 1 usage record and 1 tool action."},
            {"turn":2,"exchange_id":id(3),"summary":"Interrupted. Recorded 0 usage records and 0 tool actions."}
        ])
    );
    assert_eq!(report(&[], b"")["latest_turn"]["exchange_id"], id(3));
    let digest = json!({"turn":1,"exchange_id":id(1),"revision":1,"previous_revision":0,
        "starts_chapter":true,"turn_summary":"Synthetic summary","chapter_summary":"Synthetic chapter"});
    let input = |digest: &Value| json!({"finished_turns":1,"digests":[digest]}).to_string();
    let checked = report(&["--verify-digests"], input(&digest).as_bytes());
    assert_eq!(checked["source"], "supplied_digests");
    assert_eq!(
        checked["latest_turn"],
        json!({"turn":1,"exchange_id":id(1),"summary":"Synthetic summary"})
    );
    assert_eq!(checked["pending_from"], 2);
    let reject = |extra: &[&str], input: &[u8]| {
        let out = run(extra, input);
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
        assert!(out.stdout.is_empty());
        assert!(!text(&out.stderr).contains("Synthetic") && !text(&out.stderr).contains("private"));
    };
    for wrong in [id(2), id(3), id(4)] {
        let mut invalid = digest.clone();
        invalid["exchange_id"] = json!(wrong);
        reject(&["--verify-digests"], input(&invalid).as_bytes());
    }
    let mut absent = digest.clone();
    absent.as_object_mut().unwrap().remove("exchange_id");
    reject(&["--verify-digests"], input(&absent).as_bytes());
    for sql in [
        "UPDATE sources SET cursor=9",
        "UPDATE sources SET kind='worker'",
        "UPDATE exchanges SET blocked=1 WHERE started=5",
        "UPDATE exchanges SET id='private corrupt id' WHERE started=5",
        "INSERT INTO sources(src,harness,sid,kind,active) VALUES('b','codex','session','parent',1)",
        "INSERT INTO sources(src,harness,sid,kind,active) VALUES('b','codex','other','parent',1);
         INSERT INTO exchanges(src,id,started,ended,status) SELECT 'b',id,1,1,'completed' FROM exchanges LIMIT 1",
    ] {
        db.execute_batch(sql).unwrap();
        reject(&[], b"");
        db.execute_batch(
            "DELETE FROM exchanges WHERE src='b'; DELETE FROM sources WHERE src='b';
            UPDATE sources SET cursor=10,kind='parent'; UPDATE exchanges SET blocked=0;",
        )
        .unwrap();
        db.execute("UPDATE exchanges SET id=? WHERE started=5", [id(5)]).unwrap();
    }
}

#[test]
fn completion_uses_only_a_successful_native_turn_and_its_original_time() {
    use serde_json::{json, Value};
    let scratch = Scratch::new();
    let physical = scratch.0.join("storage");
    fs::create_dir(&physical).unwrap();
    let home = Scratch(scratch.0.join("home"));
    #[cfg(unix)]
    std::os::unix::fs::symlink(&physical, &home.0).unwrap();
    #[cfg(windows)]
    fs::create_dir(&home.0).unwrap();
    let sessions = home.0.join(".codex/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let path = sessions.join("rollout-progress.jsonl");
    let rows = [
        ("session_meta", json!({"id":"fixture"})),
        ("turn_context", json!({"turn_id":"first"})),
        ("event_msg", json!({"type":"user_message","message":"Private synthetic question"})),
        (
            "response_item",
            json!({"type":"message","role":"assistant","phase":"final_answer","content":"Tentative final"}),
        ),
        (
            "event_msg",
            json!({"type":"task_complete","turn_id":"first","last_agent_message":null}),
        ),
        ("event_msg", json!({"type":"task_complete","last_agent_message":"Private reply"})),
        ("turn_context", json!({"turn_id":"second"})),
        ("event_msg", json!({"type":"user_message","message":"Other synthetic question"})),
        ("event_msg", json!({"type":"task_complete","error":{"message":"stop"}})),
        ("event_msg", json!({"type":"task_complete","turn_id":"second"})),
        (
            "event_msg",
            json!({"type":"task_complete","turn_id":"unrelated","last_agent_message":"Other reply"}),
        ),
        ("event_msg", json!({"type":"turn_aborted","turn_id":"first"})),
    ];
    let encode = |n: usize| {
        rows[..n]
            .iter()
            .enumerate()
            .map(|(i, (kind, body))| json!({"timestamp": format!("2024-01-01T00:00:{i:02}.125Z"), "type":kind,"payload":body}).to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    };
    fs::write(&path, encode(4)).unwrap();
    let db = home.db();
    assert!(trail(&home.0, &["--db", &db, "sync", "--codex", path.to_str().unwrap()], b"")
        .status
        .success());
    let list: Value = serde_json::from_slice(&trail(&home.0, &["--db", &db, "list"], b"").stdout).unwrap();
    let sid = list["exchanges"][0]["session_id"].as_str().unwrap();
    let query = || trail(&home.0, &["--db", &db, "chapters", "--from-session", sid, "--completion-only"], b"");
    let current = || {
        let out = trail(
            &home.0,
            &["--db", &db, "chapters", "--from-session", sid, "--current-completion"],
            b"",
        );
        assert!(out.status.success(), "{}", text(&out.stderr));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let report = || {
        let out = query();
        assert!(out.status.success(), "{}", text(&out.stderr));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(report(), json!({"latest_completed":null}));
    use std::fs::OpenOptions;
    let mut prior_signature = None;
    for n in 5..=rows.len() {
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&encode(n).as_bytes()[encode(n - 1).len()..])
            .unwrap();
        if n == 5 {
            // Both physical files declare the same native identity and have identical content.
            let other = sessions.join("rollout-copy.jsonl");
            fs::copy(&path, &other).unwrap();
            let verify = |file: &std::path::Path| {
                let hash = format!(
                    "{:x}",
                    Sha256::digest(format!("codex:{}", file.canonicalize().unwrap().display()).as_bytes())
                );
                trail(
                    &home.0,
                    &[
                        "--db",
                        &db,
                        "chapters",
                        "--from-session",
                        sid,
                        "--current-completion",
                        "--source-key",
                        &hash[..24],
                    ],
                    b"",
                )
            };
            assert!(verify(&path).status.success());
            let wrong = verify(&other);
            assert!(!wrong.status.success() && wrong.stdout.is_empty());
            fs::remove_file(other).unwrap();
        }
        let tip = &current()["current_completed"];
        if n <= 6 {
            assert_eq!(tip["exchange_id"], list["exchanges"][0]["id"]);
            assert_eq!(tip["ended_at_ms"], 1704067204125_u64);
            assert_eq!(tip["source_revision"].as_str().unwrap().len(), 64);
            assert_eq!(current()["current_completed"], *tip);
            let signature = tip["source_revision"].as_str().unwrap().to_owned();
            assert_ne!(prior_signature.as_ref(), Some(&signature));
            prior_signature = Some(signature);
        } else {
            assert!(
                tip.is_null(),
                "a newer open, failed or aborted turn must mask the earlier success: {n}"
            );
        }
        assert_eq!(
            report(),
            json!({"latest_completed":{"exchange_id":list["exchanges"][0]["id"],"ended_at_ms":1704067204125_u64}})
        );
    }
    // A rewrite on the same inode that also grows fails the original cursor anchors.
    fs::write(
        &path,
        encode(rows.len()).replace("Private synthetic question", "Rewritten synthetic question"),
    )
    .unwrap();
    assert!(!query().status.success());
    fs::remove_file(&path).unwrap();
    assert!(!query().status.success());
}

#[test]
fn completion_withdraws_a_claude_or_antigravity_finish_when_the_same_exchange_fails() {
    use serde_json::{json, Value};
    for (flag, relative, prompt, success, failure) in [
        (
            "--claude",
            ".claude/projects/sample/native.jsonl",
            json!({"type":"user","sessionId":"fixture","uuid":"u","message":{"role":"user","content":"Synthetic request"},"timestamp":"2024-01-01T00:00:00Z"}),
            json!({"type":"assistant","sessionId":"fixture","uuid":"a","message":{"role":"assistant","id":"x","model":"test","stop_reason":"end_turn","content":[{"type":"text","text":"Synthetic reply"}]},"timestamp":"2024-01-01T00:00:01Z"}),
            json!({"type":"assistant","sessionId":"fixture","uuid":"b","isApiErrorMessage":true,"message":{"role":"assistant","model":"<synthetic>","stop_reason":"end_turn","content":[{"type":"text","text":"Synthetic failure"}]},"timestamp":"2024-01-01T00:00:02Z"}),
        ),
        (
            "--agy",
            ".gemini/antigravity-cli/brain/fixture/.system_generated/logs/transcript.jsonl",
            json!({"type":"USER_INPUT","source":"USER","step_index":0,"content":"<USER_REQUEST>Synthetic request</USER_REQUEST>","created_at":"2024-01-01T00:00:00Z"}),
            json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","is_final":true,"step_index":1,"content":"Synthetic reply","created_at":"2024-01-01T00:00:01Z"}),
            json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"FAILED","is_final":true,"step_index":2,"error":"Synthetic failure","created_at":"2024-01-01T00:00:02Z"}),
        ),
    ] {
        let home = Scratch::new();
        let path = home.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, format!("{prompt}\n{success}\n")).unwrap();
        let db = home.db();
        assert!(trail(&home.0, &["--db", &db, "sync", flag, path.to_str().unwrap()], b"")
            .status
            .success());
        let list: Value = serde_json::from_slice(&trail(&home.0, &["--db", &db, "list"], b"").stdout).unwrap();
        let sid = list["exchanges"][0]["session_id"].as_str().unwrap();
        let report = || {
            let output = trail(&home.0, &["--db", &db, "chapters", "--from-session", sid, "--completion-only"], b"");
            assert!(output.status.success(), "{flag}: {}", text(&output.stderr));
            serde_json::from_slice::<Value>(&output.stdout).unwrap()
        };
        assert_eq!(
            report(),
            json!({"latest_completed":{"exchange_id":list["exchanges"][0]["id"],"ended_at_ms":1704067201000_u64}}),
            "{flag}"
        );
        writeln!(std::fs::OpenOptions::new().append(true).open(&path).unwrap(), "{failure}").unwrap();
        assert_eq!(report(), json!({"latest_completed":null}), "{flag}");
    }
}

#[test]
fn summary_source_orders_a_native_turn_and_rechecks_its_revision() {
    use serde_json::{json, Value};
    let home = Scratch::new();
    let path = home.0.join("rollout-digest.jsonl");
    let build = |last: &str| {
        [
            ("session_meta", json!({"id":"digest-source"})),
            ("turn_context", json!({"turn_id":"one"})),
            ("event_msg", json!({"type":"user_message","message":"First part."})),
            ("event_msg", json!({"type":"user_message","message":"Second part."})),
            (
                "response_item",
                json!({"type":"message","role":"assistant","phase":"final_answer","content":"First answer."}),
            ),
            ("turn_context", json!({"turn_id":"two"})),
            ("event_msg", json!({"type":"user_message","message":"Next objective."})),
            (
                "response_item",
                json!({"type":"message","role":"assistant","phase":"final_answer","content":last}),
            ),
            ("turn_context", json!({"turn_id":"three"})),
            ("event_msg", json!({"type":"user_message","message":"Still open."})),
        ]
        .iter()
        .enumerate()
        .map(|(n, (kind, body))| json!({"timestamp":format!("2026-10-01T12:00:{n:02}Z"),"type":kind,"payload":body}).to_string() + "\n")
        .collect::<String>()
    };
    let sync = || {
        assert!(
            trail(&home.0, &["--db", &home.db(), "sync", "--codex", path.to_str().unwrap()], b"")
                .status
                .success()
        )
    };
    let read = |args: &[&str], body: Value| {
        let mut argv = vec!["--db".to_string(), home.db()];
        argv.extend(args.iter().map(ToString::to_string));
        let out = trail(&home.0, &argv.iter().map(String::as_str).collect::<Vec<_>>(), &summary_stdin(&body));
        assert!(out.status.success(), "{}", text(&out.stderr));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    fs::write(&path, build("Second answer.")).unwrap();
    sync();
    let list = read(&["list"], Value::Null);
    let sid = list["exchanges"][0]["session_id"].as_str().unwrap();
    let timeline = read(&["chapters", "--from-session", sid, "--expand", "1"], Value::Null);
    let turns = timeline["chapters"][0]["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2);
    let first = &turns[0]["exchange_id"];
    let second = &turns[1]["exchange_id"];
    let input = |id: &Value, rev: Option<&str>| {
        read(
            &["summary-input"],
            json!({"session_id":sid,"exchange_id":id,"source":path,"expected_revision":rev}),
        )
    };
    let first_result = input(first, None);
    let metadata = read(
        &["summary-input"],
        json!({"session_id":sid,"exchange_id":first,"source":path,"metadata_only":true}),
    );
    assert_eq!(metadata["source_revision"], first_result["source_revision"]);
    let member_ids = metadata["member_exchange_ids"].as_array().unwrap();
    assert_eq!(member_ids.len(), 2);
    assert_eq!(&member_ids[0], first);
    assert_eq!(first_result["member_exchange_ids"], metadata["member_exchange_ids"]);
    assert!(metadata.get("segments").is_none());
    assert!(!metadata.to_string().contains("First part."));
    assert_eq!(first_result["segments"].as_array().unwrap().len(), 2);
    assert_eq!(first_result["segments"][0]["prompt"], "First part.");
    assert_eq!(first_result["segments"][1]["final_reply"], "First answer.");
    let second_result = input(second, None);
    assert_eq!(second_result["previous_exchange_id"], *first);
    assert_eq!(second_result["turn"], 2);
    let old = second_result["source_revision"].as_str().unwrap();
    let refs = json!([{"exchange_id":first,"expected_revision":first_result["source_revision"]},
        {"exchange_id":second,"expected_revision":old}]);
    let prefix = |versions: &Value| read(&["summary-verify"], json!({"session_id":sid,"source":path,"revisions":versions}));
    assert_eq!(prefix(&refs), json!({"action":"verified","count":2}));
    let mut swapped = refs.clone();
    swapped.as_array_mut().unwrap().reverse();
    assert_eq!(prefix(&swapped)["action"], "unavailable");
    fs::write(&path, build("Another result.")).unwrap();
    assert_eq!(prefix(&refs)["action"], "unavailable");
    assert_eq!(input(second, Some(old))["action"], "unavailable");
    sync();
    assert_eq!(input(second, Some(old))["reason"], "revision_changed");
    assert_eq!(prefix(&refs), json!({"action":"unavailable","reason":"revision_changed"}));
    assert_eq!(prefix(&json!([refs[0]])), json!({"action":"verified","count":1}));
    assert_eq!(input(first, first_result["source_revision"].as_str())["action"], "verified");
    for (status, event) in [
        (
            "Interrupted",
            json!({"type":"turn_aborted","last_agent_message":"Interrupted after partial work."}),
        ),
        ("Failed", json!({"type":"task_complete","error":true})),
    ] {
        let raw = build("Another result.")
            .lines()
            .map(|line| {
                let mut record: Value = serde_json::from_str(line).unwrap();
                if record["payload"]["content"] == "Another result." {
                    record["type"] = json!("event_msg");
                    record["payload"] = event.clone();
                }
                record.to_string() + "\n"
            })
            .collect::<String>();
        let raw = raw
            + &json!({"timestamp":"2026-10-01T12:00:10Z","type":"event_msg",
            "payload":{"type":"task_complete","last_agent_message":"Recovered."}})
            .to_string()
            + "\n";
        fs::write(&path, &raw).unwrap();
        sync();
        assert_eq!(input(second, None), json!({"action":"unavailable","reason":"turn_not_completed"}));
        let ask = |metadata, terminal| {
            read(
                &["summary-input"],
                json!({"session_id":sid,"source":path,"exchange_id":second,"metadata_only":metadata,"terminal_status":terminal}),
            )
        };
        assert_eq!(ask(true, false)["reason"], "turn_not_completed");
        assert_eq!(ask(false, true)["reason"], "turn_not_completed");
        let witness = ask(true, true);
        assert_eq!(witness["action"], "terminal");
        assert_eq!(witness["status"], status);
        assert_eq!(witness["turn"], 2);
        assert_eq!(witness["previous_exchange_id"], *first);
        assert!(witness.get("segments").is_none());
        assert!(!witness.to_string().contains("Next objective."));
        assert!(!witness.to_string().contains("partial work"));
        let revision = witness["source_revision"].as_str().unwrap();
        assert_eq!(input(second, Some(revision))["reason"], "turn_not_completed");
        let timeline = read(&["chapters", "--from-session", sid, "--expand", "1"], Value::Null);
        let third = &timeline["chapters"][0]["turns"][2]["exchange_id"];
        let resumed = input(third, None);
        assert_eq!(resumed["previous_exchange_id"], *second);
        assert_eq!(resumed["segments"][0]["final_reply"], "Recovered.");
        let mixed = json!([refs[0],{"exchange_id":second,"expected_revision":revision},
            {"exchange_id":third,"expected_revision":resumed["source_revision"]}]);
        assert_eq!(prefix(&mixed), json!({"action":"verified","count":3}));
        assert_eq!(prefix(&json!([mixed[0], mixed[2]]))["action"], "unavailable");
        assert_eq!(prefix(&refs)["action"], "unavailable");
        fs::write(&path, raw.replace("Next objective.", "Next selection.")).unwrap();
        sync();
        assert_eq!(prefix(&mixed)["action"], "unavailable");
    }
}

// spec[verify fuel.price.catalog]
#[test]
fn price_references_are_sorted_provider_names_without_a_database() {
    let home = Scratch::new();
    let ask = |provider| {
        trail(
            &home.0,
            &["--db", "/unavailable-path/no-index", "price-references", "--provider", provider],
            b"",
        )
    };
    let out = ask("anthropic");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let names: Vec<String> = serde_json::from_slice(&out.stdout).unwrap();
    assert!(names.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(names.iter().any(|id| id == "claude-sonnet-4-6"));
    assert!(names.iter().all(|id| !id.starts_with("gemini-")));
    let grok: Vec<String> = serde_json::from_slice(&ask("xai").stdout).unwrap();
    assert!(grok.iter().any(|id| id == "grok-4.7"));
    assert!(grok.iter().all(|id| id.starts_with("grok-")));
    assert_eq!(ask("other").status.code(), Some(2));
}

// spec[verify fuel.price.basis]
// spec[verify fuel.price.unpriced]
#[test]
fn batch_receipts_match_individual_quotes_and_reject_partial_input() {
    use serde_json::{json, Value};
    let home = Scratch::new();
    let batch = |bytes: &[u8]| trail(&home.0, &["--db", "/unavailable-path/no-index", "helper-receipt", "--batch"], bytes);
    let single = |row: &Value| {
        let result = trail(&home.0, &["helper-receipt"], row.to_string().as_bytes());
        assert!(result.status.success());
        serde_json::from_slice::<Value>(&result.stdout).unwrap()
    };
    let input = json!({"provider":"anthropic","model":"claude-sonnet-4-6","input":1000,"cache_read":0,"cache_write":0,"output":100});
    let mut missing = input.clone();
    missing["model"] = json!("no-price");
    let mut empty = input.clone();
    empty["input"] = json!(0);
    empty["output"] = json!(0);
    let mut writes = input.clone();
    writes["cache_write"] = json!(23);
    writes["cache_write_1h"] = json!(20);
    let long = json!({"provider":"openai","model":"gpt-6.3-astra","input":300000,"cache_read":0,"cache_write":0,"output":0});
    let grok = json!({"provider":"xai","model":"grok-4.7","input":10,"cache_read":4,"cache_write":0,"output":3});
    let mut unknown = grok.clone();
    unknown["model"] = json!("grok-unlisted");
    let mut unpriced = grok.clone();
    unpriced["cache_write"] = json!(1);
    let rows = vec![input.clone(), missing, empty, writes, long, input.clone(), grok, unknown, unpriced];
    let out = batch(&serde_json::to_vec(&rows).unwrap());
    assert!(out.status.success(), "{}", text(&out.stderr));
    let got: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(got, rows.iter().map(single).collect::<Vec<_>>());
    assert_eq!(got[0], json!({"microfuel":450000,"basis":vapor_trail::pricing::BASIS}));
    assert_eq!(got[1], json!({"microfuel":null,"reason":"unpriced_call"}));
    assert_eq!(got[2], json!({"microfuel":null,"reason":"no_usage"}));
    assert_eq!(got[4], got[1]);
    assert_eq!(got[6]["microfuel"], 4000);
    assert_eq!(got[6]["basis"], got[0]["basis"]);
    assert_eq!(got[7], got[1]);
    assert_eq!(got[8], got[1]);
    let invalid = |bytes: &[u8]| {
        let out = batch(bytes);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert!(!text(&out.stderr).contains("private test"));
    };
    invalid(b"[]");
    invalid(br#"[["openai","gpt-5.4",1000,0,0,4,null]]"#);
    invalid(format!(r#"[{{"input":0,{}]"#, &input.to_string()[1..]).as_bytes());
    invalid(input.to_string().as_bytes());
    invalid(format!("[{input},").as_bytes());
    for (key, value) in [
        ("input", json!(4294967296_u64)),
        ("model", json!("private test")),
        ("cache_write_1h", json!(1)),
        ("extra", json!("private test")),
    ] {
        let mut bad = input.clone();
        bad[key] = value;
        invalid(json!([input, bad]).to_string().as_bytes());
    }
    let mut max = serde_json::to_vec(&vec![&input; 192]).unwrap();
    max.resize(65536, b' ');
    assert!(batch(&max).status.success());
    max.push(b' ');
    invalid(&max);
    invalid(&serde_json::to_vec(&vec![input; 193]).unwrap());
}

#[test]
fn helper_usage_uses_the_same_price_basis_without_opening_an_index() {
    use serde_json::{json, Value};
    let home = Scratch::new();
    let mut counts = json!({"provider":"anthropic","model":"claude-sonnet-4-6","input":1000,"cache_read":0,"cache_write":0,"output":100});
    let price = |report: &Value| {
        trail(
            &home.0,
            &["--db", "/unavailable-path/no-index", "helper-receipt"],
            report.to_string().as_bytes(),
        )
    };
    let actual = |report: &Value| {
        let result = price(report);
        assert!(result.status.success(), "{}", text(&result.stderr));
        serde_json::from_slice::<Value>(&result.stdout).unwrap()
    };
    assert_eq!(actual(&counts), json!({"microfuel":450000,"basis":vapor_trail::pricing::BASIS}));
    counts["model"] = json!("no-price");
    assert_eq!(actual(&counts), json!({"microfuel":null,"reason":"unpriced_call"}));
    counts["input"] = json!(true);
    assert!(!price(&counts).status.success());
}

#[cfg(unix)]
#[test]
fn rates_cache_overlay_and_refresh_prices_command() {
    use serde_json::{json, Value};
    let home = Scratch::new();
    let cache = home.0.join("cache/rates.json");
    let catalog = home.0.join("models-dev.json");
    fs::write(
        &catalog,
        serde_json::to_vec(&json!({
            "anthropic": {"models": {}},
            "google": {"models": {
                "gemini-5-krypton": {"cost": {"input": 4, "output": 20}, "modalities": {"output": ["text"]}}
            }},
            "openai": {"models": {
                "gpt-7-nova": {"cost": {"input": 10, "output": 50}, "modalities": {"output": ["text"]}}
            }},
            "xai": {"models": {
                "grok-fixture": {"cost": {"input": 1, "output": 3}, "modalities": {"output": ["text"]}}
            }}
        }))
        .unwrap(),
    )
    .unwrap();
    let url = format!("file://{}", catalog.display());

    let bin = env!("CARGO_BIN_EXE_trail");

    // Offline mode refuses refresh-prices cleanly.
    let offline = Command::new(bin)
        .env("HOME", &home.0)
        .env("VAPOR_TRAIL_RATES_CACHE", &cache)
        .env("VAPOR_TRAIL_MODELS_DEV_URL", &url)
        .env("VAPOR_TRAIL_OFFLINE", "1")
        .arg("refresh-prices")
        .output()
        .unwrap();
    assert_eq!(offline.status.code(), Some(1));
    assert!(!cache.exists());

    // refresh-prices fetches and writes the local rates cache atomically.
    let refreshed = Command::new(bin)
        .env("HOME", &home.0)
        .env("VAPOR_TRAIL_RATES_CACHE", &cache)
        .env("VAPOR_TRAIL_MODELS_DEV_URL", &url)
        .arg("refresh-prices")
        .output()
        .unwrap();
    assert!(refreshed.status.success(), "{}", text(&refreshed.stderr));
    let summary: Value = serde_json::from_slice(&refreshed.stdout).unwrap();
    assert_eq!(summary["models"], 3);
    assert!(cache.exists());
    let grok = Command::new(bin)
        .env("HOME", &home.0)
        .env("VAPOR_TRAIL_RATES_CACHE", &cache)
        .args(["price-references", "--provider", "xai"])
        .output()
        .unwrap();
    let models: Vec<String> = serde_json::from_slice(&grok.stdout).unwrap();
    assert!(models.iter().any(|id| id == "grok-fixture"));
    assert!(models.iter().any(|id| id == "grok-4.7"));

    let names = Command::new(bin)
        .env("HOME", &home.0)
        .env("VAPOR_TRAIL_RATES_CACHE", &cache)
        .args(["price-references", "--provider", "google"])
        .output()
        .unwrap();
    let ids: Vec<String> = serde_json::from_slice(&names.stdout).unwrap();
    assert!(ids.iter().any(|name| name == "gemini-5-krypton"));
    assert!(ids.iter().any(|name| name == "gemini-4-hydrogen"));

    // helper-receipt prices a model from the cache overlay (including Google effort-suffix stripping).
    let report = json!({"provider":"google","model":"gemini-5-krypton-high","input":1000,"cache_read":0,"cache_write":0,"output":100});
    let mut child = Command::new(bin)
        .env("HOME", &home.0)
        .env("VAPOR_TRAIL_RATES_CACHE", &cache)
        .arg("helper-receipt")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(report.to_string().as_bytes()).unwrap();
    let priced = child.wait_with_output().unwrap();
    assert!(priced.status.success(), "{}", text(&priced.stderr));
    let body: Value = serde_json::from_slice(&priced.stdout).unwrap();
    // 1000*4 + 100*20 = 6000 -> 600000 microfuel
    assert_eq!(body["microfuel"], 600000);
    let basis = body["basis"].as_str().unwrap();
    assert_ne!(basis, vapor_trail::pricing::BASIS);
    assert!((1..=128).contains(&basis.len()));

    // VAPOR_TRAIL_NO_CACHE=1 disables the cache overlay.
    let mut child = Command::new(bin)
        .env("HOME", &home.0)
        .env("VAPOR_TRAIL_RATES_CACHE", &cache)
        .env("VAPOR_TRAIL_NO_CACHE", "1")
        .arg("helper-receipt")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(report.to_string().as_bytes()).unwrap();
    let unpriced = child.wait_with_output().unwrap();
    assert!(unpriced.status.success(), "{}", text(&unpriced.stderr));
    let body: Value = serde_json::from_slice(&unpriced.stdout).unwrap();
    assert_eq!(body, json!({"microfuel": null, "reason": "unpriced_call"}));
}

// spec[verify fuel.price.quarantine+2]
#[cfg(unix)]
#[test]
fn refresh_prices_quarantines_corrupt_rates_and_keeps_last_valid_cache() {
    use serde_json::{json, Value};
    let home = Scratch::new();
    let cache = home.0.join("cache/rates.json");
    let quarantine = home.0.join("cache/rates.quarantined.json");
    let catalog = home.0.join("models-dev.json");
    let db = home.0.join("trail.sqlite3");
    let transcript = home.0.join("session.jsonl");
    fs::write(
        &transcript,
        concat!(
            r#"{"type":"user","sessionId":"s-q1","timestamp":"2026-12-13T12:00:00Z","message":{"role":"user","content":"Check prices"}}"#,
            "\n",
            r#"{"type":"assistant","sessionId":"s-q1","timestamp":"2026-12-13T12:00:02Z","message":{"id":"msg_q1","role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":100,"output_tokens":20}}}"#,
            "\n"
        ),
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_trail");
    let synced = Command::new(bin)
        .env("HOME", &home.0)
        .env("VAPOR_TRAIL_OFFLINE", "1")
        .arg("--db")
        .arg(&db)
        .args(["sync", "--claude"])
        .arg(&transcript)
        .output()
        .unwrap();
    assert!(synced.status.success(), "{}", text(&synced.stderr));

    // Seed an initial valid cache with claude-sonnet-4-6 and gemini-5-krypton.
    let write_catalog = |doc: Value| {
        fs::write(&catalog, serde_json::to_vec(&doc).unwrap()).unwrap();
    };
    write_catalog(json!({
        "anthropic": {"models": {
            "claude-sonnet-4-6": {"cost": {"input": 3, "cache_read": 0.3, "cache_write": 3.75, "output": 15}, "modalities": {"output": ["text"]}}
        }},
        "google": {"models": {
            "gemini-5-krypton": {"cost": {"input": 4, "output": 20}, "modalities": {"output": ["text"]}}
        }},
        "openai": {"models": {}}
    }));
    let url = format!("file://{}", catalog.display());
    let initial = Command::new(bin)
        .env("HOME", &home.0)
        .env("VAPOR_TRAIL_RATES_CACHE", &cache)
        .env("VAPOR_TRAIL_MODELS_DEV_URL", &url)
        .arg("--db")
        .arg(&db)
        .arg("refresh-prices")
        .output()
        .unwrap();
    assert!(initial.status.success(), "{}", text(&initial.stderr));
    let good_cache_bytes = fs::read(&cache).unwrap();

    let price_helper = |provider: &str, model: &str| -> Value {
        let report = json!({"provider": provider, "model": model, "input": 1000, "cache_read": 0, "cache_write": 0, "output": 100});
        let mut child = Command::new(bin)
            .env("HOME", &home.0)
            .env("VAPOR_TRAIL_RATES_CACHE", &cache)
            .arg("helper-receipt")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(report.to_string().as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", text(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    };

    // 1. A 100x spike on claude-sonnet-4-6 (plus a brand-new gpt-8-unreleased model) is quarantined.
    write_catalog(json!({
        "anthropic": {"models": {
            "claude-sonnet-4-6": {"cost": {"input": 300, "cache_read": 0.3, "cache_write": 3.75, "output": 15}, "modalities": {"output": ["text"]}}
        }},
        "google": {"models": {
            "gemini-5-krypton": {"cost": {"input": 4, "output": 20}, "modalities": {"output": ["text"]}}
        }},
        "openai": {"models": {
            "gpt-8-unreleased": {"cost": {"input": 5, "output": 25}, "modalities": {"output": ["text"]}}
        }}
    }));
    let quarantined = Command::new(bin)
        .env("HOME", &home.0)
        .env("VAPOR_TRAIL_RATES_CACHE", &cache)
        .env("VAPOR_TRAIL_MODELS_DEV_URL", &url)
        .arg("--db")
        .arg(&db)
        .arg("refresh-prices")
        .output()
        .unwrap();
    assert_eq!(quarantined.status.code(), Some(1));
    assert_eq!(fs::read(&cache).unwrap(), good_cache_bytes);
    let q_doc: Value = serde_json::from_slice(&fs::read(&quarantine).unwrap()).unwrap();
    assert!(q_doc["reason"].as_str().unwrap_or("").contains(">=100x rate spike"), "{q_doc}");
    // Last valid snapshot stays active; unknown newly released model stays unpriced.
    let receipt = price_helper("google", "gemini-5-krypton");
    assert_eq!(receipt["microfuel"], 600000);
    assert!(receipt["basis"].as_str().unwrap().contains("+sha256:"));
    assert_eq!(
        price_helper("openai", "gpt-8-unreleased"),
        json!({"microfuel": null, "reason": "unpriced_call"})
    );

    // 2. Zero or negative rate is quarantined.
    write_catalog(json!({
        "anthropic": {"models": {
            "claude-sonnet-4-6": {"cost": {"input": 0, "cache_read": 0.3, "cache_write": 3.75, "output": 15}, "modalities": {"output": ["text"]}}
        }},
        "google": {"models": {
            "gemini-5-krypton": {"cost": {"input": 4, "output": 20}, "modalities": {"output": ["text"]}}
        }},
        "openai": {"models": {}}
    }));
    let zero_run = Command::new(bin)
        .env("HOME", &home.0)
        .env("VAPOR_TRAIL_RATES_CACHE", &cache)
        .env("VAPOR_TRAIL_MODELS_DEV_URL", &url)
        .arg("--db")
        .arg(&db)
        .arg("refresh-prices")
        .output()
        .unwrap();
    assert_eq!(zero_run.status.code(), Some(1));
    assert_eq!(fs::read(&cache).unwrap(), good_cache_bytes);

    // 3. Removing claude-sonnet-4-6 while it is in recent use in db is quarantined.
    write_catalog(json!({
        "anthropic": {"models": {}},
        "google": {"models": {
            "gemini-5-krypton": {"cost": {"input": 4, "output": 20}, "modalities": {"output": ["text"]}}
        }},
        "openai": {"models": {
            "gpt-8-unreleased": {"cost": {"input": 5, "output": 25}, "modalities": {"output": ["text"]}}
        }}
    }));
    let removed_run = Command::new(bin)
        .env("HOME", &home.0)
        .env("VAPOR_TRAIL_RATES_CACHE", &cache)
        .env("VAPOR_TRAIL_MODELS_DEV_URL", &url)
        .arg("--db")
        .arg(&db)
        .arg("refresh-prices")
        .output()
        .unwrap();
    assert_eq!(removed_run.status.code(), Some(1));
    assert_eq!(fs::read(&cache).unwrap(), good_cache_bytes);
    let q_doc: Value = serde_json::from_slice(&fs::read(&quarantine).unwrap()).unwrap();
    assert!(
        q_doc["reason"]
            .as_str()
            .unwrap_or("")
            .contains("removed recent model anthropic/claude-sonnet-4-6"),
        "{q_doc}"
    );

    // 4. Once a valid catalog arrives, refresh-prices activates it, clears quarantine, and prices gpt-8-unreleased.
    write_catalog(json!({
        "anthropic": {"models": {
            "claude-sonnet-4-6": {"cost": {"input": 3, "cache_read": 0.3, "cache_write": 3.75, "output": 15}, "modalities": {"output": ["text"]}}
        }},
        "google": {"models": {
            "gemini-5-krypton": {"cost": {"input": 4, "output": 20}, "modalities": {"output": ["text"]}}
        }},
        "openai": {"models": {
            "gpt-8-unreleased": {"cost": {"input": 5, "output": 25}, "modalities": {"output": ["text"]}}
        }}
    }));
    let recovered = Command::new(bin)
        .env("HOME", &home.0)
        .env("VAPOR_TRAIL_RATES_CACHE", &cache)
        .env("VAPOR_TRAIL_MODELS_DEV_URL", &url)
        .arg("--db")
        .arg(&db)
        .arg("refresh-prices")
        .output()
        .unwrap();
    assert!(recovered.status.success(), "{}", text(&recovered.stderr));
    assert!(!quarantine.exists());
    // 1000*5 + 100*25 = 7500 -> 750000 microfuel
    let receipt = price_helper("openai", "gpt-8-unreleased");
    assert_eq!(receipt["microfuel"], 750000);
    assert!(receipt["basis"].as_str().unwrap().contains("+sha256:"));
}

#[path = "cli/summary_media.rs"]
mod summary_media;

/// A subagent's calls count toward the account of its parent's billing window, and only
/// spans in which every call has a payer measure fuel per meter point.
#[test]
fn quota_windows_bind_subagent_calls_through_the_parent_and_keep_unclaimed_spans_out() {
    use serde_json::Value;
    let s = Scratch::new();
    let acct = "a".repeat(64);
    let meters = format!(
        "[{{\"account\":\"{acct}\",\"provider\":\"openai\",\"bucket\":\"weekly\",\"used\":0,\"reset\":9000,\"at\":1000,\"plan\":\"pro\"}},\
          {{\"account\":\"{acct}\",\"provider\":\"openai\",\"bucket\":\"weekly\",\"used\":10,\"reset\":9004,\"at\":2000,\"plan\":\"pro\"}},\
          {{\"account\":\"{acct}\",\"provider\":\"openai\",\"bucket\":\"weekly\",\"used\":30,\"reset\":9001,\"at\":3000,\"plan\":\"pro\"}}]"
    );
    let out = trail(&s.0, &["--db", &s.db(), "meter-batch"], meters.as_bytes());
    assert!(out.status.success(), "{}", text(&out.stderr));
    let db = s.indexed();
    db.execute_batch(
        "INSERT INTO sources(src,harness,sid,session_key,parent,kind,active) VALUES
           ('p','codex','codex:parent','codex:parent',NULL,'parent',1),
           ('w','codex','codex:worker','codex:worker','codex:parent','worker',1),
           ('o','codex','codex:other','codex:other',NULL,'parent',1);
         INSERT INTO billing_windows VALUES('codex:parent','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',900,3100);
         INSERT INTO exchanges(src,id,started,ended,status) VALUES
           ('p','e_p',1100,2900,'ok'),('w','e_w',1100,1900,'ok'),('o','e_o',2100,2200,'ok');
         INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method) VALUES
           ('p','e_p','c1','gpt-4.1',1100,1000000,0,0,0,'receipt'),
           ('w','e_w','c2','gpt-4.1',1500,1000000,0,0,0,'receipt'),
           ('p','e_p','c3','gpt-4.1',2500,1000000,0,0,0,'receipt'),
           ('o','e_o','c4','gpt-4.1',2100,1000000,0,0,0,'receipt');",
    )
    .unwrap();
    let out = trail(&s.0, &["--db", &s.db(), "quota-windows"], b"");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let windows = report["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 1, "drifting resets stay one window");
    let w = &windows[0];
    assert_eq!((w["first_used"].as_f64(), w["last_used"].as_f64()), (Some(0.0), Some(30.0)));
    assert_eq!(w["calls"], 3, "the parent's two calls and the subagent's one");
    assert_eq!(w["unbound_calls"], 1, "the other session's call has no payer");
    let fuel = w["priced_fuel"].as_f64().unwrap();
    assert!(fuel > 0.0);
    // The second span holds the unclaimed call, so only the first span's 10 points
    // and its two calls count.
    assert_eq!(w["complete_spans"], 1);
    assert_eq!(w["complete_movement_pp"].as_f64(), Some(10.0));
    let complete = w["complete_priced_fuel"].as_f64().unwrap();
    assert!((complete * 3.0 - fuel * 2.0).abs() < 1e-6, "{complete} of {fuel}");
}

/// A fork is a separate process that may be signed in elsewhere, so only a subagent
/// inherits its parent's payer. `--since` returns whole windows, never the part of a
/// window after `since`.
#[test]
fn quota_windows_bind_only_subagents_through_the_parent_and_return_whole_windows() {
    use serde_json::Value;
    let s = Scratch::new();
    let acct = "a".repeat(64);
    let reading = |used: u32, at: u32| {
        format!("{{\"account\":\"{acct}\",\"provider\":\"openai\",\"bucket\":\"weekly\",\"used\":{used},\"reset\":9000,\"at\":{at},\"plan\":\"pro\"}}")
    };
    let meters = format!("[{},{},{}]", reading(0, 1000), reading(10, 2000), reading(30, 3000));
    let out = trail(&s.0, &["--db", &s.db(), "meter-batch"], meters.as_bytes());
    assert!(out.status.success(), "{}", text(&out.stderr));
    let db = s.indexed();
    db.execute_batch(
        "INSERT INTO sources(src,harness,sid,session_key,parent,kind,active) VALUES
           ('p','codex','codex:parent','codex:parent',NULL,'parent',1),
           ('f','codex','codex:fork','codex:fork','codex:parent','fork',1);
         INSERT INTO billing_windows VALUES('codex:parent','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',900,3100);
         INSERT INTO exchanges(src,id,started,ended,status) VALUES
           ('p','e_p',1100,2900,'ok'),('f','e_f',1500,1600,'ok');
         INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method) VALUES
           ('p','e_p','c1','gpt-4.1',1100,1000000,0,0,0,'receipt'),
           ('f','e_f','c2','gpt-4.1',1500,1000000,0,0,0,'receipt'),
           ('p','e_p','c3','gpt-4.1',2500,1000000,0,0,0,'receipt');",
    )
    .unwrap();
    let run = |args: &[&str]| -> Value {
        let db_path = s.db();
        let mut all = vec!["--db", db_path.as_str(), "quota-windows"];
        all.extend_from_slice(args);
        let out = trail(&s.0, &all, b"");
        assert!(out.status.success(), "{}", text(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let whole = run(&[]);
    let w = &whole["windows"][0];
    assert_eq!(w["calls"], 2, "the parent's two calls; the fork's call has no payer");
    assert_eq!(w["unbound_calls"], 1);
    let late = run(&["--since", "2500"]);
    assert_eq!(late["windows"], whole["windows"], "a window open at since comes back whole");
    assert_eq!(run(&["--since", "3001"])["windows"].as_array().unwrap().len(), 0);
}

/// A parent with a static payer and no billing window passes that payer to its subagent.
#[test]
fn quota_windows_bind_a_subagent_to_its_parents_static_payer() {
    use serde_json::Value;
    let s = Scratch::new();
    let acct = "a".repeat(64);
    let meters = format!(
        "[{{\"account\":\"{acct}\",\"provider\":\"openai\",\"bucket\":\"weekly\",\"used\":0,\"reset\":9000,\"at\":1000,\"plan\":\"pro\"}},\
          {{\"account\":\"{acct}\",\"provider\":\"openai\",\"bucket\":\"weekly\",\"used\":10,\"reset\":9000,\"at\":2000,\"plan\":\"pro\"}}]"
    );
    let out = trail(&s.0, &["--db", &s.db(), "meter-batch"], meters.as_bytes());
    assert!(out.status.success(), "{}", text(&out.stderr));
    let db = s.indexed();
    db.execute_batch(&format!(
        "INSERT INTO sources(src,harness,sid,session_key,parent,kind,account,active) VALUES
           ('p','codex','codex:parent','codex:parent',NULL,'parent','{acct}',1),
           ('w','codex','codex:worker','codex:worker','codex:parent','worker',NULL,1);
         INSERT INTO exchanges(src,id,started,ended,status) VALUES ('w','e_w',1500,1600,'ok');
         INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method) VALUES
           ('w','e_w','c1','gpt-4.1',1500,1000000,0,0,0,'receipt');"
    ))
    .unwrap();
    let out = trail(&s.0, &["--db", &s.db(), "quota-windows"], b"");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["windows"][0]["calls"], 1);
    assert_eq!(report["windows"][0]["unbound_calls"], 0);
}

#[test]
fn quota_reports_distinguish_payer_evidence_and_interval_edges() {
    use serde_json::{json, Value};
    let acct = "a".repeat(64);
    // Window totals include inherited calls and [start, end). Forecasts use direct
    // evidence only, (start, end], and an exact reset when validating a span.
    for (kind, offset, direct, drift, expected) in [
        ("worker", 500, true, 0, [3, 600, 0, 0, 3]),
        ("worker", 500, false, 0, [3, 600, 0, 30, 0]),
        ("fork", 500, false, 0, [0, 0, 3, 30, 0]),
        ("worker", 500, true, 1, [3, 600, 0, 0, 0]),
        ("worker", 0, true, 0, [3, 600, 0, 10, 2]),
        ("worker", 1000, true, 0, [2, 400, 0, 0, 3]),
    ] {
        let s = Scratch::new();
        let readings: Vec<_> = (1..=4)
            .map(|i| {
                json!({
                    "account":acct, "provider":"openai", "bucket":"weekly", "at":1000*i,
                    "reset":9000+i*drift, "plan":"pro", "used":10*i-10
                })
            })
            .collect();
        let out = trail(&s.0, &["--db", &s.db(), "meter-batch"], &serde_json::to_vec(&readings).unwrap());
        assert!(out.status.success(), "{}", text(&out.stderr));
        let db = s.indexed();
        db.execute(
            "INSERT INTO sources(src,harness,sid,session_key,parent,kind,active) VALUES
          ('p','codex','codex:parent','codex:parent',NULL,'parent',1),
          ('x','codex','codex:child','codex:child','codex:parent',?,1)",
            [kind],
        )
        .unwrap();
        db.execute("INSERT INTO billing_windows VALUES('codex:parent',?,900,4100)", [&acct])
            .unwrap();
        if direct {
            db.execute("INSERT INTO billing_windows VALUES('codex:child',?,900,4100)", [&acct])
                .unwrap();
        }
        db.execute(
            "INSERT INTO exchanges(src,id,started,ended,status) VALUES('x','e_x',1000,4050,'ok')",
            [],
        )
        .unwrap();
        for i in 1..=3 {
            db.execute(
                "INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method)
              VALUES('x','e_x',?,'gpt-4.1',?,1000000,0,0,0,'receipt')",
                rusqlite::params![format!("c{i}"), 1000 * i + offset],
            )
            .unwrap();
        }
        let read = |args: &[&str]| -> Value {
            let out = trail(&s.0, args, b"");
            assert!(out.status.success(), "{}", text(&out.stderr));
            serde_json::from_slice(&out.stdout).unwrap()
        };
        let window = &read(&["--db", &s.db(), "quota-windows"])["windows"][0];
        let forecast = &read(&[
            "--db",
            &s.db(),
            "forecast",
            "--account",
            &acct,
            "--as-of",
            "4001",
            "--model",
            "gpt-4.1",
        ])["buckets"][0];
        let actual = [
            &window["calls"],
            &window["priced_fuel"],
            &window["unbound_calls"],
            &forecast["unattributed_movement_pp"],
            &forecast["validation"]["spans"],
        ]
        .map(|n| n.as_f64().unwrap());
        assert_eq!(actual, expected.map(f64::from), "{kind} {offset} {direct} {drift}");
    }
}

// spec[verify fuel.price.basis]
#[cfg(unix)]
#[test]
fn only_selected_rate_changes_affect_helper_and_mixed_mission_receipts() {
    use serde_json::{json, Value};
    use vapor_trail::pricing::BASIS;
    let home = Scratch::new();
    let cache = home.0.join("rates.json");
    let db = home.db();
    let call = |name: &str, body: Value| -> Value {
        let mut child = Command::new(env!("CARGO_BIN_EXE_trail"))
            .env("HOME", &home.0)
            .env("VAPOR_TRAIL_RATES_CACHE", &cache)
            .env("VAPOR_TRAIL_OFFLINE", "1")
            .args(["--db", &db, name])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(body.to_string().as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", text(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let helper = |model: &str| {
        call(
            "helper-receipt",
            json!({"provider":"anthropic","model":model,
        "input":1000,"output":0,"cache_read":0,"cache_write":0}),
        )
    };
    let model = "claude-sonnet-5-5";
    let bundled = json!({"microfuel":200000, "basis":BASIS});
    assert_eq!(helper(model), bundled);
    let mut book = json!({"date":"2026-12-24","providers":{"anthropic":{(model):{"input":2.4,"output":10}}}});
    let write = |table: &Value| fs::write(&cache, table.to_string()).unwrap();
    write(&book);
    let forecast = helper(model);
    assert_eq!(forecast["microfuel"], 240000);
    assert_ne!(forecast["basis"], BASIS);
    let fallback = helper("claude-opus-5-5");
    assert_eq!(fallback["basis"], BASIS);
    book["providers"]["anthropic"][model] = json!({"output":10,"input":2.4});
    book["providers"]["anthropic"]["unrelated"] = json!({"input":1,"output":1});
    write(&book);
    assert_eq!(helper(model), forecast);
    book["providers"]["anthropic"][model]["input"] = json!(3);
    write(&book);
    let settled = helper(model);
    assert_eq!(settled["microfuel"], 300000);
    assert_ne!(settled["basis"], forecast["basis"]);
    assert!((1..=128).contains(&settled["basis"].as_str().unwrap().len()));

    let id = "0b5e7c1d-8f4a-4c2e-9a71-3d6f2b8e4c10";
    let path = home.0.join(format!("{id}.jsonl"));
    let mut transcript = String::new();
    for (i, name) in [model, "claude-opus-5-5", model].into_iter().enumerate() {
        for (n, kind, message) in [
            (2 * i, "user", json!({"role":"user","content":"Try"})),
            (
                2 * i + 1,
                "assistant",
                json!({"id":format!("m{i}"),"model":name,
              "usage":{"input_tokens":1000,"output_tokens":0},"stop_reason":"end_turn",
              "content":[{"type":"text","text":"Done"}]}),
            ),
        ] {
            transcript.push_str(
                &json!({"type":kind,"sessionId":id,"uuid":format!("row-{n}"),
               "timestamp":format!("2026-10-01T12:00:0{n}.000Z"),"message":message})
                .to_string(),
            );
            transcript.push('\n');
        }
    }
    fs::write(&path, transcript).unwrap();
    let mixed = call(
        "mission-receipt",
        json!({"started_at_secs":0, "sources":[{"harness":"claude","id":id,
        "path":vapor_trail::mission::resolve(&path)}]}),
    );
    assert_eq!(
        mixed,
        json!({"microfuel":600000 + fallback["microfuel"].as_i64().unwrap(),"basis":settled["basis"]})
    );
    book["date"] = json!("2026-12-12");
    write(&book);
    assert_eq!(helper(model), bundled);
    assert_ne!(helper("unrelated")["basis"], BASIS);
    fs::write(&cache, b"{").unwrap();
    assert_eq!(helper(model), bundled);
}

#[path = "cli/settled.rs"]
mod settled;

#[test]
fn a_library_caller_can_use_the_original_sync_arguments_and_provider_list() {
    use vapor_trail::index::{cmd_sync, SyncArgs, PROVIDERS};
    let names: [(&str, &str); 3] = PROVIDERS;
    assert_eq!(names.map(|p| p.0), ["codex", "claude", "antigravity"]);
    let data = SyncArgs {
        codex: vec![],
        claude: vec![],
        agy: vec![],
        rebuild: false,
        include_text: false,
        account: None,
        project: None,
    };
    let _call = |db: &rusqlite::Connection| cmd_sync(db, &data, &mut Vec::new());
}
