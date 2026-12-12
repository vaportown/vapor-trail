// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Elapsed time witnessed by both ends of an approval handed to a person.
use crate::error::{value, Error, Result};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Read;

mod launch;
mod lifetime;

const MAX_ROWS: usize = 4096;
const MAX_HOST_EVENTS: usize = 500;
const MAX_PAGE: u64 = 1_048_576;
const MAX_SECS: u64 = 253_402_300_799;

fn invalid() -> Error {
    Error::Value("invalid session wait evidence".into())
}

fn session_ok(session: &str) -> bool {
    !session.is_empty() && session.len() <= 160 && session.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.:@+-".contains(&b))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Reviewing,
    Approved,
    Escalated,
    Answered,
    Withdrawn,
}

#[derive(Default)]
struct Approval {
    requested: Option<u64>,
    times: BTreeMap<State, Option<u64>>,
    conflict: bool,
}

/// Nearest rank on an already sorted, bounded sample.
fn percentile(samples: &[u64], percent: usize) -> Option<u64> {
    (samples.len() * percent).div_ceil(100).checked_sub(1).map(|i| samples[i])
}

#[derive(Default)]
struct DecisionTimes {
    observed: usize,
    seconds: Vec<u64>,
}

impl DecisionTimes {
    fn add(&mut self, request: Option<u64>, decision: Option<u64>) {
        self.observed += 1;
        if let Some(seconds) = request.zip(decision).and_then(|(start, end)| end.checked_sub(start)) {
            self.seconds.push(seconds);
        }
    }

    fn report(mut self) -> Value {
        self.seconds.sort_unstable();
        let timed = self.seconds.len();
        json!({"observed": self.observed, "timed": timed,
            "p50_seconds": percentile(&self.seconds, 50), "p95_seconds": percentile(&self.seconds, 95), "max_seconds": self.seconds.last()})
    }
}

#[derive(Default)]
struct ReviewDecisions {
    approved: DecisionTimes,
    escalated: DecisionTimes,
    review_only: usize,
    withdrawn_without_decision: usize,
    unclassified: usize,
}

impl ReviewDecisions {
    fn observe(&mut self, record: &Approval) {
        let states = &record.times;
        let approved = states.get(&State::Approved);
        let escalated = states.get(&State::Escalated);
        let answered = states.get(&State::Answered);
        let withdrawn = states.get(&State::Withdrawn);
        if record.conflict {
            self.unclassified += 1;
            return;
        }
        match (approved, escalated, answered, withdrawn) {
            // A confirmed approval can supersede an earlier escalation or an inferred withdrawal.
            (Some(at), previous, None, _) => {
                let previous = previous.copied().flatten();
                self.approved
                    .add(record.requested, at.filter(|end| previous.is_none_or(|start| start <= *end)));
            }
            (None, Some(at), answer, withdrawal) => {
                let timed = at.filter(|start| [answer, withdrawal].into_iter().flatten().flatten().all(|end| end >= start));
                self.escalated.add(record.requested, timed);
            }
            (None, None, None, Some(_)) => self.withdrawn_without_decision += 1,
            (None, None, None, None) => self.review_only += 1,
            _ => self.unclassified += 1,
        }
    }

    fn report(self, total: usize) -> Value {
        json!({"requests_observed": total, "approved": self.approved.report(), "escalated": self.escalated.report(),
            "review_only": self.review_only, "withdrawn_without_decision": self.withdrawn_without_decision,
            "unclassified": self.unclassified})
    }
}

#[derive(Default)]
struct Evidence {
    approvals: BTreeMap<String, Approval>,
    choices: launch::Choices,
    lifetime: lifetime::Lifetime,
    working: usize,
    idle: usize,
    needs_you: usize,
}

impl Evidence {
    fn add(&mut self, session: &str, id: &str, state: State, requested: u64, decided: Option<u64>) -> Result<()> {
        let seq = id.strip_prefix(session).and_then(|s| s.strip_prefix('/')).ok_or_else(invalid)?;
        if seq.is_empty() || seq.len() > 20 || !seq.bytes().all(|b| b.is_ascii_digit()) || requested > MAX_SECS {
            return Err(invalid());
        }
        let record = self.approvals.entry(id.to_owned()).or_default();
        let prior_request = record.requested.replace(requested);
        let prior_decision = record.times.insert(state, decided);
        record.conflict |= decided.is_some_and(|t| !(requested..=MAX_SECS).contains(&t))
            || prior_request.is_some_and(|prior| prior != requested)
            || prior_decision.is_some_and(|prior| prior != decided);
        Ok(())
    }

    fn report(self, source: &str, coverage: Value) -> Value {
        let mut intervals = Vec::new();
        let mut no_escalation = 0;
        let mut unknown = 0;
        let mut closed_answer = 0;
        let mut closed_withdrawal = 0;
        let mut reviews = ReviewDecisions::default();
        for record in self.approvals.values() {
            reviews.observe(record);
            let t = &record.times;
            if record.conflict
                || (t.contains_key(&State::Approved) && (t.contains_key(&State::Answered) || t.contains_key(&State::Escalated)))
            {
                unknown += 1;
            } else if !t.contains_key(&State::Escalated) {
                if t.contains_key(&State::Answered) {
                    unknown += 1;
                } else {
                    no_escalation += 1;
                }
            } else {
                // Trail's first actual answer outranks an inferred withdrawal.
                let answered = t.contains_key(&State::Answered);
                let end = t
                    .get(if answered { &State::Answered } else { &State::Withdrawn })
                    .copied()
                    .flatten();
                // An earlier withdrawal breaks continuity with a later answer.
                let withdrawal = t.get(&State::Withdrawn).copied().flatten();
                match (t[&State::Escalated], end) {
                    (Some(start), Some(end)) if end >= start && withdrawal.is_none_or(|w| w >= end) => {
                        intervals.push((start, end));
                        if answered {
                            closed_answer += 1;
                        } else {
                            closed_withdrawal += 1;
                        }
                    }
                    _ => unknown += 1,
                }
            }
        }
        intervals.sort_unstable();
        let mut until = 0;
        let mut seconds = 0;
        for (start, end) in &intervals {
            seconds += end.saturating_sub((*start).max(until));
            until = until.max(*end);
        }
        json!({
            "version": 1, "source": source, "coverage": coverage,
            "review_decisions": reviews.report(self.approvals.len()),
            "launch_choices": (source == "host_page").then(|| self.choices.report()),
            "wrapper_lifetime": (source == "host_page").then(|| self.lifetime.report()),
            "person_wait_seconds_observed": (!intervals.is_empty()).then_some(seconds),
            "answered_after_escalation": closed_answer, "withdrawn_after_escalation": closed_withdrawal,
            "without_recorded_escalation": no_escalation, "unknown_waits": unknown,
            "activity_observations": (source == "host_page").then(|| json!({"idle":self.idle,"working":self.working,"needs_you":self.needs_you}))
        })
    }
}

/// Read exactly the approval metadata indexed under this wrapper. No schema changes.
pub(crate) fn trail(db: &Connection, session: &str) -> Result<Value> {
    if !session_ok(session) {
        return Err(invalid());
    }
    let mut evidence = Evidence::default();
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='vapor_approvals')",
        [],
        |r| r.get(0),
    )?;
    if exists {
        let mut stmt = db.prepare("SELECT CASE WHEN length(CAST(approval_id AS BLOB))<=181 THEN approval_id END,
            CASE state WHEN 'reviewing' THEN 0 WHEN 'approved' THEN 1 WHEN 'escalated' THEN 2 WHEN 'answered' THEN 3 WHEN 'withdrawn' THEN 4 END,
            requested_at, decided_at FROM vapor_approvals INDEXED BY vapor_approvals_session WHERE session=?1 LIMIT ?2")?;
        let mut rows = stmt.query(rusqlite::params![session, MAX_ROWS + 1])?;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            count += 1;
            if count > MAX_ROWS {
                return value("session wait evidence exceeds 4096 approval records");
            }
            let state = match row.get::<_, Option<u8>>(1)? {
                Some(0) => State::Reviewing,
                Some(1) => State::Approved,
                Some(2) => State::Escalated,
                Some(3) => State::Answered,
                Some(4) => State::Withdrawn,
                _ => return Err(invalid()),
            };
            evidence.add(
                session,
                &row.get::<_, String>(0).map_err(|_| invalid())?,
                state,
                row.get(2).map_err(|_| invalid())?,
                row.get(3).map_err(|_| invalid())?,
            )?;
        }
    }
    Ok(evidence.report("trail_approvals", json!({"history":"recorded_only","activity":"unobserved"})))
}

#[derive(Deserialize)]
struct Page {
    host: String,
    log: String,
    next: u64,
    head: u64,
    gap: Option<Gap>,
    events: Vec<Event>,
}
#[derive(Deserialize)]
struct Gap {
    from: u64,
    to: u64,
}
#[derive(Deserialize)]
struct Event {
    id: Option<String>,
    source: Option<String>,
    received: Option<String>,
    time: Option<String>,
    seq: u64,
    host: String,
    #[serde(rename = "type")]
    kind: String,
    subject: String,
    trust: String,
    data: Value,
    #[serde(default)]
    refs: Refs,
}
impl Event {
    fn matches_session_subject(&self, session: &str) -> bool {
        let (kind, id) = match self.refs.session.as_deref() {
            None => ("wrapper-session/", session),
            Some(record) => ("session/", record),
        };
        !id.is_empty()
            && id.len() <= 256
            && !id.chars().any(|c| c.is_whitespace() || c.is_control())
            && self.subject.strip_prefix(kind) == Some(id)
    }
}

#[derive(Default, Deserialize)]
struct Refs {
    session: Option<String>,
}

#[derive(Deserialize)]
struct Decision {
    approval_id: String,
    state: State,
    requested_at: u64,
    decided_at: Option<u64>,
}

/// Interpret one previously captured host page. Its sequences may skip filtered events.
pub(crate) fn host(input: impl Read, session: &str, host: &str, log: &str, after: u64) -> Result<Value> {
    if !session_ok(session) || host.is_empty() || log.is_empty() || host.len() > 256 || log.len() > 256 {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    input.take(MAX_PAGE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PAGE {
        return value("event page exceeds 1 MiB");
    }
    let page: Page = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if page.host != host || page.log != log || page.events.len() > MAX_HOST_EVENTS || page.next < after || page.next > page.head.max(after)
    {
        return Err(invalid());
    }
    let mut position = after;
    if let Some(gap) = &page.gap {
        if after.checked_add(1) != Some(gap.from) || gap.to < gap.from || gap.to > page.next {
            return Err(invalid());
        }
        position = gap.to;
    }
    let mut evidence = Evidence::default();
    for event in page.events {
        if event.host != host || event.seq <= position || event.seq > page.next || event.seq > page.head {
            return Err(invalid());
        }
        position = event.seq;
        if event.trust != "internal" || event.data["wrapper_session"].as_str() != Some(session) {
            continue;
        }
        match event.kind.as_str() {
            "approval.requested" | "approval.decided" => {
                let row: Decision = serde_json::from_value(event.data).map_err(|_| invalid())?;
                if event.subject.strip_prefix("approval/") != Some(&row.approval_id)
                    || (event.kind == "approval.requested") != (row.state == State::Reviewing)
                {
                    return Err(invalid());
                }
                evidence.add(session, &row.approval_id, row.state, row.requested_at, row.decided_at)?;
            }
            "session.started" | "session.ended" => evidence.lifetime.add(event, session)?,
            "approval.launch.observed" => evidence.choices.add(event, session)?,
            "session.activity.changed" => {
                if !event.matches_session_subject(session) {
                    return Err(invalid());
                }
                match event.data["activity"].as_str() {
                    Some("working") => evidence.working += 1,
                    Some("idle") => evidence.idle += 1,
                    Some("needs_you") => evidence.needs_you += 1,
                    _ => return Err(invalid()),
                }
            }
            _ => {}
        }
    }
    Ok(evidence.report(
        "host_page",
        json!({"history":"captured_page_only","after":after,"next":page.next,"head":page.head,"retention_gap":page.gap.is_some()}),
    ))
}
