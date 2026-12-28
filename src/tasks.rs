// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Fuel reports, verified task outcomes, and empirical budget estimates.

use crate::db;
use crate::error::{value, Error, Result};
use crate::pricing::{report_fuel, PriceBasis};
use crate::py::{self, object, round_to, sum_floats};
use crate::quota::quantile;
use indexmap::IndexMap;
use rusqlite::types::Value as Sql;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS tasks (
            id TEXT PRIMARY KEY, kind TEXT NOT NULL, outcome TEXT NOT NULL,
            budget REAL, evidence TEXT);
        CREATE TABLE IF NOT EXISTS task_exchanges (
            exchange_id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id));
        CREATE INDEX IF NOT EXISTS by_task ON task_exchanges(task_id);
        CREATE INDEX IF NOT EXISTS finished_task_kinds ON tasks(kind,id) WHERE outcome!='open';
    ",
    )?;
    Ok(())
}

pub(crate) const TOKEN_CLASSES: [&str; 4] = ["input", "cache_read", "cache_write", "output"];

// A signed 64-bit call count times a signed 64-bit token count fits in i128.
fn token_value(total: i128) -> Value {
    serde_json::Number::from_i128(total)
        .map(Value::Number)
        .unwrap_or_else(|| Value::String(total.to_string()))
}

/// Group usage rows by provider and model, and price them.
///
/// A per-model count outside the JSON library's integer range is an exact
/// decimal string in this map. The CLI writes it as a JSON integer.
pub fn totals(rows: &[Map<String, Value>]) -> Map<String, Value> {
    let mut basis = PriceBasis::default();
    UsageTotals::from_rows(rows, &mut basis).finish()
}

pub(crate) fn totals_with_basis(rows: &[Map<String, Value>], basis: &mut PriceBasis) -> Map<String, Value> {
    model_totals(UsageTotals::from_rows(rows, basis).grouped)
}

struct Entry {
    provider: Value,
    model: Value,
    calls: i64,
    priced: i64,
    microfuel: i128,
    tokens: [i128; 4],
}

pub(crate) struct UsageTotals<'a> {
    grouped: IndexMap<String, Entry>,
    basis: &'a mut PriceBasis,
}

impl<'a> UsageTotals<'a> {
    pub(crate) fn new(basis: &'a mut PriceBasis) -> Self {
        Self {
            grouped: IndexMap::new(),
            basis,
        }
    }

    fn from_rows(rows: &[Map<String, Value>], basis: &'a mut PriceBasis) -> Self {
        let mut totals = Self::new(basis);
        for row in rows {
            totals.add(row);
        }
        totals
    }

    pub(crate) fn finish(self) -> Map<String, Value> {
        let mut result = model_totals(self.grouped);
        result.shift_insert(0, "basis".into(), Value::String(self.basis.label()));
        result
    }

    pub(crate) fn add(&mut self, row: &Map<String, Value>) {
        let provider = row.get("provider").unwrap_or(&Value::Null);
        let model = row.get("model").unwrap_or(&Value::Null);
        let k = format!("{}\u{0}{}", py::repr(provider), py::repr(model));
        let item = self.grouped.entry(k).or_insert_with(|| Entry {
            provider: provider.clone(),
            model: model.clone(),
            calls: 0,
            priced: 0,
            microfuel: 0,
            tokens: [0; 4],
        });
        item.calls += 1;
        for (i, k) in TOKEN_CLASSES.iter().enumerate() {
            item.tokens[i] += i128::from(db::i(row, k).unwrap_or(0));
        }
        if let Some(price) = self.basis.report_price(row) {
            item.priced += 1;
            item.microfuel += price;
        }
    }
}

fn model_totals(grouped: IndexMap<String, Entry>) -> Map<String, Value> {
    let mut entries: Vec<Entry> = grouped.into_values().collect();
    // sorted(key=lambda g: -g["microfuel"]) is stable.
    entries.sort_by_key(|e| std::cmp::Reverse(e.microfuel));
    let total: i128 = entries.iter().map(|e| e.microfuel).sum();
    let calls: i64 = entries.iter().map(|e| e.calls).sum();
    let priced: i64 = entries.iter().map(|e| e.priced).sum();
    let models: Vec<Value> = entries
        .into_iter()
        .map(|e| {
            object([
                ("provider", e.provider),
                ("model", e.model),
                ("calls", Value::from(e.calls)),
                ("priced_calls", Value::from(e.priced)),
                ("input", token_value(e.tokens[0])),
                ("cache_read", token_value(e.tokens[1])),
                ("cache_write", token_value(e.tokens[2])),
                ("output", token_value(e.tokens[3])),
                ("fuel", py::float_value(report_fuel(e.microfuel))),
            ])
        })
        .collect();
    let mut result = Map::new();
    result.insert("priced_fuel".into(), py::float_value(report_fuel(total)));
    result.insert("calls".into(), Value::from(calls));
    result.insert("priced_calls".into(), Value::from(priced));
    result.insert("models".into(), Value::Array(models));
    result
}

pub struct ReportArgs {
    pub account: Option<String>,
    pub exchange_id: Option<String>,
    pub task: Option<String>,
    pub month: Option<String>,
    pub fee: Option<f64>,
}

fn month_bounds(month: &str) -> Result<(f64, f64)> {
    // datetime.strptime(month, "%Y-%m"): four year digits, then the longest valid month.
    static MONTH: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)^(\d\d\d\d)-(1[0-2]|0[1-9]|[1-9])").unwrap());
    let Some(c) = MONTH.captures(month).filter(|c| c[1].is_ascii()) else {
        return Err(Error::Value(format!(
            "time data {} does not match format '%Y-%m'",
            py::repr_str(month)
        )));
    };
    let rest = &month[c[0].len()..];
    if !rest.is_empty() {
        return Err(Error::Value(format!("unconverted data remains: {rest}")));
    }
    let (y, m): (i64, i64) = (c[1].parse().unwrap_or(0), c[2].parse().unwrap_or(0));
    let start = crate::parser::date_ordinal_days(&format!("{y:04}-{m:02}-01")).unwrap_or(0) * 86400;
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    let end = crate::parser::date_ordinal_days(&format!("{ny:04}-{nm:02}-01")).unwrap_or(0) * 86400;
    Ok((start as f64, end as f64))
}

pub fn report(db: &Connection, a: &ReportArgs) -> Result<Value> {
    let mut query = "SELECT u.* FROM trail_usage u".to_owned();
    let mut values: Vec<Sql> = Vec::new();
    let mut clauses: Vec<String> = Vec::new();
    let task = a.task.as_deref().filter(|t| !t.is_empty());
    if let Some(task) = task {
        query.push_str(" JOIN task_exchanges t ON t.exchange_id=u.exchange_id");
        clauses.push("t.task_id=?".into());
        values.push(db::text(task));
    }
    for (column, val) in [("account", &a.account), ("exchange_id", &a.exchange_id)] {
        if let Some(v) = val {
            clauses.push(format!("u.{column}=?"));
            values.push(db::text(v));
        }
    }
    let month = a.month.as_deref().filter(|m| !m.is_empty());
    if let Some(month) = month {
        let (start, end) = month_bounds(month)?;
        clauses.push("u.timestamp>=? AND u.timestamp<?".into());
        values.push(Sql::Real(start));
        values.push(Sql::Real(end));
    }
    if !clauses.is_empty() {
        query.push_str(" WHERE ");
        query.push_str(&clauses.join(" AND "));
    }
    let rows = db::maps(db, &query, params_from_iter(values.iter()))?;
    let mut result = totals(&rows);
    let priced = result["priced_fuel"].as_f64().unwrap_or(0.0);
    if let Some(fee) = a.fee {
        let account = a.account.as_deref().is_some_and(|s| !s.is_empty());
        let exchange = a.exchange_id.as_deref().is_some_and(|s| !s.is_empty());
        if !(account && month.is_some() && fee != 0.0 && task.is_none() && !exchange) {
            return value("subscription comparison requires a positive --fee, --month and --account");
        }
        result.insert("observed_api_value_usd".into(), py::float_value(round_to(priced / 100.0, 4)));
        result.insert(
            "observed_value_per_fee".into(),
            py::float_value(round_to(priced / (100.0 * fee), 3)),
        );
    }
    if let Some(task) = task {
        let Some(found) = db::first(db, "SELECT * FROM tasks WHERE id=?", [task])? else {
            return value("unknown task");
        };
        let remaining = match found.get("budget").and_then(Value::as_f64) {
            Some(budget) => py::float_value(round_to(budget - priced, 6)),
            None => Value::Null,
        };
        result.insert("task".into(), Value::Object(found));
        result.insert("budget_remaining_after_priced_calls".into(), remaining);
    }
    Ok(Value::Object(result))
}

pub struct AssignArgs {
    pub id: String,
    pub kind: Option<String>,
    pub exchange: Vec<String>,
    pub budget: Option<f64>,
    pub outcome: Option<String>,
    pub evidence: Option<String>,
}

pub fn assign(db: &Connection, a: &AssignArgs) -> Result<Value> {
    db.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| -> Result<()> {
        for exchange in &a.exchange {
            let known: Option<i64> = db
                .query_row("SELECT 1 FROM trail_exchanges WHERE id=?", [exchange], |r| r.get(0))
                .optional()?;
            if known.is_none() {
                return value(format!("unknown exchange: {exchange}"));
            }
            let owner: Option<String> = db
                .query_row("SELECT task_id FROM task_exchanges WHERE exchange_id=?", [exchange], |r| r.get(0))
                .optional()?;
            if owner.is_some_and(|o| o != a.id) {
                return value("exchange already belongs to another task");
            }
        }
        let old = db::first(db, "SELECT * FROM tasks WHERE id=?", [&a.id])?;
        let kind = a.kind.clone().filter(|k| !k.is_empty());
        if old.is_none() && kind.is_none() {
            return value("new tasks require --kind");
        }
        let old_field = |k: &str| old.as_ref().map(|o| db::bind_opt(o.get(k))).unwrap_or(Sql::Null);
        let kind = kind.map(Sql::Text).unwrap_or_else(|| old_field("kind"));
        let outcome = match a.outcome.clone().filter(|o| !o.is_empty()) {
            Some(o) => Sql::Text(o),
            None if old.is_some() => old_field("outcome"),
            None => Sql::Text("open".into()),
        };
        let budget = match a.budget {
            Some(b) => Sql::Real(b),
            None => old_field("budget"),
        };
        let evidence = match a.evidence.clone().filter(|e| !e.is_empty()) {
            Some(e) => Sql::Text(e),
            None => old_field("evidence"),
        };
        db.execute(
            "INSERT INTO tasks VALUES(?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET
               kind=excluded.kind,outcome=excluded.outcome,budget=excluded.budget,evidence=excluded.evidence",
            params_from_iter([Sql::Text(a.id.clone()), kind, outcome, budget, evidence]),
        )?;
        for exchange in &a.exchange {
            db.execute("INSERT OR IGNORE INTO task_exchanges VALUES(?,?)", params![exchange, a.id])?;
        }
        Ok(())
    })();
    match result {
        Ok(()) => db.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(object([("task", Value::String(a.id.clone()))]))
}

struct TaskSample {
    basis: PriceBasis,
    outcome: String,
    exchanges: HashSet<String>,
    models: BTreeSet<String>,
    tokens: [i128; 4],
    microfuel: i128,
    unpriced: bool,
    timed_exchanges: usize,
    first: Option<f64>,
    last: Option<f64>,
}

fn percentiles(values: &[f64]) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    object([
        ("p50", py::float_value(round_to(quantile(values, 0.5), 3))),
        ("p90", py::float_value(round_to(quantile(values, 0.9), 3))),
    ])
}

// Subtract token counts before conversion. Even adjacent integers above
// 2^53 can round to floats two units apart.
fn token_percentiles(mut counts: Vec<i128>) -> Value {
    if counts.is_empty() {
        return Value::Null;
    }
    counts.sort_unstable();
    let interpolate = |p: f64| {
        let index = (counts.len() - 1) as f64 * p;
        let lo = counts[index as usize];
        let hi = counts[index.ceil() as usize];
        py::float_value(round_to(lo as f64 + index.fract() * (hi - lo) as f64, 3))
    };
    object([("p50", interpolate(0.5)), ("p90", interpolate(0.9))])
}

pub fn task_estimate(db: &Connection, kind: &str, limit: Option<f64>) -> Result<Value> {
    estimate_with_validation(db, kind, limit, false)
}

pub(crate) fn estimate_with_validation(db: &Connection, kind: &str, limit: Option<f64>, validate: bool) -> Result<Value> {
    // Joining the full ledger views through a LEFT JOIN makes SQLite materialize the
    // entire private corpus, even for a kind with no tasks. Scope both reads by ID.
    let mut basis = PriceBasis::default();
    let mut tasks: IndexMap<String, TaskSample> = IndexMap::new();
    let mut owners: IndexMap<String, String> = IndexMap::new();
    let rows: Vec<(String, String, Option<String>)> = db
        .prepare(
            "SELECT t.id,t.outcome,x.exchange_id FROM tasks t
           LEFT JOIN task_exchanges x ON x.task_id=t.id
           WHERE t.kind=? AND t.outcome!='open' ORDER BY t.id",
        )?
        .query_map([kind], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (task_id, outcome, exchange_id) in rows {
        let task = tasks.entry(task_id.clone()).or_insert_with(|| TaskSample {
            basis: PriceBasis::default(),
            outcome,
            exchanges: HashSet::new(),
            models: BTreeSet::new(),
            tokens: [0; 4],
            microfuel: 0,
            unpriced: false,
            timed_exchanges: 0,
            first: None,
            last: None,
        });
        if let Some(e) = exchange_id {
            task.exchanges.insert(e.clone());
            owners.insert(e, task_id);
        }
    }
    let exchange_ids: Vec<String> = owners.keys().cloned().collect();
    let mut measured: HashSet<String> = HashSet::new();
    for batch in exchange_ids.chunks(400) {
        let marks = vec!["?"; batch.len()].join(",");
        let usage = db::maps(
            db,
            &format!(
                "SELECT exchange_id,provider,model,input,cache_read,cache_write,output,
                cache_write_1h,method FROM trail_usage WHERE exchange_id IN ({marks})"
            ),
            params_from_iter(batch.iter()),
        )?;
        for row in usage {
            let exchange_id = db::s(&row, "exchange_id").unwrap_or_default().to_owned();
            let task = &mut tasks[&owners[&exchange_id]];
            measured.insert(exchange_id);
            task.models.insert(db::s(&row, "model").unwrap_or_default().to_owned());
            for (i, k) in TOKEN_CLASSES.iter().enumerate() {
                task.tokens[i] += i128::from(db::i(&row, k).unwrap_or(0));
            }
            match task.basis.report_price(&row) {
                None => task.unpriced = true,
                Some(cost) => task.microfuel += cost,
            }
        }
        // Every linked exchange needs an observed terminal boundary before reporting
        // the span for the task. The envelope includes any idle time between turns.
        let spans: Vec<(String, Option<f64>, Option<f64>, Option<String>)> = db
            .prepare(&format!(
                "SELECT id,MIN(started),MAX(ended),MIN(status) FROM trail_exchanges
                WHERE id IN ({marks}) GROUP BY id HAVING COUNT(*)=1"
            ))?
            .query_map(params_from_iter(batch.iter()), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (exchange_id, first, last, status) in spans {
            let terminal = matches!(status.as_deref(), Some("completed" | "failed" | "interrupted"));
            let (Some(first), Some(last)) = (first, last) else { continue };
            if !terminal || last <= first {
                continue;
            }
            let task = &mut tasks[&owners[&exchange_id]];
            task.timed_exchanges += 1;
            task.first = Some(task.first.map_or(first, |f| f.min(first)));
            task.last = Some(task.last.map_or(last, |l| l.max(last)));
        }
    }
    let mut groups: BTreeMap<Vec<String>, Vec<&TaskSample>> = BTreeMap::new();
    let mut missing_usage = 0usize;
    for task in tasks.values() {
        if task.exchanges.is_empty() || !task.exchanges.is_subset(&measured) {
            missing_usage += 1;
            continue;
        }
        if !task.unpriced {
            basis.include(&task.basis);
        }
        groups.entry(task.models.iter().cloned().collect()).or_default().push(task);
    }
    let mut cohorts = Vec::new();
    let mut unpriced_tasks = 0usize;
    for (models, cohort) in &groups {
        let costs: Vec<f64> = cohort.iter().filter(|t| !t.unpriced).map(|t| report_fuel(t.microfuel)).collect();
        let accepted = cohort.iter().filter(|t| t.outcome == "accepted").count();
        let fully_priced = costs.len() == cohort.len();
        unpriced_tasks += cohort.len() - costs.len();
        let budgets = percentiles(&costs);
        let spans: Vec<f64> = cohort
            .iter()
            .filter(|t| t.timed_exchanges == t.exchanges.len())
            .map(|t| t.last.unwrap_or(0.0) - t.first.unwrap_or(0.0))
            .collect();
        let mut tokens = Map::new();
        for (i, k) in TOKEN_CLASSES.iter().enumerate() {
            tokens.insert((*k).into(), token_percentiles(cohort.iter().map(|t| t.tokens[i]).collect()));
        }
        let per_accepted = if accepted > 0 && fully_priced {
            py::float_value(round_to(sum_floats(costs.iter().copied()).as_f64() / accepted as f64, 3))
        } else {
            Value::Null
        };
        let within = match limit {
            Some(limit) if !costs.is_empty() => py::float_value(costs.iter().filter(|c| **c <= limit).count() as f64 / costs.len() as f64),
            _ => Value::Null,
        };
        cohorts.push(object([
            ("models", Value::Array(models.iter().map(|m| Value::String(m.clone())).collect())),
            ("completed_tasks", Value::from(cohort.len())),
            ("accepted", Value::from(accepted)),
            ("observed_acceptance_share", py::float_value(accepted as f64 / cohort.len() as f64)),
            ("fully_priced_tasks", Value::from(costs.len())),
            ("observed_fuel_per_accepted_result", per_accepted),
            ("historical_budget_p50", budgets.get("p50").cloned().unwrap_or(Value::Null)),
            ("historical_budget_p90", budgets.get("p90").cloned().unwrap_or(Value::Null)),
            ("tokens", Value::Object(tokens)),
            (
                "total_tokens",
                token_percentiles(cohort.iter().map(|t| t.tokens.iter().sum::<i128>()).collect()),
            ),
            ("observed_span_seconds", percentiles(&spans)),
            ("timed_tasks", Value::from(spans.len())),
            ("within_budget_share", within),
        ]));
    }
    let accepted_outcomes = tasks.values().filter(|t| t.outcome == "accepted").count();
    let mut result = object([
        ("kind", Value::String(kind.into())),
        ("basis", Value::String(basis.label())),
        ("cohorts", Value::Array(cohorts)),
        ("outcomes_recorded", Value::from(tasks.len())),
        ("accepted_outcomes", Value::from(accepted_outcomes)),
        ("tasks_missing_usage", Value::from(missing_usage)),
        ("incomplete_tasks", Value::from(missing_usage + unpriced_tasks)),
    ]);
    if validate {
        result["fuel_validation"] = validate_fuel(&tasks, &measured);
    }
    Ok(result)
}

// Replay a budget available from the requested task kind alone, across all model choices.
// spec[impl fuel.cli.machine-readable]
fn validate_fuel(tasks: &IndexMap<String, TaskSample>, measured: &HashSet<String>) -> Value {
    const MIN_TRAIN: usize = 5;
    const MIN_TEST: usize = 3;
    let mut samples = tasks
        .values()
        .filter_map(|task| {
            let (start, end) = (task.first?, task.last?);
            (start.is_finite()
                && end.is_finite()
                && !task.unpriced
                && task.timed_exchanges == task.exchanges.len()
                && task.exchanges.is_subset(measured))
            .then(|| (start, end, report_fuel(task.microfuel)))
        })
        .collect::<Vec<_>>();
    samples.sort_by(|a, b| a.0.total_cmp(&b.0));
    let cutoff = samples.get(samples.len() * 2 / 3).map(|row| row.0);
    let mut train = Vec::new();
    let mut held_out = Vec::new();
    if let Some(cutoff) = cutoff {
        for &(start, end, cost) in &samples {
            if end < cutoff {
                train.push(cost);
            } else if start >= cutoff {
                held_out.push(cost);
            }
        }
    }
    let mut result = serde_json::json!({
        "eligible_tasks": samples.len(),
        "excluded_tasks": tasks.len() - samples.len(),
        "training_tasks": train.len(),
        "held_out_tasks": held_out.len(),
        "overlapping_tasks": samples.len() - train.len() - held_out.len(),
        "holdout_started_at": cutoff,
        "minimum_training_tasks": MIN_TRAIN,
        "minimum_held_out_tasks": MIN_TEST,
        "metrics": null,
    });
    if train.len() >= MIN_TRAIN && held_out.len() >= MIN_TEST {
        let p50 = quantile(&train, 0.5);
        let p90 = quantile(&train, 0.9);
        let n = held_out.len() as f64;
        let mae = sum_floats(held_out.iter().map(|cost| (cost - p50).abs())).as_f64() / n;
        let within = held_out.iter().filter(|&&cost| cost <= p90).count();
        result["metrics"] = serde_json::json!({
            "training_p50_fuel": round_to(p50, 6),
            "training_p90_fuel": round_to(p90, 6),
            "p50_mean_absolute_error_fuel": round_to(mae, 6),
            "within_p90_tasks": within,
            "within_p90_share": within as f64 / n,
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn google_call(output: i64) -> Map<String, Value> {
        serde_json::json!({
            "provider":"google", "model":"gemini-4-carbon-medium",
            "input":300_000, "cache_read":7, "cache_write":0, "output":output
        })
        .as_object()
        .unwrap()
        .clone()
    }

    #[test]
    fn cached_counts_conserve_input_in_both_receipt_shapes() {
        use crate::parser::{buckets, TOKEN_LIMIT};
        let values = [0, 1, 2, 17, 200_000, TOKEN_LIMIT / 2, TOKEN_LIMIT - 1, TOKEN_LIMIT];
        for input in values {
            for read in values {
                for write in values {
                    let codex = serde_json::json!({
                        "input_tokens":input,"output_tokens":7,
                        "cached_input_tokens":read,"cache_write_input_tokens":write
                    });
                    let claude = serde_json::json!({
                        "input_tokens":input,"output_tokens":7,
                        "cache_read_input_tokens":read,"cache_creation_input_tokens":write
                    });
                    let separate = buckets(claude.as_object().unwrap(), false).unwrap();
                    assert_eq!(separate[..4], [Some(input), Some(read), Some(write), Some(7)]);
                    let inclusive = buckets(codex.as_object().unwrap(), true);
                    assert_eq!(inclusive.is_some(), read + write <= input);
                    if let Some(counts) = inclusive {
                        assert_eq!(counts[1..4], separate[1..4]);
                        assert_eq!(counts[0].unwrap() + read + write, input);
                    }
                }
            }
        }
    }

    fn wide_usage(count: i64) -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(crate::index::SCHEMA).unwrap();
        schema(&db).unwrap();
        db.execute_batch(
            "INSERT INTO sources(src,harness,active) VALUES ('s','antigravity',1);
             INSERT INTO exchanges(src,id,started,ended,status) VALUES ('s','e',1800000000,1800000001,'completed');
             INSERT INTO tasks (id,kind,outcome) VALUES ('x','test','accepted');
             INSERT INTO task_exchanges VALUES ('e','x');",
        )
        .unwrap();
        db.execute(
            "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<?1)
             INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method)
             SELECT 's','e',n,'gemini-4-carbon-medium',1800000000,?2,?2,?2,?2,'step' FROM seq",
            params![count, crate::parser::TOKEN_LIMIT],
        )
        .unwrap();
        db
    }

    #[test]
    fn subtract_integer_token_totals_before_interpolation() {
        let db = wide_usage(2);
        db.execute_batch(
            "UPDATE calls SET input=0, cache_read=0, cache_write=0;
             INSERT INTO exchanges(src,id,started,ended,status) VALUES ('s','f',1800000010,1800000011,'completed');
             INSERT INTO tasks (id,kind,outcome) VALUES ('y','test','accepted');
             INSERT INTO task_exchanges VALUES ('f','y');
             INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method)
             SELECT src,'f','f'||call_id,model,1800000010,0,0,0,output,method FROM calls;
             UPDATE calls SET output=output-1 WHERE call_id='1';",
        )
        .unwrap();
        let estimate = task_estimate(&db, "test", None).unwrap();
        let cohort = &estimate["cohorts"][0];
        for values in [&cohort["tokens"]["output"], &cohort["total_tokens"]] {
            for key in ["p50", "p90"] {
                assert_eq!(values[key].as_f64(), Some(18_014_398_509_481_980.0));
            }
        }
    }

    #[test]
    fn wide_estimates_add_every_class_before_computing_percentiles() {
        for count in [256, 257, 1024, 1025, 2049] {
            let db = wide_usage(count);
            let estimate = task_estimate(&db, "test", None).unwrap();
            let cohort = &estimate["cohorts"][0];
            let total = i128::from(count) * i128::from(crate::parser::TOKEN_LIMIT);
            for k in TOKEN_CLASSES {
                assert_eq!(cohort["tokens"][k]["p50"].as_f64(), Some(total as f64));
            }
            assert_eq!(cohort["total_tokens"]["p50"].as_f64(), Some((total * 4) as f64));
        }
    }

    #[test]
    fn wide_cache_ratios_use_the_three_input_classes() {
        use crate::badge::{build_badge, BadgeArgs};
        let args = BadgeArgs {
            days: 30,
            fee: 200.0,
            theme: "dark".into(),
            json: true,
        };
        for count in [341, 342, 1025, 2049] {
            let badge = build_badge(&wide_usage(count), &args, 1800000100.0).unwrap();
            assert_eq!(badge["cache_hit_pct"], 33.3);
        }
    }

    #[test]
    fn wide_library_values_stay_exact() {
        for n in [i128::from(i64::MAX), i128::from(i64::MAX) + 1, i128::from(u64::MAX)] {
            assert_eq!(token_value(n).as_u64(), Some(n as u64));
        }
        for n in [i128::from(i64::MIN) - 1, i128::from(u64::MAX) + 1, i128::MAX] {
            assert_eq!(token_value(n), Value::String(n.to_string()));
        }
    }

    #[test]
    fn wide_model_totals_are_decimal_integers_on_the_wire() {
        for count in [1024, 1025, 2048, 2049] {
            let db = wide_usage(count);
            let expected = i128::from(count) * i128::from(crate::parser::TOKEN_LIMIT);
            let mut out = Vec::new();
            crate::status::display(&db, Some("2026-01-01"), true, &mut out).unwrap();
            let json = String::from_utf8(out).unwrap();
            for key in TOKEN_CLASSES {
                assert!(json.contains(&format!(r#""{key}": {expected},"#)), "{json}");
            }
        }
    }

    #[test]
    fn totals_price_the_largest_accepted_call_without_rounding_twice() {
        // Differential seed 207, case 60. Casting the numerator to f64 first gives 18014398509601.984.
        let row = google_call(crate::parser::TOKEN_LIMIT);
        assert_eq!(crate::pricing::price_call(&row), None);
        let report = totals(&[row]);
        assert_eq!(report["priced_calls"], 1);
        assert_eq!(report["priced_fuel"], 18_014_398_509_601.98);
        assert_eq!(report["models"][0]["fuel"], report["priced_fuel"]);
    }

    #[test]
    fn totals_preserve_sums_above_the_receipt_limit_within_and_across_models() {
        let row = google_call(1 << 51);
        assert!(crate::pricing::price_call(&row).is_some());
        let mut rows = vec![row; 3];
        let combined = totals(&rows);
        assert_eq!(combined["priced_fuel"], 13_510_798_882_471.488);
        rows[0].insert("model".into(), Value::from("gemini-4-carbon"));
        let split = totals(&rows);
        assert_eq!(split["priced_calls"], 3);
        assert_eq!(split["priced_fuel"], combined["priced_fuel"]);
        assert_eq!(split["models"][0]["priced_calls"], 2);
    }

    #[test]
    fn fuel_validation_replays_earlier_tasks_across_model_choices() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(crate::index::SCHEMA).unwrap();
        schema(&db).unwrap();
        let estimate = |validate| estimate_with_validation(&db, "docs", None, validate).unwrap();
        let empty = estimate(false);
        assert!(empty.get("fuel_validation").is_none());
        assert!(estimate(true)["fuel_validation"]["metrics"].is_null());

        db.execute("INSERT INTO sources(src,harness,active) VALUES ('s','claude',1)", [])
            .unwrap();
        for (index, cost) in [1, 200, 3, 4, 5, 6, 1, 5, 9, 50, 50, 50, 50].iter().enumerate() {
            let number = index + 1;
            let id = number.to_string();
            let start = number as f64;
            let end = if number == 2 { 7.0 } else { start + 0.5 };
            let status = if number == 10 { "running" } else { "completed" };
            let outcome = match number {
                7 => "failed",
                8 => "abandoned",
                13 => "open",
                _ => "accepted",
            };
            db.execute("INSERT INTO tasks(id,kind,outcome) VALUES (?,'docs',?)", (&id, outcome))
                .unwrap();
            db.execute("INSERT INTO task_exchanges VALUES (?,?)", (&id, &id)).unwrap();
            db.execute(
                "INSERT INTO exchanges(src,id,started,ended,status) VALUES ('s',?,?,?,?)",
                (&id, start, end, status),
            )
            .unwrap();
            if number != 12 {
                let (model, input_per_fuel) = match number {
                    11 => ("unpriced", 1),
                    7..=9 => ("claude-opus-5-5", 2500),
                    _ => ("claude-fable-5-2", 1250),
                };
                db.execute(
                    "INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method)
                 VALUES ('s',?,?,?,?,?,0,0,0,'message')",
                    (&id, &id, model, start, cost * input_per_fuel),
                )
                .unwrap();
            }
        }
        db.execute("INSERT INTO tasks(id,kind,outcome) VALUES ('empty','docs','accepted')", [])
            .unwrap();
        let mut result = estimate(true);
        let report = result.as_object_mut().unwrap().remove("fuel_validation").unwrap();
        assert_eq!(result, estimate(false));
        assert_eq!(report["eligible_tasks"], 9);
        assert_eq!(report["excluded_tasks"], 4);
        assert_eq!(report["training_tasks"], 5);
        assert_eq!(report["overlapping_tasks"], 1);
        assert_eq!(report["held_out_tasks"], 3);
        assert_eq!(report["holdout_started_at"], 7.0);
        let metrics = &report["metrics"];
        assert_eq!(metrics["training_p50_fuel"], 4.0);
        assert_eq!(metrics["training_p90_fuel"], 5.6);
        assert_eq!(metrics["p50_mean_absolute_error_fuel"], 3.0);
        assert_eq!(metrics["within_p90_tasks"], 2);
        assert_eq!(metrics["within_p90_share"], 2.0 / 3.0);

        db.execute("UPDATE exchanges SET started=1, ended=2", []).unwrap();
        let tied = &estimate(true)["fuel_validation"];
        assert_eq!(tied["training_tasks"], 0);
        assert_eq!(tied["held_out_tasks"], 9);
        assert!(tied["metrics"].is_null());
    }
}
