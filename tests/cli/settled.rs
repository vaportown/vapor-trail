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
