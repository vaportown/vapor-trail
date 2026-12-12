// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Counts only the launch-choice phases present in the selected host page.
use super::{invalid, Event, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Receipt {
    choice_id: String,
    kind: String,
    phase: String,
}

const KINDS: &[&str] = &["folder_trust", "copy_conversation", "confirm_copy"];
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Presented,
    Waiting,
    Written,
    Finished,
}

fn stage(phase: &str) -> Option<Stage> {
    match phase {
        "presented" => Some(Stage::Presented),
        "waiting_for_person" => Some(Stage::Waiting),
        "input_written" => Some(Stage::Written),
        "client_advanced" | "withdrawn" | "outcome_unknown" => Some(Stage::Finished),
        _ => None,
    }
}

fn matches_id(id: &str, kind: &str) -> bool {
    let mut parts = id.split('.');
    let Some(namespace) = parts.next() else { return false };
    let Some(ordinal) = parts.next() else { return false };
    namespace.len() == 64
        && namespace.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && !ordinal.starts_with('0')
        && ordinal.bytes().all(|b| b.is_ascii_digit())
        && ordinal.parse::<u16>().is_ok_and(|n| (1..=4096).contains(&n))
        && parts.next() == Some(kind)
        && parts.next().is_none()
}

// The daemon emits fixed-width, millisecond UTC. Keep timings as integers.
fn utc_millis(text: &str) -> Option<u64> {
    if text.len() != 24 || !text.is_ascii() {
        return None;
    }
    let bytes = text.as_bytes();
    for (i, expected) in [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':'), (19, b'.'), (23, b'Z')] {
        if bytes[i] != expected {
            return None;
        }
    }
    let days = u64::try_from(crate::parser::iso_date(&text[..10]).ok()?).ok()?;
    fn number(s: &str, max: u64) -> Option<u64> {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse().ok())
            .flatten()
            .filter(|n| *n <= max)
    }
    let seconds = days * 86_400 + number(&text[11..13], 23)? * 3600 + number(&text[14..16], 59)? * 60 + number(&text[17..19], 59)?;
    Some(seconds * 1000 + number(&text[20..23], 999)?)
}

#[derive(Default)]
struct Choice {
    kind: String,
    phases: BTreeMap<String, Option<u64>>,
    last_ms: Option<u64>,
    last_stage: Option<Stage>,
    uncertain_order: bool,
}

#[derive(Default)]
pub(super) struct Choices {
    choices: BTreeMap<String, Choice>,
    unsupported: usize,
}

impl Choices {
    pub(super) fn add(&mut self, event: Event, session: &str) -> Result<()> {
        if event.source.as_deref() != Some("daemon") {
            return Ok(());
        }
        let row: Receipt = serde_json::from_value(event.data).map_err(|_| invalid())?;
        if event.refs.session.as_deref() != Some(session) || event.subject.strip_prefix("approval/") != Some(&row.choice_id) {
            return Err(invalid());
        }
        let Some(stage) = stage(&row.phase).filter(|_| KINDS.contains(&row.kind.as_str())) else {
            self.unsupported += 1;
            return Ok(());
        };
        if !matches_id(&row.choice_id, &row.kind) {
            return Err(invalid());
        }
        let at = event
            .received
            .as_deref()
            .filter(|s| event.time.as_deref() == Some(*s))
            .and_then(utc_millis);
        let choice = self.choices.entry(row.choice_id).or_insert_with(|| Choice {
            kind: row.kind,
            ..Default::default()
        });
        if let Some(previous) = choice.phases.get(&row.phase) {
            choice.uncertain_order |= *previous != at;
            return Ok(());
        }
        choice.uncertain_order |=
            at.zip(choice.last_ms).is_some_and(|(now, last)| now < last) || choice.last_stage.is_some_and(|previous| stage <= previous);
        choice.last_stage = Some(stage);
        choice.last_ms = at.or(choice.last_ms);
        choice.phases.insert(row.phase, at);
        Ok(())
    }

    pub(super) fn report(&self) -> Value {
        let mut kinds = BTreeMap::new();
        for &kind in KINDS {
            let mut count = 0;
            let mut phases = BTreeMap::<&str, usize>::new();
            let mut times = Vec::new();
            for choice in self.choices.values().filter(|r| r.kind == kind) {
                count += 1;
                for phase in choice.phases.keys() {
                    *phases.entry(phase).or_default() += 1;
                }
                if choice.uncertain_order {
                    continue;
                }
                let at = |p: &str| choice.phases.get(p).copied().flatten();
                if let Some(ms) = at("client_advanced")
                    .zip(at("input_written"))
                    .and_then(|(end, start)| end.checked_sub(start))
                {
                    times.push(ms);
                }
            }
            if count == 0 {
                continue;
            }
            times.sort_unstable();
            let timed = times.len();
            kinds.insert(
                kind,
                json!({"choices_observed":count,"phases":phases,
                "input_to_advance_ms":{"timed":timed,"p50_ms":super::percentile(&times,50),"p95_ms":super::percentile(&times,95),"max_ms":times.last()}}),
            );
        }
        json!({"choices_observed":self.choices.len(),"unsupported_events":self.unsupported,"by_kind":kinds})
    }
}
