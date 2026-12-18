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

    fn assistant(&mut self, flag: &str, parts: &Value) {
        self.assistant_record(flag, parts, |_| {});
    }

    fn assistant_record(&mut self, flag: &str, parts: &Value, edit: impl FnOnce(&mut Value)) {
        let mut records = match flag {
            "--claude" => vec![
                json!({"type":"user","sessionId":"fixture","uuid":"u","message":{"role":"user","content":"Show"},"timestamp":"2024-01-01T00:00:00Z"}),
                json!({"type":"assistant","sessionId":"fixture","uuid":"a","message":{"role":"assistant","id":"x","model":"test","stop_reason":"end_turn","content":parts},"timestamp":"2024-01-01T00:00:01Z"}),
            ],
            "--agy" => vec![
                json!({"type":"USER_INPUT","source":"USER","step_index":0,"content":"<USER_REQUEST>Show</USER_REQUEST>","created_at":"2024-01-01T00:00:00Z"}),
                json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","is_final":true,"step_index":1,"content":parts,"created_at":"2024-01-01T00:00:01Z"}),
            ],
            "--codex" => {
                let mut record = reply(parts.clone());
                edit(&mut record);
                return self.codex(vec![record]);
            }
            _ => panic!("unknown test harness"),
        };
        edit(records.last_mut().unwrap());
        self.index(flag, "transcript.jsonl", &records);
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
    drop(db);
    fs::remove_file(f.selection["source"].as_str().unwrap()).unwrap();
    assert_eq!(f.body(revision, &refs[0]["id"])["action"], "unavailable");
}

// spec[verify summary.media.extract] spec[verify summary.media.context]
#[test]
fn codex_text_receipts_preserve_the_last_native_media_until_replaced() {
    let mut f = Fixture::new();
    let picture = |name: &str| json!({"type":"output_image","image_url":format!("data:image/png;base64,{IMAGE}"),"alt":name});
    let receipt =
        |message: Value| json!({"type":"event_msg","payload":{"type":"turn_complete","turn_id":"one","last_agent_message":message}});
    let placeholder = "Unable to render here.";
    let output = json!({"type":"output_text","text":placeholder});
    let mut ids = Vec::new();
    for fallback in [json!(placeholder), json!([output]), output.clone(), json!({"text":placeholder})] {
        f.codex(vec![
            reply(json!([picture("Superseded")])),
            reply(json!([picture("Diagram legend"), output])),
            receipt(fallback),
        ]);
        let ready = f.input();
        let segment = &ready["segments"][0];
        assert_eq!(segment["final_reply"], placeholder);
        let media = segment["attachments"]
            .as_array()
            .expect("a text receipt cannot erase the native image");
        assert_eq!(media.len(), 1);
        assert_eq!(media[0]["label"], "Diagram legend");
        let id = &media[0]["id"];
        assert_eq!(f.body(&ready["source_revision"], id)["base64"], IMAGE);
        ids.push(id.clone());
    }
    assert!(ids.windows(2).all(|pair| pair[0] == pair[1]));
    // A structured receipt with its own media replaces the prior inline set.
    f.codex(vec![reply(json!([picture("Superseded")])), receipt(json!([picture("Current")]))]);
    let ready = f.input();
    let media = ready["segments"][0]["attachments"].as_array().unwrap();
    assert_eq!(media.len(), 1);
    assert_eq!(media[0]["label"], "Current");
    assert_eq!(f.body(&ready["source_revision"], &ids[0])["reason"], "attachment_unavailable");
}

// spec[verify summary.media.extract] spec[verify summary.media.context]
#[test]
fn only_top_level_reply_media_are_opened_in_display_order() {
    let movie = STANDARD.encode("moving");
    let pdf = STANDARD.encode("%PDF-1.7 itinerary");
    let audio = STANDARD.encode("RIFFsoundWAVE");
    let intro = "See [the route](https://example.invalid/route) and [the map](./map.png).";
    let parts = json!([
        {"type":"text","text":intro},
        {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{IMAGE}")},"alt_text":"Map"},
        {"type":"video_url","video_url":{"url":format!("data:video/mp4;base64,{movie}")},"caption":"Trip"},
        {"type":"document","source":{"type":"base64","media_type":"application/pdf","data":pdf},"caption":"Itinerary"},
        {"type":"audio","audio_url":format!("data:audio/wav;base64,{audio}"),"alt":"Directions"},
        {"type":"text","text":"~~~mermaid\ngraph TD\nA --> B\n~~~"},
        {"type":"image_url","image_url":{"url":"file:///never-open"},"alt":"Local"},
        {"type":"image_url","image_url":{"url":"https://example.invalid/never-open"},"alt":"Remote"},
        {"type":"tool_result","content":[{"type":"image","media_type":"image/png","data":IMAGE,"alt":"Tool"}]},
        {"type":"thinking","text":"```mermaid\nHidden\n```"},
        {"type":"image_url","image_url":{"url":"data:image/png;base64,%%%%"}}
    ]);
    for flag in ["--claude", "--agy", "--codex"] {
        let mut f = Fixture::new();
        f.assistant(flag, &parts);
        let ready = f.input();
        assert_eq!(ready["action"], "ready", "{flag}");
        let segment = &ready["segments"][0];
        assert!(segment["final_reply"].as_str().unwrap().starts_with(intro));
        let media = segment["attachments"].as_array().unwrap();
        assert_eq!(media.len(), 5, "{flag}");
        for (item, (kind, label, expected)) in media.iter().zip([
            ("image", "Map", IMAGE.to_owned()),
            ("video", "Trip", movie.clone()),
            ("document", "Itinerary", pdf.clone()),
            ("audio", "Directions", audio.clone()),
            ("diagram", "Diagram", STANDARD.encode("graph TD\nA --> B\n")),
        ]) {
            assert_eq!(item["kind"], kind);
            assert_eq!(item["label"], label);
            assert!(!ready.to_string().contains(&expected));
            assert_eq!(f.body(&ready["source_revision"], &item["id"])["base64"], expected);
        }
        let mut status = f.selection.clone();
        status["metadata_only"] = json!(true);
        let proof = f.read("summary-input", &status);
        assert!(proof.get("segments").is_none());
        assert_eq!(proof["source_revision"], ready["source_revision"]);
        for hidden in ["never-open", "Hidden", "Tool", "%%%%"] {
            assert!(!ready.to_string().contains(hidden));
        }
    }
}

// spec[verify summary.media.extract]
#[test]
fn diagram_fences_respect_literal_examples_and_matching_closers() {
    let mut f = Fixture::new();
    let source = "A code sample:\n~~~~text\n```mermaid\nprivate example\n```\n~~~~\n\
        ```` mermaid\nflowchart LR\nA-->B\n```\nB-->C\n`````\n\
        ~~~vapor-diagram\n{\"nodes\":[]}\n~~~\n\
        ```mermaid\nunclosed";
    f.codex(vec![reply(json!(source))]);
    let ready = f.input();
    let media = ready["segments"][0]["attachments"].as_array().expect("closed diagrams");
    assert_eq!(media.len(), 2);
    for (item, body) in media.iter().zip(["flowchart LR\nA-->B\n```\nB-->C\n", "{\"nodes\":[]}\n"]) {
        assert_eq!(f.body(&ready["source_revision"], &item["id"])["base64"], STANDARD.encode(body));
    }
}

// spec[verify summary.media.extract]
#[test]
fn inline_bytes_are_limited_to_the_selected_public_response() {
    let mut f = Fixture::new();
    let movie = STANDARD.encode("movie");
    let wave = STANDARD.encode("wave");
    let hidden = STANDARD.encode("unpublished");
    let parts = |bytes: &str| {
        json!([
            {"inlineData":{"mimeType":"image/png","data":IMAGE}, "caption":"Frame"},
            {"inline_data":{"mime_type":"video/mp4","data":bytes}, "alt":"Tour"},
            {"type":"input_audio","input_audio":{"format":"wav","data":wave},"caption":"Narration"},
            {"inlineData":{"mimeType":"image/png","data":hidden}, "thought":true},
            {"inline_data":{"mime_type":"image/png","data":hidden}, "type":"tool_result"},
            {"functionResponse":{"inlineData":{"mimeType":"image/png","data":hidden}}},
            {"inlineData":{"mimeType":"image/png","data":hidden}, "inline_data":{"mime_type":"image/png","data":hidden}},
            {"type":"input_audio","input_audio":{"format":"unknown","data":hidden}},
            {"type":"input_audio","input_audio":{"format":"mp3","data":"?"}},
            {"fileData":{"mimeType":"video/mp4","fileUri":"https://example.invalid/never-open"}}
        ])
    };
    f.assistant("--agy", &parts(&movie));
    let ready = f.input();
    let segment = &ready["segments"][0];
    assert_eq!(segment["final_reply"], "");
    let media = segment["attachments"].as_array().unwrap();
    assert_eq!(media.len(), 3);
    for (item, (label, mime, payload)) in media.iter().zip([
        ("Frame", "image/png", IMAGE),
        ("Tour", "video/mp4", &movie),
        ("Narration", "audio/wav", &wave),
    ]) {
        assert_eq!(item["label"], label);
        let body = f.body(&ready["source_revision"], &item["id"]);
        assert_eq!(body["media_type"], mime);
        assert_eq!(body["base64"], payload);
        assert!(!ready.to_string().contains(payload));
        assert!(!body.to_string().contains(&hidden));
    }
    f.assistant("--agy", &parts(&STANDARD.encode("changed")));
    assert_eq!(f.body(&ready["source_revision"], &media[0]["id"])["reason"], "revision_changed");
    let mut private = parts(&movie);
    private[1]["alt"] = json!("Subject: synthetic marker");
    f.assistant("--agy", &private);
    let blocked = json!({"action":"suppress","reason":"privacy_filter"});
    assert_eq!(f.input(), blocked);
    assert_eq!(f.body(&ready["source_revision"], &media[0]["id"]), blocked);
}

// spec[verify summary.media.extract] spec[verify summary.media.context]
#[test]
fn private_blocks_neither_enter_the_selected_reply_nor_replace_public_media() {
    let private = STANDARD.encode("hidden diagram");
    let parts = json!([
        {"type":"text","text":"Published."},
        {"type":"image_url","image_url":format!("data:image/png;base64,{IMAGE}"),"alt":"Result"},
        {"type":"text","thought":true,"text":"```mermaid\nHidden\n```"},
        {"type":"output_text","reasoning":"internal","text":"Hidden"},
        {"type":"input_audio","thought":true,"input_audio":{"format":"wav","data":private}},
        {"type":"image_url","thought":true,"image_url":format!("data:image/png;base64,{private}"),"alt":"Hidden"},
        {"type":"image","thoughtSignature":"opaque","media_type":"image/png","data":private},
        {"type":"image","role":"tool","media_type":"image/png","data":private},
        {"type":"image","source":{"type":"base64","media_type":"image/png","data":private,"hidden":true}},
        {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{private}"),"is_thought":true}},
        {"type":"input_audio","input_audio":{"format":"wav","data":private,"thought":true}},
        {"inlineData":{"mimeType":"image/png","data":private,"isThought":true}},
        {"type":"tool_result","text":"Hidden"},
        {"type":"output_text","text":"Done."}
    ]);
    for flag in ["--claude", "--agy", "--codex"] {
        let mut f = Fixture::new();
        f.assistant(flag, &parts);
        let ready = f.input();
        let segment = &ready["segments"][0];
        assert_eq!(segment["final_reply"], "Published.\nDone.");
        assert_eq!(segment["attachments"].as_array().unwrap().len(), 1);
        assert_eq!(segment["attachments"][0]["label"], "Result");
        assert!(!ready.to_string().contains("Hidden"));
    }
    for message in [
        json!({"thought":true,"text":"```mermaid\nHidden\n```"}),
        json!({"type":"reasoning","text":"Hidden"}),
        json!([{"type":"output_text","thought":true,"text":"Hidden"}]),
        json!({"type":"tool_result","text":"Hidden"}),
    ] {
        let mut f = Fixture::new();
        f.codex(vec![
            reply(parts.clone()),
            json!({"type":"event_msg","payload":{
            "type":"turn_complete","turn_id":"one","last_agent_message":message}}),
        ]);
        let ready = f.input();
        assert_eq!(ready["segments"][0]["final_reply"], "Published.\nDone.");
        assert_eq!(ready["segments"][0]["attachments"].as_array().unwrap().len(), 1);
        assert!(!ready.to_string().contains("Hidden"));
    }
}

// spec[verify summary.media.extract]
#[test]
fn private_records_never_publish_unmarked_children() {
    let parts = json!([
        {"type":"text","text":"Hidden."},
        {"type":"image","media_type":"image/png","data":IMAGE,"alt":"Hidden"}
    ]);
    for (flag, parents) in [("--codex", &["payload", ""][..]), ("--claude", &["message", ""]), ("--agy", &[""])] {
        for &key in parents {
            let mut f = Fixture::new();
            f.assistant_record(flag, &parts, |record| {
                let message = if key.is_empty() { record } else { &mut record[key] };
                message["hidden"] = json!(true);
            });
            let ready = f.input();
            assert!(!ready.to_string().contains("Hidden"), "{flag} {key}");
            assert!(ready["segments"][0]["attachments"].as_array().is_none_or(Vec::is_empty));
        }
    }
    let mut f = Fixture::new();
    f.codex(vec![
        json!({"type":"response_item","payload":{"type":"image_generation_call","status":"completed","thought":true,"result":IMAGE}}),
        reply(json!("Public.")),
        json!({"type":"event_msg","payload":{"type":"turn_complete","turn_id":"one","hidden":true,"last_agent_message":parts}}),
    ]);
    let ready = f.input();
    assert_eq!(ready["segments"][0]["final_reply"], "Public.");
    assert!(ready["segments"][0]["attachments"].as_array().is_none_or(Vec::is_empty));
}

// spec[verify summary.media.extract]
#[test]
fn a_fence_can_span_public_text_parts_without_exposing_a_literal_example() {
    let mut f = Fixture::new();
    f.codex(vec![reply(json!([
        {"type":"output_text","text":"Example:\n````markdown"},
        {"type":"output_text","text":"```mermaid\nHidden example\n```"},
        {"type":"output_text","text":"````\n~~~mermaid\ngraph LR"},
        {"type":"output_text","text":"A-->B\n~~~"},
        {"type":"image","alt":"After","media_type":"image/png","data":IMAGE}
    ]))]);
    let ready = f.input();
    let media = ready["segments"][0]["attachments"].as_array().unwrap();
    assert_eq!(media.len(), 2);
    assert_eq!(media[1]["label"], "After");
    let diagram = f.body(&ready["source_revision"], &media[0]["id"]);
    assert_eq!(diagram["base64"], STANDARD.encode("graph LR\nA-->B\n"));
}

#[test]
fn media_only_replies_do_not_require_invented_text() {
    let part = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":IMAGE},"alt":"One pixel"});
    for flag in ["--claude", "--agy", "--codex"] {
        let mut f = Fixture::new();
        f.assistant(flag, &json!([part]));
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
