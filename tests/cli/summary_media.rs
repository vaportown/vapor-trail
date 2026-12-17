// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Synthetic transcripts only. Exercise the same pipes a local reader uses.

use super::{text, trail, Scratch};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::fs;

const IMAGE: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

struct Fixture {
    home: Scratch,
    selection: Value,
}

impl Fixture {
    fn new() -> Self {
        Self {
            home: Scratch::new(),
            selection: Value::Null,
        }
    }

    fn read(&self, command: &str, request: &Value) -> Value {
        let out = trail(&self.home.0, &["--db", &self.home.db(), command], &super::summary_stdin(request));
        assert!(out.status.success(), "{}", text(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn index(&mut self, flag: &str, name: &str, records: &[Value]) {
        let source = self.home.0.join(name);
        fs::write(&source, records.iter().map(|r| r.to_string() + "\n").collect::<String>()).unwrap();
        let out = trail(
            &self.home.0,
            &["--db", &self.home.db(), "sync", "--rebuild", flag, source.to_str().unwrap()],
            b"",
        );
        assert!(out.status.success(), "{}", text(&out.stderr));
        let first = &self.read("list", &Value::Null)["exchanges"][0];
        self.selection = json!({"session_id":first["session_id"],"exchange_id":first["id"],"source":source});
    }

    fn codex(&mut self, extra: Vec<Value>) {
        let mut rows = vec![
            json!({"type":"session_meta","payload":{"id":"example"}}),
            json!({"type":"turn_context","payload":{"turn_id":"one"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","id":"prompt","message":"Show"}}),
        ];
        rows.extend(extra);
        for (i, row) in rows.iter_mut().enumerate() {
            row["timestamp"] = json!(format!("2026-12-16T01:{:02}:{:02}Z", i / 60, i % 60));
        }
        self.index("--codex", "rollout-test.jsonl", &rows)
    }

    fn followups(&mut self, count: usize, last: &str) {
        // The fixture supplies the first user message in this native turn.
        let mut rows: Vec<_> = (1..count)
            .map(|n| {
                json!({"type":"event_msg","payload":{"type":"user_message","id":format!("follow-{n}"),
                "message":if n + 1 == count { last } else { "Another detail" }}})
            })
            .collect();
        rows.extend([
            reply(json!("Final detail.")),
            json!({"type":"turn_context","payload":{"turn_id":"two"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","id":"two-prompt","message":"Confirm"}}),
            reply(json!("Completed.")),
        ]);
        self.codex(rows);
    }

    fn select_pair(&mut self) -> Value {
        let sid = self.selection["session_id"].as_str().unwrap();
        let list = trail(
            &self.home.0,
            &["--db", &self.home.db(), "chapters", "--from-session", sid, "--expand", "1"],
            b"",
        );
        assert!(list.status.success(), "{}", text(&list.stderr));
        let chapters: Value = serde_json::from_slice(&list.stdout).unwrap();
        let turns = &chapters["chapters"][0]["turns"];
        assert_eq!(turns.as_array().unwrap().len(), 2);
        self.selection["exchange_id"] = turns[0]["exchange_id"].clone();
        turns[1]["exchange_id"].clone()
    }

    fn input(&self) -> Value {
        self.read("summary-input", &self.selection)
    }

    fn body(&self, revision: &Value, id: &Value) -> Value {
        let mut selection = self.selection.clone();
        selection["attachment_id"] = id.clone();
        selection["expected_revision"] = revision.clone();
        self.read("summary-attachment", &selection)
    }
}

fn reply(content: Value) -> Value {
    json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":content}})
}

#[test]
fn long_reply_preserves_the_question_and_binds_the_last_byte() {
    let mut f = Fixture::new();
    for size in [40 * 1024, 64 * 1024 - 4] {
        let answer = "x".repeat(size - 6) + "Ready?";
        f.codex(vec![reply(json!(answer))]);
        let ready = f.input();
        assert_eq!(ready["action"], "ready");
        assert_eq!(ready["segments"], json!([{"prompt":"Show","final_reply":answer}]));
        let mut selection = f.selection.clone();
        selection["expected_revision"] = ready["source_revision"].clone();
        f.codex(vec![reply(json!("x".repeat(size - 6) + "Ready."))]);
        assert_eq!(f.read("summary-input", &selection)["reason"], "revision_changed");
    }
    f.codex(vec![reply(json!("x".repeat(64 * 1024 - 3)))]);
    assert_eq!(f.input(), json!({"action":"unavailable","reason":"turn_too_large"}));
}

// spec[verify summary.media.extract]
#[test]
fn codex_placeholder_keeps_generated_image_and_final_media_separate() {
    let mut f = Fixture::new();
    let rows = |video: &str| {
        vec![
            json!({"type":"response_item","payload":{"type":"image_generation_call","status":"completed","result":IMAGE}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[
            {"type":"image","image_url":format!("data:image/png;base64,{IMAGE}"),"alt":"old preview"}]}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"x","output":[
            {"type":"image","image_url":format!("data:image/png;base64,{IMAGE}"),"alt":"tool details"}]}}),
            reply(json!([
                {"type":"output_text","text":"Unable to render here."},
                {"type":"output_video","video_url":format!("data:video/mp4;base64,{video}"),"caption":"Flow over time"},
                {"type":"output_text","text":"```mermaid\ngraph LR\nA-->B\n```"},
                {"type":"image","image_url":"file:///never-read","alt":"private file"},
                {"type":"image","image_url":"https://example.invalid/image.png","alt":"do not fetch"}
            ])),
            json!({"type":"event_msg","payload":{"type":"turn_complete","turn_id":"one","last_agent_message":"Unable to render here."}}),
        ]
    };
    let video = STANDARD.encode(b"synthetic video");
    f.codex(rows(&video));
    let ready = f.input();
    let refs = &ready["segments"][0]["attachments"];
    assert_eq!(refs.as_array().unwrap().len(), 3);
    assert_eq!(refs[0]["kind"], "image");
    assert_eq!(refs[1]["kind"], "video");
    assert_eq!(refs[1]["label"], "Flow over time");
    assert_eq!(refs[2]["kind"], "diagram");
    for private in [IMAGE, &video, "old preview", "tool details", "private file", "do not fetch"] {
        assert!(!ready.to_string().contains(private));
    }
    let revision = &ready["source_revision"];
    let mut metadata = f.selection.clone();
    metadata["metadata_only"] = json!(true);
    let meta = f.read("summary-input", &metadata);
    assert_eq!(&meta["source_revision"], revision);
    assert!(meta.get("segments").is_none());
    assert!(!meta.to_string().contains("Flow over time"));
    for (i, (mime, payload)) in [
        ("image/png", IMAGE.to_owned()),
        ("video/mp4", video),
        ("text/vnd.mermaid", STANDARD.encode("graph LR\nA-->B\n")),
    ]
    .into_iter()
    .enumerate()
    {
        let reference = &refs[i];
        let body = f.body(revision, &reference["id"]);
        assert_eq!(
            body,
            json!({"action":"ready","id":reference["id"],"kind":reference["kind"],"source_revision":revision,
            "media_type":mime,"base64":payload})
        );
    }
    assert_eq!(f.body(revision, &json!("0".repeat(64)))["reason"], "attachment_unavailable");
    let prefix = json!({"session_id":f.selection["session_id"],"source":f.selection["source"],
        "revisions":[{"exchange_id":f.selection["exchange_id"],"expected_revision":revision}]});
    assert_eq!(f.read("summary-verify", &prefix), json!({"action":"verified","count":1}));
    f.codex(rows(&STANDARD.encode(b"synthetic edit!")));
    assert_eq!(f.read("summary-verify", &prefix)["reason"], "revision_changed");
    assert_eq!(
        f.body(revision, &refs[0]["id"]),
        json!({"action":"unavailable","reason":"revision_changed"})
    );
    let db = rusqlite::Connection::open(f.home.db()).unwrap();
    let stored: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='reply_media')
           OR EXISTS(SELECT 1 FROM exchanges WHERE prompt IS NOT NULL OR final IS NOT NULL)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!stored);
    fs::remove_file(f.selection["source"].as_str().unwrap()).unwrap();
    assert_eq!(f.body(revision, &refs[0]["id"])["action"], "unavailable");
}

#[test]
fn media_only_replies_do_not_require_invented_text() {
    let part = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":IMAGE},"alt":"One pixel"});
    for (flag, records) in [
        (
            "--claude",
            vec![
                json!({"type":"user","sessionId":"fixture","uuid":"u","message":{"role":"user","content":"Show"},"timestamp":"2024-01-01T00:00:00Z"}),
                json!({"type":"assistant","sessionId":"fixture","uuid":"a","message":{"role":"assistant","id":"x","model":"test","stop_reason":"end_turn","content":[part]},"timestamp":"2024-01-01T00:00:01Z"}),
            ],
        ),
        (
            "--agy",
            vec![
                json!({"type":"USER_INPUT","source":"USER","step_index":0,"content":"<USER_REQUEST>Show</USER_REQUEST>","created_at":"2024-01-01T00:00:00Z"}),
                json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","is_final":true,"step_index":1,"content":[part],"created_at":"2024-01-01T00:00:01Z"}),
            ],
        ),
        ("--codex", vec![reply(json!([part]))]),
    ] {
        let mut f = Fixture::new();
        if flag == "--codex" {
            f.codex(records)
        } else {
            f.index(flag, "transcript.jsonl", &records)
        }
        let ready = f.input();
        assert_eq!(ready["action"], "ready", "{flag} {ready}");
        let segment = &ready["segments"][0];
        assert_eq!(segment["final_reply"], "");
        let image = &segment["attachments"][0];
        assert_eq!(image["label"], "One pixel");
        assert_eq!(f.body(&ready["source_revision"], &image["id"])["base64"], IMAGE);
    }
}

#[test]
fn aborts_stale_turns_and_invalid_data_do_not_expose_attachments() {
    let mut f = Fixture::new();
    let image = json!({"type":"output_image","image_url":format!("data:image/png;base64,{IMAGE}")});
    f.codex(vec![
        reply(json!([image])),
        json!({"type":"event_msg","payload":{"type":"turn_aborted"}}),
    ]);
    assert_eq!(f.input()["reason"], "turn_not_completed");
    let mut status = f.selection.clone();
    status["metadata_only"] = json!(true);
    status["terminal_status"] = json!(true);
    let proof = f.read("summary-input", &status);
    assert_eq!(proof["action"], "terminal");
    assert!(proof.get("segments").is_none() && !proof.to_string().contains(IMAGE));
    assert_eq!(
        f.body(&proof["source_revision"], &json!("a".repeat(64)))["reason"],
        "turn_not_completed"
    );
    f.codex(vec![reply(json!([image])), reply(json!("New answer."))]);
    assert!(f.input()["segments"][0].get("attachments").is_none());
    let mut stale = reply(json!([image]));
    stale["payload"]["turn_id"] = json!("other");
    f.codex(vec![stale]);
    assert_eq!(f.input()["action"], "unavailable");
    f.codex(vec![reply(
        json!([{"type":"output_image","image_url":"data:image/png;base64,%%%%"}]),
    )]);
    assert_eq!(f.input()["reason"], "incomplete_text");
    let out = trail(
        &f.home.0,
        &["--db", &f.home.db(), "summary-attachment"],
        f.selection.to_string().as_bytes(),
    );
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
}

#[test]
fn private_media_blocks_the_entire_turn_even_after_a_public_revision() {
    let mut f = Fixture::new();
    let image = json!({"type":"image","media_type":"image/png","data":IMAGE});
    f.codex(vec![reply(json!([image]))]);
    let old = f.input();
    for private in [
        json!({"type":"image","media_type":"image/png","data":IMAGE,"caption":"Subject: synthetic marker"}),
        json!({"type":"diagram","mermaid":"Subject: synthetic marker"}),
    ] {
        f.codex(vec![reply(json!([image, private]))]);
        let blocked = json!({"action":"suppress","reason":"privacy_filter"});
        assert_eq!(f.input(), blocked);
        assert_eq!(
            f.body(&old["source_revision"], &old["segments"][0]["attachments"][0]["id"]),
            blocked
        );
    }
}

#[test]
fn attachment_limit_applies_after_deduplication() {
    let mut f = Fixture::new();
    let mut parts: Vec<_> = (0..32)
        .map(|i| json!({"type":"diagram","mermaid":format!("graph TD\nA-->{i}")}))
        .collect();
    parts.push(parts[0].clone());
    f.codex(vec![reply(json!(parts))]);
    assert_eq!(f.input()["segments"][0]["attachments"].as_array().unwrap().len(), 32);
    parts.push(json!({"type":"diagram","mermaid":"graph LR\nA-->B"}));
    f.codex(vec![reply(json!(parts))]);
    assert_eq!(f.input(), json!({"action":"unavailable","reason":"turn_too_large"}));
}

// spec[verify session.timeline.not-stored]
#[test]
fn oversized_reply_proves_its_position_without_releasing_content() {
    let mut f = Fixture::new();
    let rows = |answer: String| {
        vec![
            reply(json!(answer)),
            json!({"type":"turn_context","payload":{"turn_id":"two"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","id":"two-prompt","message":"Confirm"}}),
            reply(json!("Completed.")),
        ]
    };
    // The fixture adds a four-byte prompt. The last byte crosses the limit.
    let mut answer = "x".repeat(64 * 1024 - 4);
    f.codex(rows(answer.clone()));
    let session = f.selection["session_id"].clone();
    let sid = session.as_str().unwrap();
    let next_id = f.select_pair();
    let mut request = f.selection.clone();
    request["metadata_only"] = json!(true);
    request["terminal_status"] = json!(true);
    assert_eq!(f.read("summary-input", &request)["action"], "ready");
    answer.push('!');
    f.codex(rows(answer.clone()));
    for (metadata, terminal) in [(false, false), (false, true), (true, false)] {
        let mut plain = request.clone();
        plain["metadata_only"] = json!(metadata);
        plain["terminal_status"] = json!(terminal);
        assert_eq!(
            f.read("summary-input", &plain),
            json!({"action":"unavailable","reason":"turn_too_large"})
        );
    }
    let witness = f.read("summary-input", &request);
    assert_eq!(witness["action"], "oversized");
    assert_eq!(witness["status"], "Completed");
    assert_eq!(witness["turn"], 1);
    assert!(witness.get("segments").is_none());
    assert!(!witness.to_string().contains("Show"));
    assert!(!witness.to_string().contains("xxxxx"));
    let mut next = f.selection.clone();
    next["exchange_id"] = next_id;
    let second = f.read("summary-input", &next);
    assert_eq!(second["previous_exchange_id"], witness["exchange_id"]);
    assert_eq!(second["segments"][0]["final_reply"], "Completed.");
    let proof = json!({"source":request["source"],"session_id":sid,"revisions":[
        {"exchange_id":witness["exchange_id"],"expected_revision":witness["source_revision"]},
        {"exchange_id":second["exchange_id"],"expected_revision":second["source_revision"]}]});
    assert_eq!(f.read("summary-verify", &proof), json!({"action":"verified","count":2}));

    // Preserve length, IDs and both ends of the reply.
    answer.replace_range(30000..30001, "y");
    f.codex(rows(answer));
    assert_ne!(f.read("summary-input", &request)["source_revision"], witness["source_revision"]);
    assert_eq!(f.read("summary-verify", &proof)["reason"], "revision_changed");
    f.codex(rows(" ".repeat(64 * 1024)));
    assert_ne!(f.read("summary-input", &request)["action"], "oversized");
    fs::remove_file(request["source"].as_str().unwrap()).unwrap();
    assert_eq!(f.read("summary-verify", &proof)["action"], "unavailable");
}

#[test]
fn oversized_media_proof_includes_items_beyond_the_selection_limit() {
    let mut f = Fixture::new();
    let mut parts: Vec<_> = (0..34)
        .map(|i| json!({"type":"diagram","mermaid":format!("graph TD\nA-->{i}")}))
        .collect();
    f.codex(vec![reply(json!(&parts[..1]))]);
    let id = f.input()["segments"][0]["attachments"][0]["id"].clone();
    let mut request = f.selection.clone();
    request["metadata_only"] = json!(true);
    request["terminal_status"] = json!(true);
    f.codex(vec![reply(json!(parts))]);
    let witness = f.read("summary-input", &request);
    assert_eq!(witness["action"], "oversized");
    assert!(witness.get("segments").is_none());
    assert_eq!(f.body(&witness["source_revision"], &id)["reason"], "turn_too_large");
    request["expected_revision"] = witness["source_revision"].clone();
    assert_eq!(f.read("summary-input", &request)["action"], "verified");
    parts[33]["mermaid"] = json!("graph TD\nA-->changed");
    f.codex(vec![reply(json!(parts))]);
    assert_eq!(f.read("summary-input", &request)["reason"], "revision_changed");
    parts[33]["mermaid"] = json!("Subject: synthetic marker");
    f.codex(vec![reply(json!(parts))]);
    assert_eq!(f.read("summary-input", &request)["action"], "suppress");
}

// spec[verify session.timeline.not-stored]
#[test]
fn followups_preserve_the_prefix_without_exposing_or_truncating_the_group() {
    let mut f = Fixture::new();
    f.followups(32, "Last detail");
    f.select_pair();
    let ready = f.input();
    assert_eq!(ready["segments"].as_array().unwrap().len(), 32);
    assert_eq!(ready["segments"][31]["prompt"], "Last detail");
    let mut request = f.selection.clone();
    request["metadata_only"] = json!(true);
    request["terminal_status"] = json!(true);
    assert_eq!(f.read("summary-input", &request)["source_revision"], ready["source_revision"]);

    f.followups(33, "Last detail");
    let next_id = f.select_pair();
    let first = f.read("summary-input", &request);
    assert_eq!(first["action"], "oversized");
    assert_eq!(first["member_exchange_ids"].as_array().unwrap().len(), 33);
    assert!(first.get("segments").is_none());
    assert!(!first.to_string().contains("detail"));
    for (metadata, terminal) in [(false, false), (false, true), (true, false)] {
        let mut plain = request.clone();
        plain["metadata_only"] = json!(metadata);
        plain["terminal_status"] = json!(terminal);
        assert_eq!(f.read("summary-input", &plain)["reason"], "turn_too_large");
    }
    assert_eq!(
        f.body(&first["source_revision"], &json!("a".repeat(64)))["reason"],
        "turn_too_large"
    );
    let mut next = f.selection.clone();
    next["exchange_id"] = next_id;
    let second = f.read("summary-input", &next);
    assert_eq!(second["previous_exchange_id"], first["exchange_id"]);
    assert_eq!(second["segments"][0]["final_reply"], "Completed.");
    let proof = json!({"source":request["source"],"session_id":request["session_id"],"revisions":[
        {"exchange_id":first["exchange_id"],"expected_revision":first["source_revision"]},
        {"exchange_id":second["exchange_id"],"expected_revision":second["source_revision"]}]});
    assert_eq!(f.read("summary-verify", &proof), json!({"action":"verified","count":2}));
    request["expected_revision"] = first["source_revision"].clone();
    assert_eq!(f.read("summary-input", &request)["action"], "verified");

    // IDs stay the same on this same-length edit to the 33rd prompt.
    f.followups(33, "Lost detail");
    assert_eq!(f.read("summary-input", &request)["reason"], "revision_changed");
    assert_eq!(f.read("summary-verify", &proof)["reason"], "revision_changed");
    f.followups(33, "Subject: synthetic marker");
    assert_eq!(f.read("summary-input", &request)["action"], "suppress");
    assert_eq!(f.read("summary-verify", &proof)["action"], "unavailable");
    fs::remove_file(request["source"].as_str().unwrap()).unwrap();
    assert_eq!(f.read("summary-verify", &proof)["action"], "unavailable");
}

#[test]
fn followups_bound_the_status_pipe_and_reject_one_over() {
    let mut f = Fixture::new();
    f.followups(2048, "Last detail");
    f.select_pair();
    let mut request = f.selection.clone();
    request["metadata_only"] = json!(true);
    request["terminal_status"] = json!(true);
    let raw = trail(&f.home.0, &["--db", &f.home.db(), "summary-input"], request.to_string().as_bytes());
    assert!(raw.status.success());
    assert!(raw.stdout.len() <= 64 * 1024);
    let report: Value = serde_json::from_slice(&raw.stdout).unwrap();
    assert_eq!(report["action"], "oversized");
    let ids = report["member_exchange_ids"].as_array().unwrap();
    assert_eq!(ids.len(), 2048);
    assert!(ids.iter().all(|v| v.as_str().unwrap().len() == 26));
    let proof = json!({"source":request["source"],"session_id":request["session_id"],"revisions":[
        {"exchange_id":report["exchange_id"],"expected_revision":report["source_revision"]}]});
    assert_eq!(f.read("summary-verify", &proof), json!({"action":"verified","count":1}));
    f.followups(2049, "Last detail");
    assert_eq!(f.read("summary-input", &request)["reason"], "turn_too_large");
    assert_eq!(f.read("summary-verify", &proof)["action"], "unavailable");
}
