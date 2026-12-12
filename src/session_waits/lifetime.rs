// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A wrapper reports its own elapsed whole seconds when its child exits.
use super::{invalid, Event, Result};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
struct Exit {
    duration_secs: u64,
    exit_code: i32,
}

/// The stock reporter assigns one process/clock prefix per writer and increases its ordinal.
#[derive(Clone, Copy, PartialEq, Eq)]
struct ReportKey {
    process: u32,
    clock: u64,
    ordinal: u64,
}

impl ReportKey {
    fn parse(id: &str) -> Option<Self> {
        let mut parts = id.strip_prefix('w')?.split('-');
        let hex = |s: &str| !s.is_empty() && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        let process = parts.next().filter(|s| hex(s))?;
        let clock = parts.next().filter(|s| hex(s))?;
        let ordinal = parts
            .next()
            .filter(|s| !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()))?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            process: u32::from_str_radix(process, 16).ok()?,
            clock: u64::from_str_radix(clock, 16).ok()?,
            ordinal: ordinal.parse().ok()?,
        })
    }

    fn precedes(self, end: Self) -> bool {
        self.process == end.process && self.clock == end.clock && self.ordinal < end.ordinal
    }
}

#[derive(Default)]
pub(super) struct Lifetime {
    record: Option<String>,
    start: Option<ReportKey>,
    end: Option<(ReportKey, Exit)>,
    ambiguous: bool,
}

impl Lifetime {
    pub(super) fn add(&mut self, event: Event, session: &str) -> Result<()> {
        if event.source.as_deref() != Some("daemon") {
            return Ok(());
        }
        // Other sources can publish session-shaped events. Only the daemon's
        // wrapper report namespace contains the monotonic duration.
        let Some(report) = event.id.as_deref().and_then(|id| id.strip_prefix("report/")) else {
            return Ok(());
        };
        let (wrapper, id) = report.split_once('/').ok_or_else(invalid)?;
        if wrapper != session
            || wrapper.len() > 128
            || id.is_empty()
            || id.len() > 64
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        {
            return Err(invalid());
        }
        if !event.matches_session_subject(session) {
            return Err(invalid());
        }
        let Some(key) = ReportKey::parse(id) else {
            self.ambiguous = true;
            return Ok(());
        };
        if let Some(record) = event.refs.session {
            self.ambiguous |= self.record.as_ref().is_some_and(|prior| prior != &record);
            self.record = Some(record);
        }
        if event.kind == "session.started" {
            if let Some(prior) = &self.start {
                self.ambiguous |= *prior != key;
            } else {
                self.ambiguous |= self.end.is_some();
                self.start = Some(key);
            }
        } else {
            let exit: Exit = serde_json::from_value(event.data).map_err(|_| invalid())?;
            if let Some((prior_id, prior_exit)) = &self.end {
                self.ambiguous |= *prior_id != key || *prior_exit != exit;
            } else {
                self.end = Some((key, exit));
            }
        }
        Ok(())
    }

    pub(super) fn report(self) -> Value {
        let (state, exit) = match (self.ambiguous, self.start, self.end) {
            (true, _, _) => ("ambiguous", None),
            (false, Some(start), Some((end, exit))) if start.precedes(end) => ("complete", Some(exit)),
            (false, Some(_), Some(_)) => ("ambiguous", None),
            (false, Some(_), None) => ("start_only", None),
            (false, None, Some(_)) => ("end_only", None),
            (false, None, None) => ("unobserved", None),
        };
        json!({"state": state, "elapsed_seconds_floor": exit.map(|e| e.duration_secs), "exit_code": exit.map(|e| e.exit_code)})
    }
}
