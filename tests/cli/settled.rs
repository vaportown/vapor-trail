// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Replay synthetic transcripts through the summary and completion readers.

use super::{summary_stdin, text, trail, Scratch};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

struct Session {
    home: Scratch,
    path: PathBuf,
    sid: String,
}

fn request(text: &str) -> Value {
    json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","content":format!("<USER_REQUEST>{text}</USER_REQUEST>")})
}

fn answer(text: &str) -> Value {
    json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":text})
}

impl Session {
    fn new() -> Self {
        let home = Scratch::new();
        let path = home
            .0
            .join(".gemini/antigravity-cli/brain/fixture/.system_generated/logs/transcript.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        Self {
            home,
            path,
            sid: String::new(),
        }
    }

    fn read(&self, args: &[&str], body: Value) -> Value {
        let db = self.home.db();
        let mut command = vec!["--db", &db];
        command.extend_from_slice(args);
        let out = trail(&self.home.0, &command, &summary_stdin(&body));
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn write(&self, records: &[Value]) {
        let mut raw = String::new();
        for (i, mut row) in records.iter().cloned().enumerate() {
            let step = row["step_index"].as_u64().unwrap_or(i as u64);
            row["step_index"] = json!(step);
            row["created_at"] = json!(format!("2026-12-14T01:00:{step:02}Z"));
            raw.push_str(&row.to_string());
            raw.push('\n');
        }
        fs::write(&self.path, raw).unwrap();
    }

    fn index(&mut self, records: &[Value]) -> Value {
        self.index_source("--agy", records)
    }

    fn index_source(&mut self, flag: &str, records: &[Value]) -> Value {
        self.write(records);
        self.read(&["sync", flag, self.path.to_str().unwrap()], Value::Null);
        let list = self.read(&["list"], Value::Null);
        self.sid = list["exchanges"][0]["session_id"].as_str().unwrap().to_owned();
        list
    }

    fn chapters(&self, extra: &[&str]) -> Value {
        let mut args = vec!["chapters", "--from-session", &self.sid];
        args.extend_from_slice(extra);
        self.read(&args, Value::Null)
    }

    fn input(&self, id: &Value, status: bool) -> Value {
        self.read(
            &["summary-input"],
            json!({"session_id":self.sid,"exchange_id":id,"source":self.path,
                    "metadata_only":status,"terminal_status":status}),
        )
    }

    fn verify(&self, turns: &[Value]) -> Value {
        let revisions: Vec<_> = turns
            .iter()
            .map(|t| json!({"exchange_id":t["exchange_id"],"expected_revision":t["source_revision"]}))
            .collect();
        self.read(
            &["summary-verify"],
            json!({"session_id":self.sid,"source":self.path,"revisions":revisions}),
        )
    }
}

// spec[verify session.timeline.not-stored]
// spec[ref trail.settle.final]
#[test]
fn a_settled_answer_can_supply_a_summary_without_proving_mission_completion() {
    let mut s = Session::new();
    let mut rows = vec![request("Check both files."), answer("First file passed. Second file remains.")];
    let list = s.index(&rows);
    let first = &list["exchanges"][0]["id"];
    assert_eq!(list["exchanges"][0]["status"], "inferred");
    let selection = s.input(first, false);
    assert_eq!(selection["action"], "ready", "{selection}");
    assert_eq!(selection["status"], "Completed");
    assert_eq!(selection["segments"][0]["final_reply"], "First file passed. Second file remains.");
    assert_eq!(s.input(first, true)["source_revision"], selection["source_revision"]);
    assert_eq!(s.chapters(&[])["latest_turn"]["exchange_id"], *first);
    assert_eq!(s.chapters(&["--completion-only"]), json!({"latest_completed":null}));
    assert_eq!(s.chapters(&["--current-completion"]), json!({"current_completed":null}));
    assert_eq!(
        s.read(&["turn-fuel", first.as_str().unwrap()], Value::Null)["reason"],
        "unfinished_turn"
    );
    let retained: i64 = s
        .home
        .indexed()
        .query_row(
            "SELECT count(*) FROM exchanges WHERE prompt IS NOT NULL OR final IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(retained, 0);

    let mut completed = answer("Second file passed.");
    completed["is_final"] = true.into();
    rows.extend([request("Check the other file."), completed]);
    s.write(&rows);
    assert_eq!(s.input(first, false)["action"], "unavailable");
    s.index(&rows);
    let chapters = s.chapters(&["--expand", "1"]);
    let turns = &chapters["chapters"][0]["turns"];
    assert_eq!(turns.as_array().unwrap().len(), 2);
    let second = s.input(&turns[1]["exchange_id"], false);
    assert_eq!(second["turn"], 2);
    assert_eq!(second["previous_exchange_id"], *first);
    assert_eq!(second["segments"][0]["final_reply"], "Second file passed.");
    assert_eq!(
        s.verify(&[selection.clone(), second.clone()]),
        json!({"action":"verified","count":2})
    );
    rows[1] = answer("Revised first result.");
    s.index(&rows);
    assert_eq!(s.verify(&[selection, second])["action"], "unavailable");
}

// spec[verify trail.event.vapor-text]
#[test]
fn side_messages_supply_only_a_status_and_keep_later_requests_verifiable() {
    let mut s = Session::new();
    let mut rows = [
        request("Verify the release."),
        answer("Tests passed. The upload is waiting."),
        request("Vapor: [from peer] Are there conflicts?"),
        answer("No conflicts."),
        request("Vapor: Pull request demo/repo#7 merged."),
        answer("Merge confirmed."),
        request("Check the upload."),
        answer("The upload passed."),
    ];
    rows[7]["is_final"] = true.into();
    s.index(&rows);
    let chapters = s.chapters(&["--expand", "1"]);
    let turns = chapters["chapters"][0]["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 4);
    let receipts: Vec<_> = turns.iter().map(|turn| s.input(&turn["exchange_id"], true)).collect();
    for (i, receipt) in receipts.iter().enumerate() {
        assert_eq!(receipt["turn"], i + 1);
        assert_eq!(receipt["member_exchange_ids"], json!([turns[i]["exchange_id"]]));
        assert_eq!(receipt["source_revision"].as_str().unwrap().len(), 64);
        if i > 0 {
            assert_eq!(receipt["previous_exchange_id"], turns[i - 1]["exchange_id"]);
        }
    }
    assert_eq!(receipts[0]["action"], "ready");
    for i in [1, 2] {
        let notice = &receipts[i];
        assert_eq!(notice["action"], "terminal");
        assert_eq!(notice["status"], "Notice");
        assert!(notice.get("segments").is_none());
        assert!(!notice.to_string().contains("conflicts"));
        assert_eq!(s.input(&turns[i]["exchange_id"], false)["action"], "unavailable");
    }
    assert_eq!(receipts[3]["action"], "ready");
    assert_eq!(
        s.input(&turns[3]["exchange_id"], false)["source_revision"],
        receipts[3]["source_revision"]
    );
    assert_eq!(s.verify(&receipts), json!({"action":"verified","count":4}));
    rows[2] = request("Vapor: [from peer] Can you confirm?");
    s.index(&rows);
    assert_eq!(s.verify(&receipts)["action"], "unavailable");
    rows[2] = request("Vapor: example\nCheck this too.");
    s.index(&rows);
    let human = s.input(&turns[1]["exchange_id"], false);
    assert_eq!(human["segments"][0]["prompt"], "Vapor: example\nCheck this too.");
}

#[test]
fn claude_and_codex_distinguish_notices_from_requests_and_missing_text() {
    for flag in ["--claude", "--codex"] {
        let mut s = Session::new();
        s.path = s.home.0.join("rollout-notices.jsonl");
        for (prompt, action) in [
            ("Check status.", "ready"),
            ("/btw Vapor: Status from another session.", "terminal"),
            (
                "Continue the interrupted turn from the last confirmed result. Check completed work before repeating any action.",
                "unavailable",
            ),
        ] {
            let rows = if flag == "--claude" {
                vec![
                    json!({"type":"user","sessionId":"fixture","uuid":"u","message":{"role":"user","content":prompt},"timestamp":"2024-01-01T00:00:00Z"}),
                    json!({"type":"assistant","sessionId":"fixture","uuid":"a","message":{"role":"assistant","id":"x","model":"test","stop_reason":"end_turn","content":[{"type":"text","text":"Synthetic reply"}]},"timestamp":"2024-01-01T00:00:01Z"}),
                ]
            } else {
                vec![
                    json!({"type":"session_meta","payload":{"id":"fixture"},"timestamp":"2024-01-01T00:00:00Z"}),
                    json!({"type":"turn_context","payload":{"turn_id":"one"},"timestamp":"2024-01-01T00:00:01Z"}),
                    json!({"type":"event_msg","payload":{"type":"user_message","message":prompt},"timestamp":"2024-01-01T00:00:02Z"}),
                    json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":"Synthetic reply"},"timestamp":"2024-01-01T00:00:03Z"}),
                ]
            };
            let id = &s.index_source(flag, &rows)["exchanges"][0]["id"];
            let receipt = s.input(id, true);
            assert_eq!(receipt["action"], action, "{flag}: {receipt}");
            if action == "terminal" {
                assert_eq!(receipt["status"], "Notice");
                assert!(receipt.get("segments").is_none());
                assert_eq!(s.input(id, false)["action"], "unavailable");
            } else if action == "ready" {
                let selection = s.input(id, false);
                assert_eq!(selection["segments"][0]["prompt"], prompt);
                assert_eq!(selection["segments"][0]["final_reply"], "Synthetic reply");
            } else {
                continue;
            }
            assert_eq!(s.verify(&[receipt])["count"], 1);
        }
    }
}

#[test]
fn a_tool_after_prose_reopens_the_turn_until_the_last_answer() {
    let mut s = Session::new();
    let mut rows = vec![request("Check the build."), answer("Checking.")];
    let first = s.index(&rows)["exchanges"][0]["id"].clone();
    let original = s.input(&first, true);
    let mut tool = answer("Running tests.");
    tool["tool_calls"] = json!([{"id":"1","name":"test"}]);
    rows.push(tool);
    s.index(&rows);
    assert_eq!(s.input(&first, false)["reason"], "unfinished_turn");
    assert_eq!(s.verify(&[original])["action"], "unavailable");
    let mut superseded = rows.clone();
    superseded.extend([request("Check another build."), answer("Other build passed.")]);
    let second = s.index(&superseded)["exchanges"][0]["id"].clone();
    let interrupted = s.input(&first, true);
    assert_eq!(interrupted["status"], "Interrupted");
    assert!(interrupted.get("segments").is_none());
    assert_eq!(s.input(&first, false)["action"], "unavailable");
    let resumed = s.input(&second, false);
    assert_eq!(resumed["segments"][0]["final_reply"], "Other build passed.");
    assert_eq!(s.verify(&[interrupted, resumed])["count"], 2);
    rows.extend([
        answer("Build passed."),
        json!({"type":"CHECKPOINT","status":"DONE","source":"SYSTEM"}),
    ]);
    s.index(&rows);
    assert_eq!(s.input(&first, false)["segments"][0]["final_reply"], "Build passed.");
}

#[test]
fn repeated_notice_records_must_agree() {
    let mut s = Session::new();
    let mut notice = request("Vapor: Build finished.");
    notice["step_index"] = 0.into();
    let mut rows = [notice.clone(), notice, answer("Confirmed.")];
    let first = s.index(&rows)["exchanges"][0]["id"].clone();
    assert_eq!(s.input(&first, true)["status"], "Notice");
    for replacement in ["Vapor: Build started.", "Review the build."] {
        rows[1] = request(replacement);
        rows[1]["step_index"] = 0.into();
        s.index(&rows);
        assert_eq!(s.input(&first, true)["action"], "unavailable");
    }
}

#[test]
fn a_repeated_identifier_cannot_publish_an_earlier_hidden_request() {
    let mut s = Session::new();
    for earlier in [
        json!({"hidden":true}),
        json!({"truncated_fields":["content"]}),
        json!({"content":[{"type":"input_text","hidden":true,"text":"<USER_REQUEST>Private.</USER_REQUEST>"}]}),
        json!({}),
    ] {
        let mut initial = request("Private.");
        initial.as_object_mut().unwrap().extend(earlier.as_object().unwrap().clone());
        let mut replacement = request("Public.");
        replacement["step_index"] = 0.into();
        let first = s.index(&[initial, replacement, answer("Reply.")])["exchanges"][0]["id"].clone();
        for status in [false, true] {
            let result = s.input(&first, status);
            assert_eq!(result["action"], "unavailable", "{result}");
            assert!(result.get("segments").is_none());
        }
    }
}

#[test]
fn a_native_completion_without_a_reply_only_advances_a_proven_notice() {
    let mut s = Session::new();
    s.path = s.home.0.join("rollout-empty.jsonl");
    for (prompt, action) in [("Vapor: Build finished.", "terminal"), ("Check the build.", "unavailable")] {
        let rows = [
            json!({"type":"session_meta","payload":{"id":"fixture"},"timestamp":"2024-01-01T00:00:00Z"}),
            json!({"type":"turn_context","payload":{"turn_id":"one"},"timestamp":"2024-01-01T00:00:01Z"}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":prompt},"timestamp":"2024-01-01T00:00:02Z"}),
            json!({"type":"event_msg","payload":{"type":"task_complete"},"timestamp":"2024-01-01T00:00:03Z"}),
        ];
        let id = &s.index_source("--codex", &rows)["exchanges"][0]["id"];
        let receipt = s.input(id, true);
        assert_eq!(receipt["action"], action, "{receipt}");
        if action == "terminal" {
            assert_eq!(receipt["status"], "Notice");
            assert_eq!(s.verify(&[receipt])["count"], 1);
        }
    }
}

#[test]
fn an_explicit_failure_supersedes_the_answer_and_keeps_later_turns_verifiable() {
    let mut s = Session::new();
    let mut initial = answer("Checking.");
    initial["is_final"] = true.into();
    let mut failed = answer("Request failed.");
    failed["is_final"] = true.into();
    failed["status"] = "FAILED".into();
    failed["error"] = "Synthetic failure".into();
    let mut rows = vec![request("Verify."), initial, failed];
    let first = s.index(&rows)["exchanges"][0]["id"].clone();
    assert_eq!(s.input(&first, false)["action"], "unavailable");
    let receipt = s.input(&first, true);
    assert_eq!(receipt["action"], "terminal", "{receipt}");
    assert_eq!(receipt["status"], "Failed");
    assert!(receipt.get("segments").is_none());
    assert_eq!(s.verify(std::slice::from_ref(&receipt))["count"], 1);
    let mut next = answer("The retry passed.");
    next["is_final"] = true.into();
    rows.extend([request("Retry."), next]);
    let last = s.index(&rows)["exchanges"][0]["id"].clone();
    let retried = s.input(&last, false);
    assert_eq!(retried["segments"][0]["final_reply"], "The retry passed.");
    assert_eq!(s.verify(&[receipt, retried]), json!({"action":"verified","count":2}));
}

#[test]
fn partial_or_private_steps_cannot_supply_a_summary() {
    let mut s = Session::new();
    for field in [
        json!({"function_calls":[{"name":"test"}]}),
        json!({"content":[{"type":"text","text":"Working."},{"type":"tool_use"}]}),
        json!({"tool_calls":{}}),
        json!({"error":"failed"}),
        json!({"is_final":false}),
        json!({"phase":"analysis"}),
        json!({"truncated_fields":["content"]}),
        json!({"truncated_fields":["tool_calls"]}),
        json!({"thought":true}),
        json!({"status":"INTERRUPTED"}),
        json!({"status":"RUNNING"}),
    ] {
        let mut reply = answer("Working.");
        reply.as_object_mut().unwrap().extend(field.as_object().unwrap().clone());
        let first = s.index(&[request("Check."), reply])["exchanges"][0]["id"].clone();
        assert_eq!(s.input(&first, false)["action"], "unavailable", "{field}");
    }
    let mut clipped = request("Vapor: clipped");
    clipped["truncated_fields"] = json!(["content"]);
    let first = s.index(&[clipped, answer("Response.")])["exchanges"][0]["id"].clone();
    assert_eq!(s.input(&first, true)["action"], "unavailable");
    let mut hidden = request("Vapor: private");
    hidden["hidden"] = true.into();
    s.index(&[hidden, answer("Response.")]);
    assert_eq!(s.input(&first, true)["action"], "unavailable");
    let mut hidden = answer("Private response.");
    hidden["hidden"] = true.into();
    hidden["is_final"] = true.into();
    let next = s.index(&[request("Check."), hidden, request("Retry."), answer("Done.")])["exchanges"][0]["id"].clone();
    assert_eq!(s.input(&first, true)["status"], "Interrupted");
    assert_eq!(s.input(&next, false)["action"], "ready");
    for content in [
        json!([{"type":"input_text","hidden":true,"text":"<USER_REQUEST>Private.</USER_REQUEST>"}]),
        json!("<USER_REQUEST>Vapor: test</USER_REQUEST><USER_REQUEST>My question.</USER_REQUEST>"),
    ] {
        let mut ambiguous = request("Check.");
        ambiguous["content"] = content;
        s.index(&[ambiguous, answer("Response.")]);
        assert_eq!(s.input(&first, true)["action"], "unavailable");
    }
    let mut malformed = request("Vapor: clipped");
    malformed["content"] = json!("<USER_REQUEST>Vapor: partial");
    s.index(&[request("Check."), answer("Working."), malformed, answer("Unrelated.")]);
    assert_eq!(s.input(&first, true)["action"], "unavailable");
    for next in [
        json!({"type":"ERROR_MESSAGE","source":"SYSTEM","status":"DONE","error":"interrupted"}),
        json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"RUNNING"}),
        json!({"type":"GENERIC","source":"MODEL","status":"DONE"}),
    ] {
        s.index(&[request("Check."), answer("Working."), next]);
        assert_eq!(s.input(&first, false)["action"], "unavailable");
    }
}

fn claude_row(kind: &str, step: usize, message: Value) -> Value {
    json!({
        "type": kind,
        "sessionId": "claude-api-error-fixture",
        "uuid": format!("row-{step}"),
        "timestamp": format!("2026-12-28T00:00:{step:02}Z"),
        "message": message,
    })
}

fn claude_user(step: usize, text: &str) -> Value {
    claude_row("user", step, json!({"role": "user", "content": text}))
}

fn claude_reply(step: usize, text: &str, model: &str, stop_reason: Option<&str>) -> Value {
    let mut msg = json!({
        "id": format!("msg-{step}"),
        "role": "assistant",
        "model": model,
        "content": [{"type": "text", "text": text}],
    });
    if let Some(stop) = stop_reason {
        msg["stop_reason"] = json!(stop);
    }
    claude_row("assistant", step, msg)
}

#[test]
fn claude_api_errors_agree_across_index_chapters_completion_and_summary_input() {
    let assert_failed = |home: &Scratch, path: &PathBuf, id: &str, sid: &str, forbidden_final: &str, expect_null_final: bool| {
        let db = home.db();
        let read = |args: &[&str], body: Value| -> Value {
            let mut cmd = vec!["--db", &db];
            cmd.extend_from_slice(args);
            let out = trail(&home.0, &cmd, &summary_stdin(&body));
            assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
            serde_json::from_slice(&out.stdout).unwrap()
        };
        let list = read(&["list"], Value::Null);
        let entry = list["exchanges"].as_array().unwrap().iter().find(|e| e["id"] == id).unwrap();
        assert_eq!(entry["status"], "failed", "{entry}");
        let activity = read(&["chapters", "--from-session", sid], Value::Null);
        if activity["latest_turn"]["exchange_id"] == id {
            assert!(
                activity["latest_turn"]["summary"].as_str().unwrap().starts_with("Failed."),
                "{activity}"
            );
        }
        let current = read(&["chapters", "--from-session", sid, "--current-completion"], Value::Null);
        assert_ne!(current["current_completed"]["exchange_id"], id, "{current}");
        let comp_only = read(&["chapters", "--from-session", sid, "--completion-only"], Value::Null);
        assert_ne!(comp_only["latest_completed"]["exchange_id"], id, "{comp_only}");
        let meta = read(
            &["summary-input"],
            json!({"session_id": sid, "exchange_id": id, "source": path, "metadata_only": true, "terminal_status": true}),
        );
        assert_eq!(meta["action"], "terminal", "{meta}");
        assert_eq!(meta["status"], "Failed", "{meta}");
        assert!(meta.get("segments").is_none(), "{meta}");
        let ordinary = read(&["summary-input"], json!({"session_id": sid, "exchange_id": id, "source": path}));
        assert_eq!(ordinary["action"], "unavailable", "{ordinary}");
        assert_eq!(ordinary["reason"], "turn_not_completed", "{ordinary}");
        let shown = read(&["show", id, "--include-text"], Value::Null);
        assert_eq!(shown["status"], "failed", "{shown}");
        assert_ne!(shown["final"], forbidden_final, "{shown}");
        if expect_null_final {
            assert_eq!(shown["final"], Value::Null, "{shown}");
        }
    };

    // 1. All three Claude API failure signals (synthetic model, isApiErrorMessage, truthy error)
    //    across metadata-only sync, --include-text, and --rebuild.
    let error_variants = [
        ("synthetic+flag", {
            let mut r = claude_reply(1, "Synthetic failure", "<synthetic>", Some("end_turn"));
            r["isApiErrorMessage"] = json!(true);
            r
        }),
        ("flag-real-model", {
            let mut r = claude_reply(1, "Synthetic failure", "claude-sonnet-4-5", Some("end_turn"));
            r["isApiErrorMessage"] = json!(true);
            r
        }),
        ("error-field-end-turn", {
            let mut r = claude_reply(1, "Synthetic failure", "claude-sonnet-4-5", Some("end_turn"));
            r["error"] = json!("overloaded_error");
            r
        }),
        ("error-field-no-stop", {
            let mut r = claude_reply(1, "Synthetic failure", "claude-sonnet-4-5", None);
            r["error"] = json!({"code": 500});
            r
        }),
        (
            "synthetic-only",
            claude_reply(1, "Synthetic failure", "<synthetic>", Some("end_turn")),
        ),
        ("stop-sequence-error", {
            let mut r = claude_reply(
                1,
                "Synthetic failure\n```mermaid\ngraph LR\nA-->B\n```",
                "claude-sonnet-4-5",
                Some("stop_sequence"),
            );
            r["isApiErrorMessage"] = json!(true);
            r
        }),
    ];
    for (label, err_row) in error_variants {
        for include_text in [false, true] {
            let home = Scratch::new();
            let path = home.0.join(".claude/projects/sample/err.jsonl");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let rows = [claude_user(0, "Check fixture"), err_row.clone()];
            fs::write(&path, rows.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
            let db = home.db();
            let mut sync_args = vec!["--db", &db, "sync", "--claude", path.to_str().unwrap()];
            if include_text {
                sync_args.push("--include-text");
            }
            let out = trail(&home.0, &sync_args, &[]);
            assert!(out.status.success(), "{label}: {}", text(&out.stderr));
            let list: Value = serde_json::from_slice(&trail(&home.0, &["--db", &db, "list"], &[]).stdout).unwrap();
            let id = list["exchanges"][0]["id"].as_str().unwrap().to_owned();
            let sid = list["exchanges"][0]["session_id"].as_str().unwrap().to_owned();
            assert_failed(&home, &path, &id, &sid, "Synthetic failure", true);
            sync_args.push("--rebuild");
            let out = trail(&home.0, &sync_args, &[]);
            assert!(out.status.success(), "{label} rebuild: {}", text(&out.stderr));
            assert_failed(&home, &path, &id, &sid, "Synthetic failure", true);
        }
    }

    // 2. API error after an earlier completed reply in the same exchange (incremental [2, 3] and --rebuild),
    //    followed by a later successful turn ([2, 4]) and a falsy-error-fields control.
    {
        let home = Scratch::new();
        let path = home.0.join(".claude/projects/sample/after.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = home.db();
        let u1 = claude_user(0, "First turn");
        let a1 = claude_reply(1, "Done", "claude-sonnet-4-5", Some("end_turn"));
        let mut err = claude_reply(2, "Synthetic failure", "<synthetic>", Some("end_turn"));
        err["isApiErrorMessage"] = json!(true);
        let u2 = claude_user(3, "Try again");
        let mut a2 = claude_reply(4, "Recovered answer", "claude-sonnet-4-5", Some("end_turn"));
        a2["isApiErrorMessage"] = json!(false);
        a2["error"] = json!("");

        fs::write(&path, format!("{u1}\n{a1}\n")).unwrap();
        assert!(trail(&home.0, &["--db", &db, "sync", "--claude", path.to_str().unwrap()], &[])
            .status
            .success());
        fs::write(&path, format!("{u1}\n{a1}\n{err}\n")).unwrap();
        assert!(trail(&home.0, &["--db", &db, "sync", "--claude", path.to_str().unwrap()], &[])
            .status
            .success());
        let list: Value = serde_json::from_slice(&trail(&home.0, &["--db", &db, "list"], &[]).stdout).unwrap();
        let t1 = list["exchanges"][0]["id"].as_str().unwrap().to_owned();
        let sid = list["exchanges"][0]["session_id"].as_str().unwrap().to_owned();
        assert_failed(&home, &path, &t1, &sid, "Synthetic failure", false);

        fs::write(&path, format!("{u1}\n{a1}\n{err}\n{u2}\n{a2}\n")).unwrap();
        assert!(trail(&home.0, &["--db", &db, "sync", "--claude", path.to_str().unwrap()], &[])
            .status
            .success());
        let list2: Value = serde_json::from_slice(&trail(&home.0, &["--db", &db, "list"], &[]).stdout).unwrap();
        let t2 = list2["exchanges"][0]["id"].as_str().unwrap().to_owned();
        assert_eq!(list2["exchanges"][0]["status"], "completed");
        assert_failed(&home, &path, &t1, &sid, "Synthetic failure", false);
        let cur: Value = serde_json::from_slice(
            &trail(
                &home.0,
                &["--db", &db, "chapters", "--from-session", &sid, "--current-completion"],
                &[],
            )
            .stdout,
        )
        .unwrap();
        assert_eq!(cur["current_completed"]["exchange_id"], t2);
        let t2_input: Value = serde_json::from_slice(
            &trail(
                &home.0,
                &["--db", &db, "summary-input"],
                &summary_stdin(&json!({"session_id": sid, "exchange_id": t2, "source": path})),
            )
            .stdout,
        )
        .unwrap();
        assert_eq!(t2_input["action"], "ready");
        assert_eq!(t2_input["segments"][0]["final_reply"], "Recovered answer");
        let t1_meta: Value = serde_json::from_slice(
            &trail(
                &home.0,
                &["--db", &db, "summary-input"],
                &summary_stdin(
                    &json!({"session_id": sid, "exchange_id": t1, "source": path, "metadata_only": true, "terminal_status": true}),
                ),
            )
            .stdout,
        )
        .unwrap();
        let verified: Value = serde_json::from_slice(
            &trail(
                &home.0,
                &["--db", &db, "summary-verify"],
                &summary_stdin(&json!({
                    "session_id": sid,
                    "source": path,
                    "revisions": [
                        {"exchange_id": t1, "expected_revision": t1_meta["source_revision"]},
                        {"exchange_id": t2, "expected_revision": t2_input["source_revision"]}
                    ]
                })),
            )
            .stdout,
        )
        .unwrap();
        assert_eq!(verified, json!({"action": "verified", "count": 2}));

        // Rebuild preserves the exact same outcomes.
        assert!(trail(
            &home.0,
            &["--db", &db, "sync", "--claude", path.to_str().unwrap(), "--rebuild"],
            &[]
        )
        .status
        .success());
        assert_failed(&home, &path, &t1, &sid, "Synthetic failure", false);
    }

    // 3. Partial trailing error line resumes cleanly without recording error text.
    {
        let home = Scratch::new();
        let path = home.0.join(".claude/projects/sample/partial.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = home.db();
        let u1 = claude_user(0, "Partial turn");
        let mut err = claude_reply(1, "Synthetic failure", "<synthetic>", Some("end_turn"));
        err["isApiErrorMessage"] = json!(true);
        let err_line = format!("{err}\n");
        let cut = err_line.len() / 2;
        fs::write(&path, format!("{u1}\n{}", &err_line[..cut])).unwrap();
        assert!(trail(&home.0, &["--db", &db, "sync", "--claude", path.to_str().unwrap()], &[])
            .status
            .success());
        let list_mid: Value = serde_json::from_slice(&trail(&home.0, &["--db", &db, "list"], &[]).stdout).unwrap();
        assert_eq!(list_mid["exchanges"][0]["status"], "open");
        let id = list_mid["exchanges"][0]["id"].as_str().unwrap().to_owned();
        let sid = list_mid["exchanges"][0]["session_id"].as_str().unwrap().to_owned();
        fs::write(&path, format!("{u1}\n{err_line}")).unwrap();
        assert!(trail(&home.0, &["--db", &db, "sync", "--claude", path.to_str().unwrap()], &[])
            .status
            .success());
        assert_failed(&home, &path, &id, &sid, "Synthetic failure", true);
    }

    // 4. Worker error carrying a handback tool_use block fails rather than completing.
    {
        let home = Scratch::new();
        let path = home.0.join(".claude/projects/sample/s-fixture/subagents/agent-w1.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = home.db();
        let mut u = claude_user(0, "Worker step");
        u["isSidechain"] = json!(true);
        u["agentId"] = json!("w1");
        let mut err = claude_row(
            "assistant",
            1,
            json!({
                "id": "msg-w1",
                "role": "assistant",
                "model": "<synthetic>",
                "stop_reason": "tool_use",
                "content": [
                    {"type": "text", "text": "Synthetic worker failure"},
                    {"type": "tool_use", "id": "hb1", "name": "SubagentHandback", "input": {}}
                ]
            }),
        );
        err["isSidechain"] = json!(true);
        err["agentId"] = json!("w1");
        err["isApiErrorMessage"] = json!(true);
        fs::write(&path, format!("{u}\n{err}\n")).unwrap();
        assert!(trail(&home.0, &["--db", &db, "sync", "--claude", path.to_str().unwrap()], &[])
            .status
            .success());
        let list: Value = serde_json::from_slice(&trail(&home.0, &["--db", &db, "list"], &[]).stdout).unwrap();
        assert_eq!(list["exchanges"][0]["status"], "failed");
        let id = list["exchanges"][0]["id"].as_str().unwrap();
        let shown: Value = serde_json::from_slice(&trail(&home.0, &["--db", &db, "show", id, "--include-text"], &[]).stdout).unwrap();
        assert_eq!(shown["final"], Value::Null);
    }

    // 5. Same-turn recovery ([u, err, a]) completes cleanly without capturing error text or error media.
    {
        let home = Scratch::new();
        let path = home.0.join(".claude/projects/sample/recover-same.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = home.db();
        let u = claude_user(0, "Retry in place");
        let mut err = claude_reply(
            1,
            "Synthetic failure\n```mermaid\ngraph LR\nA-->B\n```",
            "claude-sonnet-4-5",
            Some("end_turn"),
        );
        err["isApiErrorMessage"] = json!(true);
        let a = claude_reply(2, "Recovered in place", "claude-sonnet-4-5", Some("end_turn"));
        fs::write(&path, format!("{u}\n{err}\n{a}\n")).unwrap();
        assert!(trail(&home.0, &["--db", &db, "sync", "--claude", path.to_str().unwrap()], &[])
            .status
            .success());
        let list: Value = serde_json::from_slice(&trail(&home.0, &["--db", &db, "list"], &[]).stdout).unwrap();
        let id = list["exchanges"][0]["id"].as_str().unwrap().to_owned();
        let sid = list["exchanges"][0]["session_id"].as_str().unwrap().to_owned();
        assert_eq!(list["exchanges"][0]["status"], "completed");
        let input: Value = serde_json::from_slice(
            &trail(
                &home.0,
                &["--db", &db, "summary-input"],
                &summary_stdin(&json!({"session_id": sid, "exchange_id": id, "source": path})),
            )
            .stdout,
        )
        .unwrap();
        assert_eq!(input["action"], "ready");
        assert_eq!(input["segments"][0]["final_reply"], "Recovered in place");
        assert!(input["segments"][0].get("attachments").is_none(), "{input}");
    }

    // 6. Worker API error sharing the prior handback's message ID marks the worker failed and clears handback state.
    {
        let home = Scratch::new();
        let path = home.0.join(".claude/projects/sample/s-fixture/subagents/agent-w2.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = home.db();
        let mut u = claude_user(0, "Worker step");
        u["isSidechain"] = json!(true);
        u["agentId"] = json!("w2");
        let mut ok_hb = claude_row(
            "assistant",
            1,
            json!({
                "id": "msg-same",
                "role": "assistant",
                "model": "claude-sonnet-4-5",
                "stop_reason": "tool_use",
                "content": [{"type": "tool_use", "id": "hb2", "name": "SubagentHandback", "input": {}}]
            }),
        );
        ok_hb["isSidechain"] = json!(true);
        ok_hb["agentId"] = json!("w2");
        let mut trailing_err = claude_row(
            "assistant",
            2,
            json!({
                "id": "msg-same",
                "role": "assistant",
                "model": "claude-sonnet-4-5",
                "stop_reason": "end_turn",
                "content": [{"type": "text", "text": "Synthetic failure"}]
            }),
        );
        trailing_err["isSidechain"] = json!(true);
        trailing_err["agentId"] = json!("w2");
        trailing_err["error"] = json!("rate_limit");
        fs::write(&path, format!("{u}\n{ok_hb}\n{trailing_err}\n")).unwrap();
        assert!(trail(&home.0, &["--db", &db, "sync", "--claude", path.to_str().unwrap()], &[])
            .status
            .success());
        let list: Value = serde_json::from_slice(&trail(&home.0, &["--db", &db, "list"], &[]).stdout).unwrap();
        assert_eq!(list["exchanges"][0]["status"], "failed");
        let conn = vapor_trail::index::open_db(&db).unwrap();
        let state_raw: String = conn.query_row("SELECT state FROM sources LIMIT 1", [], |r| r.get(0)).unwrap();
        let state: Value = serde_json::from_str(&state_raw).unwrap();
        assert!(state.get("handback").is_none(), "stale handback remained in state: {state}");
    }
}

#[test]
fn next_sync_refreshes_stale_revision_6_claude_api_error() {
    let home = Scratch::new();
    let path = home.0.join(".claude/projects/sample/upgrade.jsonl");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = home.db();
    let u = claude_user(0, "Retained prompt");
    let mut err = claude_reply(1, "Synthetic failure", "<synthetic>", Some("end_turn"));
    err["isApiErrorMessage"] = json!(true);
    fs::write(&path, format!("{u}\n{err}\n")).unwrap();

    // Seed with --include-text, then downgrade the stored cursor and exchange row to simulate
    // a revision-6 database written by Trail 0.6.23.
    assert!(trail(
        &home.0,
        &["--db", &db, "sync", "--claude", path.to_str().unwrap(), "--include-text"],
        &[]
    )
    .status
    .success());
    let conn = vapor_trail::index::open_db(&db).unwrap();
    let state_raw: String = conn.query_row("SELECT state FROM sources LIMIT 1", [], |r| r.get(0)).unwrap();
    let mut state: Value = serde_json::from_str(&state_raw).unwrap();
    state["parser_revision"] = json!(6);
    conn.execute("UPDATE sources SET state=?", [state.to_string()]).unwrap();
    conn.execute("UPDATE exchanges SET status='completed', final='Synthetic failure'", [])
        .unwrap();
    drop(conn);

    // Ordinary sync without --rebuild must replay because the stored revision is older,
    // preserve the opted-in prompt, clear "Synthetic failure", and mark the turn failed.
    let sync: Value =
        serde_json::from_slice(&trail(&home.0, &["--db", &db, "sync", "--claude", path.to_str().unwrap()], &[]).stdout).unwrap();
    assert_eq!(sync["indexed"], 1, "{sync}");
    let repeat: Value =
        serde_json::from_slice(&trail(&home.0, &["--db", &db, "sync", "--claude", path.to_str().unwrap()], &[]).stdout).unwrap();
    assert_eq!(repeat["unchanged"], 1, "{repeat}");
    assert_eq!(repeat["bytes_processed"], 0, "{repeat}");

    let list: Value = serde_json::from_slice(&trail(&home.0, &["--db", &db, "list"], &[]).stdout).unwrap();
    assert_eq!(list["exchanges"][0]["status"], "failed");
    let id = list["exchanges"][0]["id"].as_str().unwrap();
    let conn = vapor_trail::index::open_db(&db).unwrap();
    let (prompt, final_col, status): (Option<String>, Option<String>, String) = conn
        .query_row("SELECT prompt, final, status FROM exchanges WHERE id=?", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap();
    assert_eq!(prompt.as_deref(), Some("Retained prompt"));
    assert_eq!(final_col, None);
    assert_eq!(status, "failed");
    let updated_state: String = conn.query_row("SELECT state FROM sources LIMIT 1", [], |r| r.get(0)).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&updated_state).unwrap()["parser_revision"],
        json!(vapor_trail::index::PARSER_REVISION)
    );
}

mod codex {
    use super::*;
    use std::io::Write;

    fn row(second: u8, kind: &str, payload: Value) -> String {
        let record = json!({"timestamp":format!("2026-10-01T12:00:{second:02}Z"), "type":kind, "payload":payload});
        format!("{record}\n")
    }

    fn finish(at: u8, turn: &str, message: &str) -> String {
        row(
            at,
            "event_msg",
            json!({"type":"task_complete","turn_id":turn,"last_agent_message":message}),
        )
    }

    fn sync(s: &Session, extra: &[&str]) -> Value {
        let mut args = vec!["sync", "--codex", s.path.to_str().unwrap()];
        args.extend_from_slice(extra);
        s.read(&args, Value::Null)
    }

    fn append(s: &Session, bytes: &str) {
        fs::OpenOptions::new()
            .append(true)
            .open(&s.path)
            .unwrap()
            .write_all(bytes.as_bytes())
            .unwrap();
    }

    fn two_turns(first_tools: &[String]) -> (Session, Value, Value) {
        let home = Scratch::new();
        let path = home.0.join(".codex/sessions/rollout-two-turns.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut s = Session {
            home,
            path,
            sid: String::new(),
        };
        let rows = [
            row(0, "session_meta", json!({"id":"two-turns"})),
            row(1, "turn_context", json!({"turn_id":"first"})),
            row(2, "event_msg", json!({"type":"user_message","message":"Check one."})),
            first_tools.concat(),
            finish(3, "first", "One done."),
            row(4, "event_msg", json!({"type":"turn_started","turn_id":"second"})),
            row(5, "event_msg", json!({"type":"user_message","message":"Check two."})),
        ];
        fs::write(&s.path, rows.concat()).unwrap();
        assert_eq!(sync(&s, &[])["indexed"], 1);
        let list = s.read(&["list"], Value::Null);
        let newest = &list["exchanges"][0];
        s.sid = newest["session_id"].as_str().unwrap().to_owned();
        (s, list["exchanges"][1]["id"].clone(), newest["id"].clone())
    }

    // spec[verify session.timeline.not-stored]
    #[test]
    fn repeated_finish_after_a_split_record_leaves_the_new_turn_open() {
        let (s, first, second) = two_turns(&[]);
        let late = finish(3, "first", "One done.");
        let (prefix, rest) = late.split_at(late.len() / 2);
        append(&s, prefix);
        assert_eq!(sync(&s, &[])["bytes_processed"], 0);
        append(&s, rest);
        append(&s, &late);
        let result = sync(&s, &[]);
        assert_eq!(result["appended"], 1);
        assert_eq!(result["bytes_processed"], 2 * late.len());
        for extra in [&[][..], &["--rebuild"]] {
            sync(&s, extra);
            let list = s.read(&["list"], Value::Null);
            assert_eq!(list["exchanges"][0]["status"], "open");
            let shown = s.read(&["show", second.as_str().unwrap(), "--include-text"], Value::Null);
            assert_eq!(shown["prompt"], "Check two.");
            assert!(shown["final"].is_null());
            assert_eq!(s.chapters(&[])["pending_from"], 2);
            assert_eq!(s.chapters(&["--completion-only"])["latest_completed"]["exchange_id"], first);
            assert!(s.chapters(&["--current-completion"])["current_completed"].is_null());
            for metadata in [false, true] {
                assert_eq!(s.input(&second, metadata)["action"], "unavailable");
            }
            let saved: i64 = s
                .home
                .indexed()
                .query_row(
                    "SELECT count(*) FROM exchanges WHERE prompt IS NOT NULL OR final IS NOT NULL",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(saved, 0);
        }
    }

    // spec[ref summary.turn.automatic]
    #[test]
    fn late_activity_cannot_replace_a_completed_reply_or_its_time() {
        let (s, first, second) = two_turns(&[]);
        append(
            &s,
            &row(
                6,
                "event_msg",
                json!({"type":"turn_complete","turn_id":"second","last_agent_message":"Two done."}),
            ),
        );
        sync(&s, &[]);
        let complete = s.read(&["list"], Value::Null);
        let inputs = [s.input(&first, false), s.input(&second, false)];
        assert_eq!(inputs[1]["segments"][0]["final_reply"], "Two done.");
        for late in [
            row(7, "event_msg", json!({"type":"turn_aborted","turn_id":"first"})),
            row(
                8,
                "event_msg",
                json!({"type":"task_complete","turn_id":"unrelated","error":"failed"}),
            ),
            row(
                9,
                "response_item",
                json!({"type":"message","role":"assistant","phase":"final_answer","turn_id":"first","content":"One again."}),
            ),
            row(
                10,
                "response_item",
                json!({"type":"function_call","name":"check","call_id":"late","turn_id":"first"}),
            ),
            row(
                11,
                "event_msg",
                json!({"type":"turn_complete","turn_id":"first","last_agent_message":"Stale."}),
            ),
        ] {
            append(&s, &late);
            assert_eq!(sync(&s, &[])["bytes_processed"], late.len());
            let list = s.read(&["list"], Value::Null);
            assert_eq!(list["exchanges"][0]["status"], "completed", "{late}");
            assert_eq!(list, complete, "{late}");
        }
        for extra in [&[][..], &["--rebuild", "--include-text"]] {
            sync(&s, extra);
            let shown = s.read(&["show", second.as_str().unwrap(), "--include-text"], Value::Null);
            assert_eq!(shown["status"], "completed");
            assert_eq!(shown["final"], "Two done.");
            assert_eq!(shown["tools"], json!([]));
            assert_eq!(s.chapters(&[])["latest_turn"]["exchange_id"], second);
            assert_eq!(s.chapters(&["--current-completion"])["current_completed"]["exchange_id"], second);
            assert_eq!(s.chapters(&["--completion-only"])["latest_completed"]["exchange_id"], second);
            assert_eq!(s.input(&second, false), inputs[1]);
            assert_eq!(s.input(&second, true)["source_revision"], inputs[1]["source_revision"]);
            assert_eq!(s.verify(&inputs), json!({"action":"verified","count":2}));
        }
    }

    #[test]
    fn matching_and_legacy_events_still_apply_to_the_current_turn() {
        for id in [None, Some(Value::Null), Some(json!("")), Some(json!("second"))] {
            let (s, _, second) = two_turns(&[]);
            let mut finish = json!({"type":"task_complete","last_agent_message":"Two done."});
            let mut abort = json!({"type":"turn_aborted"});
            if let Some(id) = id {
                finish["turn_id"] = id.clone();
                abort["turn_id"] = id;
            }
            append(&s, &row(6, "event_msg", finish));
            sync(&s, &[]);
            assert_eq!(s.input(&second, false)["segments"][0]["final_reply"], "Two done.");
            assert_eq!(s.chapters(&["--current-completion"])["current_completed"]["exchange_id"], second);
            append(&s, &row(7, "event_msg", abort));
            sync(&s, &[]);
            assert_eq!(s.input(&second, true)["status"], "Interrupted");
            assert!(s.chapters(&["--current-completion"])["current_completed"].is_null());
        }
    }

    #[test]
    fn malformed_activity_cannot_finish_or_abort_a_turn() {
        let (s, _, second) = two_turns(&[]);
        append(&s, "[1, 2]\n");
        for id in [json!(false), json!(0), json!([]), json!({}), json!(true), json!(["second"])] {
            append(
                &s,
                &row(
                    6,
                    "event_msg",
                    json!({"type":"task_complete","turn_id":id,"last_agent_message":"Bad."}),
                ),
            );
            append(&s, &row(7, "event_msg", json!({"type":"turn_aborted","turn_id":id})));
        }
        sync(&s, &[]);
        assert_eq!(s.read(&["list"], Value::Null)["exchanges"][0]["status"], "open");
        assert!(s.chapters(&["--current-completion"])["current_completed"].is_null());
        append(&s, &finish(8, "second", "Recovered."));
        for extra in [&[][..], &["--rebuild"]] {
            sync(&s, extra);
            assert_eq!(s.input(&second, false)["segments"][0]["final_reply"], "Recovered.");
            assert_eq!(s.chapters(&["--current-completion"])["current_completed"]["exchange_id"], second);
        }
        // A corrupt line leaves the indexed outcome alone but prevents a trusted reread.
        append(&s, "{not json\n");
        assert_eq!(sync(&s, &[])["skipped_records"], 1);
        assert_eq!(s.read(&["list"], Value::Null)["exchanges"][0]["status"], "completed");
        assert_eq!(s.input(&second, false)["action"], "unavailable");
        assert_eq!(sync(&s, &[])["bytes_processed"], 0);
    }

    #[test]
    fn late_outputs_finish_only_the_tool_on_the_named_turn() {
        let tool = |at, kind: &str, turn: &str, call: &str| row(at, "response_item", json!({"type":kind,"turn_id":turn,"call_id":call}));
        let (s, first, second) = two_turns(&[tool(2, "function_call", "first", "a"), tool(3, "custom_tool_call", "first", "b")]);
        append(&s, &tool(6, "function_call", "second", "c"));
        append(&s, &finish(7, "second", "Two done."));
        sync(&s, &[]);
        let show = |id: &Value| s.read(&["show", id.as_str().unwrap()], Value::Null);
        let original = show(&second);
        assert_eq!(original["tools"][0]["status"], "open");
        for output in [
            tool(1, "function_call_output", "first", "a"),
            tool(8, "function_call_output", "wrong", "a"),
            tool(8, "function_call_output", "first", "c"),
            tool(9, "function_call_output", "first", "a"),
            tool(10, "custom_tool_call_output", "first", "b"),
            tool(11, "function_call_output", "first", "a"),
        ] {
            append(&s, &output);
        }
        for extra in [&[][..], &["--rebuild"]] {
            sync(&s, extra);
            let prior = show(&first);
            assert_eq!(prior["tools"][0]["status"], "returned");
            assert_eq!(prior["tools"][1]["status"], "returned");
            assert_eq!(prior["timing"]["summed_tool_ms"], 14_000);
            assert_eq!(show(&second), original);
        }
        append(&s, &tool(12, "function_call_output", "second", "c"));
        sync(&s, &[]);
        assert_eq!(show(&second)["tools"][0]["status"], "returned");
        assert_eq!(sync(&s, &[])["bytes_processed"], 0);
    }

    #[test]
    fn a_late_usage_record_still_belongs_to_the_original_turn() {
        let (s, first, second) = two_turns(&[]);
        let receipt = row(
            6,
            "token_usage_record",
            json!({
                "thread_id":"two-turns", "turn_id":"first", "response_id":"r1",
                "usage":{"input_tokens":20, "cached_input_tokens":5, "output_tokens":3}
            }),
        );
        append(&s, &receipt);
        sync(&s, &[]);
        let show = |id: &Value| s.read(&["show", id.as_str().unwrap()], Value::Null);
        assert_eq!(show(&first)["usage"][0]["output"], 3);
        assert_eq!(show(&second)["usage"], json!([]));
        assert_eq!(show(&second)["status"], "open");
    }

    // spec[ref trail.facts.recompute]
    #[test]
    fn revisions_six_and_seven_refresh_the_wrong_outcome_once() {
        for revision in [6, 7] {
            refresh_wrong_outcome(revision);
        }
    }

    fn refresh_wrong_outcome(revision: i64) {
        let (s, _, second) = two_turns(&[]);
        append(&s, &finish(6, "second", "Two done."));
        append(&s, &row(7, "event_msg", json!({"type":"turn_aborted","turn_id":"first"})));
        sync(&s, &["--include-text"]);
        let db = s.home.indexed();
        db.execute("UPDATE sources SET state=json_set(state,'$.parser_revision',?)", [revision])
            .unwrap();
        db.execute("UPDATE exchanges SET status='interrupted' WHERE id=?", [second.as_str().unwrap()])
            .unwrap();
        drop(db);

        assert_eq!(sync(&s, &[])["indexed"], 1, "revision {revision}");
        let db = s.home.indexed();
        let revision: i64 = db
            .query_row("SELECT json_extract(state,'$.parser_revision') FROM sources", [], |r| r.get(0))
            .unwrap();
        assert_eq!(revision, vapor_trail::index::PARSER_REVISION);
        let fixed: i64 = db
            .query_row(
                "SELECT count(*) FROM exchanges WHERE id=? AND status='completed' AND prompt='Check two.' AND final='Two done.'",
                [second.as_str().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fixed, 1);
        drop(db);
        let repeat = sync(&s, &[]);
        assert_eq!(repeat["unchanged"], 1);
        assert_eq!(repeat["bytes_processed"], 0);
    }
}
