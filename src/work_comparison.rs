// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Compare two ways of doing the same work. A case fixes the inputs and expected
//! output for both arms before collecting attempts, including unsuccessful ones.

mod evidence;
mod report;

use crate::error::{value, Error, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

const MAX_CASES: usize = 32;
const MAX_ATTEMPTS: usize = 256;
const MAX_BATCH_BYTES: usize = 256 * 1024;
const MAX_SAVED_BYTES: usize = 1024 * 1024;

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Origin {
    task: String,
    turn: String,
    mission: String,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    input_sha256: String,
    expected_sha256: String,
    solo: Origin,
    delegated: Origin,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u8,
    id: String,
    host: String,
    criterion_sha256: String,
    solo_config_sha256: String,
    delegated_config_sha256: String,
    cases: Vec<Case>,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum AttemptOutcome {
    Completed,
    Failed,
    Interrupted,
    Aborted,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Attempt {
    id: String,
    task: String,
    /// Ordered logical step path within its originating task. A retry keeps this path.
    step: Vec<String>,
    pass: String,
    outcome: AttemptOutcome,
    exchange: Option<String>,
    /// Exclusive process CPU time observed by the runner on the manifest host.
    cpu_us: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct MeasuredAttempt {
    receipt: Attempt,
    usage: evidence::Usage,
    call_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Seal {
    task: String,
    attempts: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Judgment {
    task: String,
    input_sha256: String,
    criterion_sha256: String,
    output_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    manifest: Manifest,
    #[serde(default)]
    attempts: Vec<Attempt>,
    #[serde(default)]
    seals: Vec<Seal>,
    #[serde(default)]
    judgments: Vec<Judgment>,
    #[serde(default)]
    meter_windows: Vec<evidence::MeterWindow>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    manifest: Manifest,
    attempts: BTreeMap<String, MeasuredAttempt>,
    sealed: BTreeSet<String>,
    outputs: BTreeMap<String, String>,
    meters: BTreeMap<String, evidence::Meter>,
}

fn identifier(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text.as_bytes()[0].is_ascii_alphanumeric()
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}

fn lowercase_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn digest(text: &str) -> bool {
    lowercase_hex(text, 64)
}

fn mission_pass(id: &str) -> bool {
    id.strip_prefix("mission-").is_some_and(|suffix| lowercase_hex(suffix, 32))
}

impl Manifest {
    fn origins(&self) -> impl Iterator<Item = (&Origin, &Case)> {
        self.cases.iter().flat_map(|case| [(&case.solo, case), (&case.delegated, case)])
    }

    fn validate(&self) -> Result<()> {
        if self.version != 1
            || !identifier(&self.id)
            || !identifier(&self.host)
            || !(1..=MAX_CASES).contains(&self.cases.len())
            || ![&self.criterion_sha256, &self.solo_config_sha256, &self.delegated_config_sha256]
                .into_iter()
                .all(|s| digest(s))
            || self.solo_config_sha256 == self.delegated_config_sha256
        {
            return value("invalid comparison manifest, configurations, or number of cases");
        }
        let mut ids = BTreeSet::new();
        let mut tasks = BTreeSet::new();
        for case in &self.cases {
            if !identifier(&case.id) || !ids.insert(&case.id) || !digest(&case.input_sha256) || !digest(&case.expected_sha256) {
                return value("invalid or repeated comparison case");
            }
            for origin in [&case.solo, &case.delegated] {
                if !tasks.insert(&origin.task) || ![&origin.task, &origin.mission, &origin.turn].into_iter().all(|s| identifier(s)) {
                    return value("invalid origin or reused task in comparison");
                }
            }
        }
        Ok(())
    }
}

fn load(db: &Connection, id: &str) -> Result<Option<Saved>> {
    let body: Option<String> = db
        .query_row("SELECT body FROM work_comparisons_v1 WHERE id=?", [id], |row| row.get(0))
        .optional()?;
    body.map(|s| serde_json::from_str(&s).map_err(|_| Error::Value("invalid saved comparison".into())))
        .transpose()
}

impl Saved {
    fn add_attempt(&mut self, db: &Connection, receipt: Attempt, claimed: &mut BTreeSet<String>) -> Result<()> {
        if !identifier(&receipt.id)
            || !mission_pass(&receipt.pass)
            || !(1..=12).contains(&receipt.step.len())
            || !receipt.step.iter().all(|part| identifier(part))
            || receipt.exchange.as_ref().is_some_and(|s| !identifier(s))
            || receipt.cpu_us.is_some_and(|n| n > (1_u64 << 52))
            || !self.manifest.origins().any(|(o, _)| o.task == receipt.task)
        {
            return value("invalid attempt or task outside this comparison");
        }
        if let Some(prior) = self.attempts.get(&receipt.id) {
            return if prior.receipt == receipt {
                Ok(())
            } else {
                value("conflicting attempt receipt")
            };
        }
        if self.sealed.contains(&receipt.task) || self.attempts.len() >= MAX_ATTEMPTS {
            return value("closed task or too many attempts");
        }
        if receipt.exchange.is_some() && self.attempts.values().any(|prior| prior.receipt.exchange == receipt.exchange) {
            return value("exchange already counted by another attempt");
        }
        let (usage, call_ids) = evidence::usage(db, &receipt)?;
        if call_ids.iter().any(|id| !claimed.insert(id.clone())) {
            return value("native usage already counted by another attempt");
        }
        self.attempts
            .insert(receipt.id.clone(), MeasuredAttempt { receipt, usage, call_ids });
        Ok(())
    }

    fn seal(&mut self, db: &Connection, seal: Seal) -> Result<()> {
        if !self.manifest.origins().any(|(o, _)| o.task == seal.task) || seal.attempts.is_empty() || seal.attempts.len() > MAX_ATTEMPTS {
            return value("invalid closed task inventory");
        }
        let submitted: BTreeSet<_> = seal.attempts.iter().collect();
        let actual: BTreeSet<_> = self
            .attempts
            .iter()
            .filter(|(_, a)| a.receipt.task == seal.task)
            .map(|(id, _)| id)
            .collect();
        if submitted.len() != seal.attempts.len() || actual != submitted {
            return value("closed inventory must name every recorded attempt exactly once");
        }
        if self.sealed.contains(&seal.task) {
            return Ok(());
        }
        let exchanges: BTreeSet<_> = actual
            .iter()
            .filter_map(|id| self.attempts[*id].receipt.exchange.as_ref())
            .collect();
        let mut stmt = db.prepare("SELECT exchange_id FROM task_exchanges WHERE task_id=? LIMIT 257")?;
        for id in stmt.query_map([&seal.task], |r| r.get::<_, String>(0))? {
            if !exchanges.contains(&id?) {
                return value("closed inventory omits an exchange linked to the Trail task");
            }
        }
        self.sealed.insert(seal.task);
        Ok(())
    }

    fn judge(&mut self, judgment: Judgment) -> Result<()> {
        let case = self.manifest.origins().find(|(o, _)| o.task == judgment.task).map(|(_, c)| c);
        if !self.sealed.contains(&judgment.task)
            || !digest(&judgment.output_sha256)
            || case.is_none_or(|c| c.input_sha256 != judgment.input_sha256)
            || judgment.criterion_sha256 != self.manifest.criterion_sha256
        {
            return value("output check requires a closed task and its exact inputs and criterion");
        }
        if self.outputs.get(&judgment.task).is_some_and(|old| old != &judgment.output_sha256) {
            return value("conflicting checked output for the task");
        }
        self.outputs.insert(judgment.task, judgment.output_sha256);
        Ok(())
    }
}

pub fn import(db: &Connection, source: impl Read) -> Result<Value> {
    let mut bytes = Vec::new();
    source.take(MAX_BATCH_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BATCH_BYTES {
        return value("comparison batch exceeds 256 KiB");
    }
    let batch: Batch = serde_json::from_slice(&bytes).map_err(|error| {
        // Serde's detailed errors can quote unrecognized fields and enum values verbatim.
        Error::Value(format!(
            "invalid comparison batch at line {}, column {}",
            error.line(),
            error.column()
        ))
    })?;
    batch.manifest.validate()?;
    if batch.attempts.len() > MAX_ATTEMPTS
        || batch.seals.len() > 2 * MAX_CASES
        || batch.judgments.len() > 2 * MAX_CASES
        || batch.meter_windows.len() > 2
    {
        return value("too many comparison observations in one batch");
    }
    let tx = rusqlite::Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS work_comparisons_v1(id TEXT PRIMARY KEY, body TEXT NOT NULL CHECK(length(body)<=1048576))",
    )?;
    let mut saved = match load(&tx, &batch.manifest.id)? {
        Some(previous) if previous.manifest == batch.manifest => previous,
        Some(_) => return value("comparison ID already has different cases, origins, or criteria"),
        None => {
            for (origin, _) in batch.manifest.origins() {
                let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?)", [&origin.task], |row| row.get(0))?;
                if !exists {
                    return value("register both arms with trail task before importing the comparison");
                }
            }
            Saved {
                manifest: batch.manifest,
                attempts: BTreeMap::new(),
                sealed: BTreeSet::new(),
                outputs: BTreeMap::new(),
                meters: BTreeMap::new(),
            }
        }
    };
    let mut claimed = saved.attempts.values().flat_map(|a| a.call_ids.iter().cloned()).collect();
    for receipt in batch.attempts {
        saved.add_attempt(&tx, receipt, &mut claimed)?;
    }
    for seal in batch.seals {
        saved.seal(&tx, seal)?;
    }
    for judgment in batch.judgments {
        saved.judge(judgment)?;
    }
    for window in batch.meter_windows {
        evidence::add_meter(&tx, &mut saved.meters, window)?;
    }
    let body = serde_json::to_string(&saved)?;
    if body.len() > MAX_SAVED_BYTES {
        return value("saved comparison exceeds one MiB");
    }
    tx.execute(
        "INSERT INTO work_comparisons_v1(id,body) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET body=excluded.body WHERE body!=excluded.body",
        params![saved.manifest.id, body],
    )?;
    tx.commit()?;
    Ok(json!({"comparison":saved.manifest.id,"attempts":saved.attempts.len(),"sealed":saved.sealed.len(),"judged":saved.outputs.len()}))
}

// spec[impl fuel.cli.machine-readable]
pub fn show(db: &Connection, id: &str) -> Result<Value> {
    if !identifier(id) {
        return value("invalid comparison ID");
    }
    let present: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='work_comparisons_v1')",
        [],
        |r| r.get(0),
    )?;
    if present {
        if let Some(saved) = load(db, id)? {
            return report::render(&saved);
        }
    }
    value("unknown work comparison")
}

#[cfg(test)]
mod tests;
