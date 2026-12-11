// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::{index, quota, tasks};

fn hex(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

fn setup() -> (Connection, Value) {
    let db = index::open_db(":memory:").unwrap();
    tasks::schema(&db).unwrap();
    quota::schema(&db).unwrap();
    db.execute_batch("INSERT INTO tasks(id,kind,outcome) VALUES ('first','group','open'),('second','group','open')")
        .unwrap();
    let manifest = json!({"version":1,"id":"paired","host":"workstation","criterion_sha256":hex(10),
        "solo_config_sha256":hex(20),"delegated_config_sha256":hex(30),"cases":[{"id":"group","input_sha256":hex(1),"expected_sha256":hex(2),
        "solo":{"task":"first","mission":"origin","turn":"turn"},"delegated":{"task":"second","mission":"origin","turn":"next-turn"}}]});
    (db, manifest)
}

fn send(db: &Connection, body: Value) -> Result<Value> {
    import(db, serde_json::to_vec(&body)?.as_slice())
}

fn attempt(id: &str, task: &str, exchange: Option<&str>) -> Value {
    json!({"id":id,"task":task,"step":["parent","child"],"pass":"mission-00000000000000000000000000000001","outcome":"aborted","exchange":exchange,"cpu_us":null})
}

fn linked(db: &Connection, source: &str, exchange: &str, owner: &str, call: &str) {
    db.execute(
        "INSERT INTO sources(src,harness,sid,active,cursor,size) VALUES(?1,'codex',?1,1,10,10)",
        [source],
    )
    .unwrap();
    db.execute(
        "INSERT INTO exchanges(src,id,started,ended,status) VALUES(?,?,1,2,'interrupted')",
        params![source, exchange],
    )
    .unwrap();
    db.execute(
        "INSERT INTO task_exchanges(exchange_id,task_id) VALUES(?,?)",
        params![exchange, owner],
    )
    .unwrap();
    db.execute(
        "INSERT INTO calls(src,exchange_id,call_id,model,method,timestamp,input,cache_read,cache_write,output)
        VALUES(?,?,?,'gpt-6.2-sol','receipt',1,100,20,0,10)",
        params![source, exchange, call],
    )
    .unwrap();
}

#[test]
fn a_moved_native_receipt_cannot_be_priced_again_after_transfer() {
    let (db, m) = setup();
    linked(&db, "s1", "e1", "first", "same-call");
    let first = attempt("a", "first", Some("e1"));
    send(&db, json!({"manifest":m,"attempts":[first]})).unwrap();
    db.execute("UPDATE sources SET active=0 WHERE src='s1'", []).unwrap();
    linked(&db, "s2", "e2", "second", "same-call");
    let second = attempt("b", "second", Some("e2"));
    assert!(send(&db, json!({"manifest":m,"attempts":[second]}))
        .unwrap_err()
        .to_string()
        .contains("native usage already counted"));
    let price = &show(&db, "paired").unwrap()["solo"]["estimated_api_equivalent"];
    assert!(price["known_microfuel"].as_i64().unwrap() > 0);
    assert_eq!(price["fully_priced_attempts"], 1);
    assert!(price["total_microfuel"].is_null());
    send(&db, json!({"manifest":m,"attempts":[first]})).unwrap();
}

#[test]
fn abort_unknown_time_unjudged_and_zero_success_stay_distinct() {
    let (db, m) = setup();
    let first = attempt("a", "first", None);
    let second = attempt("b", "second", None);
    let seals = json!([{"task":"first","attempts":["a"]},{"task":"second","attempts":["b"]}]);
    send(&db, json!({"manifest":m,"attempts":[first,second],"seals":seals})).unwrap();
    let open = show(&db, "paired").unwrap();
    assert!(open["solo"]["sample"]["success_share_of_judged"].is_null());
    assert!(open["solo"]["execution_host"]["total_worker_cpu_us"].is_null());
    let failed = json!({"task":"first","input_sha256":hex(1),"criterion_sha256":hex(10),"output_sha256":hex(3)});
    send(&db, json!({"manifest":m,"judgments":[failed]})).unwrap();
    let out = show(&db, "paired").unwrap();
    assert_eq!(out["solo"]["sample"]["failed"], 1);
    assert_eq!(out["solo"]["sample"]["judged"], 1);
    assert_eq!(out["solo"]["sample"]["confirmed_success"], 0);
    assert!(out["solo"]["estimated_api_equivalent"]["fuel_per_confirmed_success"].is_null());
    assert_eq!(
        out["solo"]["cases"][0]["attempts"][0]["usage"]["unknown_reason"],
        "missing_exchange"
    );
    assert_eq!(out["delegated"]["sample"]["unjudged"], 1);
    let conflicting = json!({"task":"first","input_sha256":hex(1),"criterion_sha256":hex(10),"output_sha256":hex(2)});
    assert!(send(&db, json!({"manifest":m,"judgments":[conflicting]})).is_err());
    assert_eq!(show(&db, "paired").unwrap(), out);
}

#[test]
fn incomplete_inventories_changed_predicates_and_wrong_exchange_owners_roll_back() {
    let (db, m) = setup();
    linked(&db, "s1", "e1", "first", "c1");
    linked(&db, "s2", "e2", "first", "c2");
    send(&db, json!({"manifest":m})).unwrap();
    let before = show(&db, "paired").unwrap();
    let a = attempt("a", "first", Some("e1"));
    let b = attempt("b", "second", Some("e2"));
    for batch in [
        json!({"manifest":m,"attempts":[a,b]}),
        json!({"manifest":m,"attempts":[a],"seals":[{"task":"first","attempts":["a"]}]}),
        json!({"manifest":m,"attempts":[a],"seals":[{"task":"first","attempts":["b"]}]}),
    ] {
        assert!(send(&db, batch).is_err());
        assert_eq!(show(&db, "paired").unwrap(), before);
    }
    let mut changed = m;
    changed["criterion_sha256"] = json!(hex(22));
    assert!(send(&db, json!({"manifest":changed})).is_err());
    assert!(import(&db, vec![b' '; MAX_BATCH_BYTES + 1].as_slice()).is_err());
}

#[test]
fn snapshots_crossing_a_subscription_reset_have_no_measured_change() {
    let (db, m) = setup();
    db.execute_batch(
        "INSERT INTO meters(provider,account,bucket,at,reset,used) VALUES
        ('openai','p','short',100,105,98),('openai','p','short',110,190,2)",
    )
    .unwrap();
    let window = json!({"arm":"delegated","provider":"openai","account":"p","bucket":"short","start_at":100,"end_at":110});
    send(&db, json!({"manifest":m,"meter_windows":[window]})).unwrap();
    let meter = show(&db, "paired").unwrap();
    let context = &meter["delegated"]["subscription"]["account_window"];
    assert_eq!(context["start_used_percent"], 98.0);
    assert_eq!(context["end_used_percent"], 2.0);
    assert!(context["observed_change_pp"].is_null());
}
