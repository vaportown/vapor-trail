// Copyright (c) 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Synthetic Grok Build sessions. Nothing here reads the installed client's home.

use super::{tests::Scratch, *};
use crate::mission;
use serde_json::json;

const SESSION: &str = "018f4b70-45aa-7000-8000-000000000001";
const TURN: &str = "018f4b70-45aa-7000-8000-000000000002";

fn blob(db: &Connection, bytes: &[u8]) -> Vec<u8> {
    let hash = Sha256::digest(bytes);
    db.execute(
        "INSERT OR IGNORE INTO cursorDiskKV VALUES(?,?)",
        params![format!("agentKv:blob:{hash:x}"), bytes],
    )
    .unwrap();
    hash.to_vec()
}

fn ask(prompt: &str) -> Value {
    json!({"role":"user","providerOptions":{"cursor":{"requestId":TURN}},
    "content":[{"type":"text","text":format!("<user_query>\n{prompt}\n</user_query>")}]})
}

fn reply(text: &str) -> Value {
    json!({"role":"assistant","content":[{"type":"text","text":text}]})
}

fn branch(dir: &Scratch, session: &str, rows: &[Value]) -> PathBuf {
    let folder = dir.0.join(".grok/agent-host/sessions").join(session);
    fs::create_dir_all(&folder).unwrap();
    let db = Connection::open(folder.join("session.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE IF NOT EXISTS cursorDiskKV (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)")
        .unwrap();
    let mut root = Vec::new();
    for row in [ask("system"), reply("context")].iter().chain(rows) {
        root.extend([10, 32]);
        root.extend(blob(&db, &serde_json::to_vec(row).unwrap()));
    }
    root.extend([42, 0]);
    blob(&db, &root);
    blob(&db, &serde_json::to_vec(&reply("hidden branch")).unwrap());
    let path = folder.join("meta.json");
    fs::write(
        &path,
        json!({"schemaVersion":1,"sessionId":session,"origin":"host-native","workspacePaths":["/project"],
        "createdAtMs":1798890000000u64,"isArchived":false,"updatedAtMs":1798890001000u64,"latestRootBlobIdHex":format!("{:x}",Sha256::digest(&root))})
        .to_string(),
    )
    .unwrap();
    path.canonicalize().unwrap()
}

fn usage(path: &Path, session: &str, prefix: &str, input: i64) {
    let turn = json!({"turnNumber":1,"turnId":format!("{prefix}{TURN}"),"endedAt":"2027-01-02T09:00:00.500Z","modelCalls":1,
        "modelUsage":{"grok-4.7":{"inputTokens":input,"cachedReadTokens":4,"outputTokens":3}}});
    fs::write(
        path.with_file_name("usage.json"),
        json!({"sessionId":session,"turns":[turn]}).to_string(),
    )
    .unwrap();
}

fn fixture(dir: &Scratch) -> PathBuf {
    let mut request = ask("Inspect one case");
    let context = json!({"type":"text","text":"<system_reminder>\nhidden instructions\n</system_reminder>"});
    request["content"] = json!([context, context, request["content"][0]]);
    let rows = [
        request,
        reply("intermediate"),
        json!({"role":"assistant","content":[{"type":"reasoning","text":"hidden reasoning"},
        {"type":"tool-call","toolCallId":"c","toolName":"read","args":{"text":"hidden args"}}]}),
        json!({"role":"tool","content":[{"type":"tool-result","toolCallId":"c","result":"hidden result"}]}),
        reply("One answer"),
    ];
    let path = branch(dir, SESSION, &rows);
    usage(&path, SESSION, "", 14);
    path
}

fn read_receipt(db: &Connection, path: &Path) -> Result<Value> {
    let body = json!({"started_at_secs":0,"sources":[{"harness":"grok","id":SESSION,"path":path}]});
    let reading = mission::receipt(db, &body);
    // The CLI ends the read transaction between invocations.
    if !db.is_autocommit() {
        db.execute_batch("ROLLBACK")?;
    }
    reading
}

#[test]
fn grok_sync_skips_a_partial_neighbor_but_returns_errors_for_an_explicit_session() {
    let dir = Scratch::new();
    let path = fixture(&dir);
    let sessions = path.parent().unwrap().parent().unwrap();
    let broken = sessions.join(TURN);
    fs::create_dir(&broken).unwrap();
    fs::write(broken.join("meta.json"), b"{").unwrap();
    let db = open_db(":memory:").unwrap();
    let sync = |source: &Path| {
        let args = SyncArgs {
            codex: vec![],
            claude: vec![],
            agy: vec![],
            include_text: false,
            account: None,
            project: None,
            rebuild: false,
        };
        let mut out = Vec::new();
        cmd_sync_with_grok(&db, &args, &[path_str(source)], &mut out).map(|()| serde_json::from_slice::<Value>(&out).unwrap())
    };
    let counts = sync(sessions).unwrap();
    assert_eq!(counts["indexed"], 1);
    assert_eq!(counts["unavailable"], 1);
    assert!(sync(&broken.join("meta.json")).is_err());
    assert!(sync(&path.with_file_name("usage.json")).is_err());
    assert_eq!(sync(&path).unwrap()["unchanged"], 1);
    let receipt = path.with_file_name("usage.json");
    #[cfg(unix)]
    {
        let neighbor = broken.join("usage.json");
        fs::rename(&receipt, &neighbor).unwrap();
        std::os::unix::fs::symlink(&neighbor, &receipt).unwrap();
        assert!(sync(&path).is_err());
        assert_eq!(sync(sessions).unwrap()["unavailable"], 2);
        fs::remove_file(&receipt).unwrap();
    }
    fs::write(&receipt, b"").unwrap();
    assert!(sync(&path).is_err());
    usage(&path, SESSION, "", 18);
    assert_eq!(sync(&path).unwrap()["indexed"], 1);
}

// spec[verify trail.event.vapor-text]
#[test]
fn grok_compact_handoffs_do_not_become_the_persons_words() {
    for (instruction, human) in [
        ("Check progress. Resume unfinished active_prompt only.", false),
        ("Recap the last final answer only.", false),
        ("Please review it.", true),
        ("Recap the last final answer only. Add a test.", true),
    ] {
        let dir = Scratch::new();
        let prompt = format!("Vapor handoff `/tmp/work in progress.json`. {instruction}");
        let path = branch(&dir, SESSION, &[ask(&prompt), reply("Completed")]);
        usage(&path, SESSION, "", 14);
        let db = open_db(":memory:").unwrap();
        sync_file(&db, "grok", &path, &SyncOptions::default()).unwrap();
        let row = db::first(
            &db,
            "SELECT words,status,input FROM exchanges JOIN trail_usage ON exchange_id=id",
            [],
        )
        .unwrap()
        .unwrap();
        assert_eq!(row["words"].as_i64().unwrap() > 0, human);
        assert_eq!(row["status"], "completed");
        assert_eq!(row["input"], 10);
    }
}

#[test]
fn grok_session_selected_text_receipt_and_replay() {
    let dir = Scratch::new();
    let path = fixture(&dir);
    let db = open_db(":memory:").unwrap();
    assert_eq!(
        discover("grok", path.parent().unwrap().parent().unwrap()),
        std::slice::from_ref(&path)
    );
    let opts = SyncOptions::default();
    assert_eq!(sync_file(&db, "grok", &path, &opts).unwrap().0, "indexed");
    assert_eq!(sync_file(&db, "grok", &path, &opts).unwrap(), ("unchanged", 0));
    let eid: String = db
        .query_row(
            "SELECT id FROM exchanges WHERE prompt IS NULL AND final IS NULL AND words=3 AND status='completed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let row = db::first(&db, "SELECT * FROM trail_usage", []).unwrap().unwrap();
    assert_eq!(
        (&row["provider"], &row["input"], &row["cache_read"], &row["output"]),
        (&json!("xai"), &json!(10), &json!(4), &json!(3))
    );
    let receipt = read_receipt(&db, &path).unwrap();
    assert_eq!(receipt["microfuel"], 4000);
    assert_eq!(receipt["basis"], pricing::BASIS);
    let mut out = Vec::new();
    cmd_show(&db, &eid, true, Some(&path_str(&path)), &mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("Inspect one case") && out.contains("One answer"), "{out}");
    assert!(!["hidden", "intermediate", "system", "<user_query>"].iter().any(|s| out.contains(s)));
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM exchanges WHERE prompt IS NOT NULL OR final IS NOT NULL",
            [],
            |r| r.get::<_, i32>(0)
        )
        .unwrap(),
        0
    );
    // The receipt changes without a single byte appended to meta.json.
    usage(&path, SESSION, "unfinished:", 15);
    assert_eq!(sync_file(&db, "grok", &path, &opts).unwrap().0, "indexed");
    let state = db::first(&db, "SELECT status,input FROM exchanges JOIN trail_usage ON exchange_id=id", [])
        .unwrap()
        .unwrap();
    assert_eq!(state["status"], "interrupted");
    assert_eq!(state["input"], 11);
    // Same-length rewrite, same meta.json, revised input.
    usage(&path, SESSION, "unfinished:", 16);
    assert_eq!(sync_file(&db, "grok", &path, &opts).unwrap().0, "indexed");
    assert_eq!(db::first(&db, "SELECT input FROM trail_usage", []).unwrap().unwrap()["input"], 12);
    usage(&path, SESSION, "failed:", 16);
    assert_eq!(read_receipt(&db, &path).unwrap()["microfuel"], 4400);
    let row = db::first(&db, "SELECT status,final FROM exchanges", []).unwrap().unwrap();
    assert_eq!(row["status"], "failed");
    assert!(row["final"].is_null());
}

#[test]
fn grok_bad_cache_corruption_and_partial_writes_preserve_last_index() {
    let dir = Scratch::new();
    let path = fixture(&dir);
    let db = open_db(":memory:").unwrap();
    let opts = SyncOptions {
        keep_text: true,
        ..Default::default()
    };
    sync_file(&db, "grok", &path, &opts).unwrap();
    let original = db::first(&db, "SELECT * FROM exchanges", []).unwrap().unwrap();
    assert_eq!(original["final"], "One answer");
    for (session, input) in [(SESSION, 3), (TURN, 10)] {
        usage(&path, session, "", input);
        assert!(sync_file(&db, "grok", &path, &opts).is_err());
    }
    for partial in ["{", ""] {
        fs::write(path.with_file_name("usage.json"), partial).unwrap();
        assert!(sync_file(&db, "grok", &path, &opts).is_err());
    }
    fs::remove_file(path.with_file_name("usage.json")).unwrap();
    assert!(sync_file(&db, "grok", &path, &opts).is_err());
    usage(&path, SESSION, "", 42);
    let kv = Connection::open(path.with_file_name("session.sqlite")).unwrap();
    kv.execute_batch("UPDATE cursorDiskKV SET value=x'00'").unwrap();
    assert!(sync_file(&db, "grok", &path, &opts).is_err());
    assert_eq!(db::first(&db, "SELECT * FROM exchanges", []).unwrap().unwrap(), original);
}

#[test]
fn grok_api_rates_include_cache_in_the_context_tier_and_withhold_ambiguous_totals() {
    let price = |model: &str, input: i64, method: &str| {
        pricing::price_call(
            json!({"provider":"xai","model":model,
        "input":input,"cache_read":10,"cache_write":0,"output":2,"method":method})
            .as_object()
            .unwrap(),
        )
    };
    assert_eq!(price("grok-4.7", 199_989, "receipt"), Some(39_999_500));
    assert_eq!(price("grok-4.7", 199_990, "receipt"), Some(79_999_400));
    assert_eq!(price("grok-4.7", 199_990, "receipt_total"), None);
    assert_eq!(price("grok-5-beta-custom", 1, "receipt"), None);
}

#[test]
fn grok_prices_separately_counted_requests_and_never_adds_reasoning_twice() {
    let dir = Scratch::new();
    let path = fixture(&dir);
    let db = open_db(":memory:").unwrap();
    let file = path.with_file_name("usage.json");
    let mut report = serde_json::from_slice::<Value>(&fs::read(&file).unwrap()).unwrap();
    let turn = &mut report["turns"][0];
    turn["modelCalls"] = json!(2);
    turn["modelUsage"]["grok-4.7"]["inputTokens"] = json!(200_000);
    turn["modelUsage"]["grok-4.7"]["modelCalls"] = json!(1);
    turn["modelUsage"]["grok-4.7"]["reasoningTokens"] = json!(2);
    turn["modelUsage"]["grok-4.6"] = json!({"modelCalls":1,"inputTokens":10,"outputTokens":2});
    fs::write(file, report.to_string()).unwrap();
    let price = read_receipt(&db, &path).unwrap();
    assert_eq!(price["microfuel"], 80_005_600);
    let row = db::first(&db, "SELECT reasoning,output FROM trail_usage WHERE model='grok-4.7'", [])
        .unwrap()
        .unwrap();
    assert_eq!(row["reasoning"], 2);
    assert_eq!(row["output"], 3);
}

#[test]
fn grok_retries_and_aggregates_cannot_invent_a_final_or_a_price() {
    let dir = Scratch::new();
    let path = fixture(&dir);
    let db = open_db(":memory:").unwrap();
    let file = path.with_file_name("usage.json");
    let old = serde_json::from_slice::<Value>(&fs::read(&file).unwrap()).unwrap();
    let mut failed = old["turns"][0].clone();
    failed["turnId"] = json!(format!("failed:{TURN}"));
    let mut retried = old["turns"][0].clone();
    let update = |last: &Value| {
        let data = json!({"sessionId":SESSION,"turns":[failed,last]});
        fs::write(&file, data.to_string()).unwrap();
        read_receipt(&db, &path)
    };
    // The successful retry replaces the earlier observation of this request.
    assert_eq!(update(&retried).unwrap()["microfuel"], 4000);
    retried["modelCalls"] = json!(2);
    retried["modelUsage"]["grok-4.7"]["inputTokens"] = json!(200_000);
    assert_eq!(update(&retried).unwrap()["reason"], "unpriced_call");
    retried["modelCalls"] = json!(1);
    assert_eq!(update(&retried).unwrap()["microfuel"], 80_002_400);
    // A conflicting per-model count can't certify a single long-context call.
    retried["modelUsage"]["grok-4.7"]["modelCalls"] = json!(2);
    assert_eq!(update(&retried).unwrap()["reason"], "unpriced_call");
    retried["modelUsage"]["grok-4.7"]["modelCalls"] = json!(1);
    assert_eq!(update(&retried).unwrap()["microfuel"], 80_002_400);
    retried["startedAt"] = json!("2027-01-02T09:00:00.501Z");
    assert!(update(&retried).is_err());
    retried["startedAt"] = json!("no time");
    assert!(update(&retried).is_err());
    retried["startedAt"] = json!("2027-01-02T08:59:59Z");
    let mixed = json!({"role":"assistant","content":[{"type":"text","text":"intermediate"},
        {"type":"tool-call","toolName":"read","toolCallId":"c","args":{"text":"hidden"}}]});
    branch(&dir, SESSION, &[ask("Check"), mixed]);
    assert_eq!(update(&retried).unwrap()["reason"], "open_exchange");
    assert!(db::first(&db, "SELECT * FROM exchanges WHERE final IS NOT NULL", [])
        .unwrap()
        .is_none());
}

#[test]
fn grok_upgrade_keeps_other_cursors_and_attributes_only_the_bound_window() {
    use crate::quota;
    let dir = Scratch::new();
    let path = fixture(&dir);
    let store = dir.0.join("previous.sqlite");
    let db = open_db(&path_str(&store)).unwrap();
    let legacy = SCHEMA
        .replace(" WHEN 'grok' THEN 'xai'", "")
        .replace("'receipt','receipt_total','message'", "'receipt','message'");
    db.execute_batch("DROP VIEW trail_usage").unwrap();
    db.execute_batch(&legacy).unwrap();
    db.execute("INSERT INTO sources(src,harness,state,cursor) VALUES('keep','claude','{}',22)", [])
        .unwrap();
    drop(db);
    let db = open_db(&path_str(&store)).unwrap();
    assert_eq!(
        db.query_row("SELECT cursor FROM sources WHERE src='keep'", [], |r| r.get::<_, u64>(0))
            .unwrap(),
        22
    );
    assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, u64>(0)).unwrap(), 5);
    sync_file(&db, "grok", &path, &SyncOptions::default()).unwrap();
    let row = db::first(&db, "SELECT * FROM trail_usage", []).unwrap().unwrap();
    assert_eq!(row["provider"], "xai");
    assert!(row["account"].is_null());
    let at = row["timestamp"].as_f64().unwrap();
    let account = account_key("xai", "example");
    bind_window(&db, "xai", SESSION, &account, at - 1., at, &mut Vec::new()).unwrap();
    assert!(db::first(&db, "SELECT account FROM trail_usage", []).unwrap().unwrap()["account"].is_null());
    bind_window(&db, "xai", SESSION, &account, at, at + 1., &mut Vec::new()).unwrap();
    assert_eq!(
        db::first(&db, "SELECT account FROM trail_usage", []).unwrap().unwrap()["account"],
        account
    );
    let now = at as i64 + 1;
    quota::schema(&db).unwrap();
    quota::record(
        &db,
        &json!(account),
        "xai",
        &json!("weekly"),
        &json!(10.),
        &json!(now + 86400),
        &json!(now),
        None,
    )
    .unwrap();
    let forecast = quota::forecast(&db, &account, Some(1.), Some(now), None, Some("grok-4.7"), None).unwrap();
    assert_eq!(forecast["has_reference_price"], true);
    assert_eq!(forecast["fit"], "unknown");
    assert_eq!(forecast["buckets"][0]["provider"], "xai");
}

#[test]
fn grok_history_summary_privacy_and_checked_rebuild_follow_branch_and_meter() {
    let dir = Scratch::new();
    let path = fixture(&dir);
    let db = open_db(":memory:").unwrap();
    let opts = SyncOptions::default();
    sync_file(&db, "grok", &path, &opts).unwrap();
    let sid = session_key("grok", SESSION);
    let eid: String = db.query_row("SELECT id FROM trail_exchanges", [], |r| r.get(0)).unwrap();
    let history = || {
        let mut out = Vec::new();
        let req = json!({"session_id":sid,"source":path,"exchange_ids":[eid]}).to_string();
        crate::history::read(&db, req.as_bytes(), &mut out).unwrap();
        serde_json::from_slice::<Value>(&out).unwrap()
    };
    assert_eq!(history()["documents"][0]["human_prompt"], "Inspect one case");
    let mut out = Vec::new();
    let req = json!({"session_id":sid,"source":path,"exchange_id":eid}).to_string();
    crate::chapters::input::read(&db, req.as_bytes(), &mut out).unwrap();
    let summary = String::from_utf8(out).unwrap();
    assert!(
        summary.contains("Inspect one case") && summary.contains("One answer") && !summary.contains("hidden"),
        "{summary}"
    );
    usage(&path, SESSION, "unfinished:", 14);
    assert_eq!(history()["documents"][0]["reason"], "index_changed");
    branch(&dir, SESSION, &[ask("A later question"), reply("A later answer")]);
    usage(&path, SESSION, "", 25);
    let retain = SyncOptions {
        keep_text: true,
        ..Default::default()
    };
    let scrub = |texts: &[&str]| Ok(texts.iter().map(|text| text.replace("later", "filtered")).collect());
    sync_file_checked(&db, "grok", &path, &retain, &scrub).unwrap();
    let row = db::first(&db, "SELECT prompt,final FROM exchanges", []).unwrap().unwrap();
    assert_eq!(row["prompt"], "A filtered question");
    assert_eq!(row["final"], "A filtered answer");
    assert!(sync_file(&db, "grok", &path, &opts).is_err());
    branch(&dir, SESSION, &[ask("A later question"), reply("Subject: hidden mail")]);
    sync_file_checked(&db, "grok", &path, &opts, &scrub).unwrap();
    assert_eq!(history()["documents"][0]["action"], "suppress");
    assert!(db::first(&db, "SELECT * FROM trail_usage", []).unwrap().is_none());
    let row = db::first(&db, "SELECT prompt,final FROM exchanges", []).unwrap().unwrap();
    assert!(row["prompt"].is_null() && row["final"].is_null());
}

#[test]
fn grok_forked_request_prices_once_and_a_missing_receipt_never_completes() {
    let dir = Scratch::new();
    let path = fixture(&dir);
    fs::remove_file(path.with_file_name("usage.json")).unwrap();
    let db = open_db(":memory:").unwrap();
    assert_eq!(read_receipt(&db, &path).unwrap()["reason"], "open_exchange");
    usage(&path, SESSION, "", 14);
    assert_eq!(read_receipt(&db, &path).unwrap()["microfuel"], 4000);
    let other = "018f4b70-45aa-7000-8000-000000000003";
    let fork = branch(&dir, other, &[ask("Inspect one case"), reply("One answer")]);
    usage(&fork, other, "", 14);
    sync_file(&db, "grok", &fork, &SyncOptions::default()).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM trail_usage", [], |r| r.get::<_, u64>(0))
            .unwrap(),
        1
    );
}

#[cfg(unix)]
#[test]
fn grok_linked_companions_and_directories_never_authorize_a_read() {
    use std::os::unix::fs::symlink;
    for name in ["meta.json", "session.sqlite", "usage.json"] {
        let dir = Scratch::new();
        let path = fixture(&dir);
        let target = path.with_file_name(name);
        let saved = dir.0.join(name);
        fs::rename(&target, &saved).unwrap();
        symlink(&saved, &target).unwrap();
        let db = open_db(":memory:").unwrap();
        assert!(sync_file(&db, "grok", &path, &SyncOptions::default()).is_err());
        assert!(db::first(&db, "SELECT * FROM sources", []).unwrap().is_none());
    }
    let dir = Scratch::new();
    let path = fixture(&dir);
    let sessions = path.parent().unwrap().parent().unwrap();
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = path.with_file_name(format!("session.sqlite{suffix}"));
        symlink(dir.0.join("missing"), &sidecar).unwrap();
        let db = open_db(":memory:").unwrap();
        assert!(sync_file(&db, "grok", &path, &SyncOptions::default()).is_err());
        fs::remove_file(sidecar).unwrap();
    }
    let saved = dir.0.join("saved");
    fs::rename(sessions, &saved).unwrap();
    symlink(saved, sessions).unwrap();
    assert!(discover("grok", sessions).is_empty());
    assert!(discover("grok", &path).is_empty());
}

#[test]
fn grok_mail_workspaces_suppress_text_and_exports_before_decoding_any_exchange() {
    for (workspaces, mail) in [
        (json!(["/work/postmail"]), false),
        (json!(["/work/inbox"]), true),
        (json!(["/work/project", r"C:\support\email"]), true),
    ] {
        let dir = Scratch::new();
        let path = fixture(&dir);
        let mut meta: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        meta["workspacePaths"] = workspaces;
        fs::write(&path, meta.to_string()).unwrap();
        for keep_text in [false, true] {
            let db = open_db(":memory:").unwrap();
            let options = SyncOptions {
                keep_text,
                ..Default::default()
            };
            sync_file(&db, "grok", &path, &options).unwrap();
            let row = db::first(&db, "SELECT blocked,words,prompt,final FROM exchanges", [])
                .unwrap()
                .unwrap();
            assert_eq!(row["blocked"], i64::from(mail));
            assert_eq!(row["words"] == 0, mail);
            for field in ["prompt", "final"] {
                assert_eq!(row[field].is_null(), mail || !keep_text);
            }
            for table in ["trail_exchanges", "trail_usage", "trail_tools"] {
                let found: bool = db
                    .query_row(&format!("SELECT EXISTS(SELECT 1 FROM {table})"), [], |r| r.get(0))
                    .unwrap();
                assert_eq!(found, !mail, "{table}");
            }
            let state: String = db.query_row("SELECT state FROM sources", [], |r| r.get(0)).unwrap();
            assert!(!state.contains("support") && !state.contains("/work/"));
        }
    }
}

#[test]
fn grok_rewritten_usage_cannot_discard_a_metered_request() {
    let dir = Scratch::new();
    let path = fixture(&dir);
    let db = open_db(":memory:").unwrap();
    let report = path.with_file_name("usage.json");
    let old: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
    let sync = |turns| {
        fs::write(&report, json!({"sessionId":SESSION,"turns":turns}).to_string()).unwrap();
        sync_file(&db, "grok", &path, &SyncOptions::default())
    };
    // A new session may have no receipts yet.
    sync(json!([])).unwrap();
    let mut other = old["turns"][0].clone();
    other["turnId"] = json!("018f4b70-45aa-7000-8000-000000000003");
    let turn = &old["turns"][0];
    sync(json!([turn, other])).unwrap();
    let mut unmetered = turn.clone();
    unmetered["modelUsage"] = json!({});
    for shortened in [json!([]), json!([turn]), json!([other]), json!([unmetered, other])] {
        assert!(sync(shortened).is_err());
        let n: i64 = db.query_row("SELECT COUNT(*) FROM trail_usage", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM trail_exchanges WHERE status='completed'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }
    let mut corrected = turn.clone();
    corrected["modelUsage"]["grok-4.7"]["inputTokens"] = json!(15);
    assert_eq!(sync(json!([other, corrected])).unwrap().0, "indexed");
    assert_eq!(
        db.query_row("SELECT sum(input) FROM trail_usage", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        21
    );
}

#[cfg(unix)]
#[test]
fn grok_replacement_during_a_read_is_a_transient_session_error() {
    let dir = Scratch::new();
    let path = fixture(&dir);
    let db = open_db(":memory:").unwrap();
    let checked = std::cell::Cell::new(false);
    let options = SyncOptions {
        keep_text: true,
        ..Default::default()
    };
    let result = sync_file_checked(&db, "grok", &path, &options, &|text| {
        let next = path.with_file_name("new.json");
        fs::copy(&path, &next)?;
        fs::rename(next, &path)?;
        checked.set(true);
        Ok(text.iter().map(|s| s.to_string()).collect())
    });
    assert!(checked.get());
    assert!(matches!(result, Err(Error::Io(e)) if e.kind()==io::ErrorKind::WouldBlock));
    assert!(db::first(&db, "SELECT * FROM sources", []).unwrap().is_none());
    assert_eq!(sync_file(&db, "grok", &path, &options).unwrap().0, "indexed");
}
