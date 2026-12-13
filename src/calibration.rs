// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Estimate per-token meter weights only when observed token mixes distinguish them.

use crate::py::{self, median, sum_floats, Num};
use indexmap::IndexMap;
use serde_json::{Map, Value};

pub const TOKEN_FIELDS: [&str; 4] = ["input", "cache_read", "cache_write", "output"];

/// A call with an optional signed 64-bit price in microfuel.
pub type Call = PricedCall<i64>;

/// The report path uses a wider price for the same call fields.
#[derive(Clone, Debug)]
pub struct PricedCall<P> {
    pub at: f64,
    pub price: Option<P>,
    pub model: Value,
    pub tokens: [Value; 4],
}

fn sum(values: impl IntoIterator<Item = f64>) -> f64 {
    sum_floats(values).as_f64()
}

/// Reject effectively collinear token mixes before estimating individual prices.
fn independent(columns: &[Vec<f64>]) -> bool {
    let mut basis: Vec<Vec<f64>> = Vec::new();
    for column in columns {
        let mut residual = column.clone();
        for unit in &basis {
            let projection = sum(residual.iter().zip(unit).map(|(a, b)| a * b));
            residual = residual.iter().zip(unit).map(|(a, b)| a - projection * b).collect();
        }
        let norm = sum(residual.iter().map(|a| a * a)).powf(0.5);
        let original = sum(column.iter().map(|a| a * a)).powf(0.5);
        if norm < 0.05 * original {
            return false;
        }
        basis.push(residual.iter().map(|a| a / norm).collect());
    }
    true
}

/// One training sample: token mix, meter delta in percentage points, and fuel.
pub type Sample = ([i64; 4], f64, f64);
type ReportSample = ([i128; 4], f64, f64);

pub fn coefficients(samples: &[Sample]) -> Option<IndexMap<&'static str, f64>> {
    fit_coefficients(samples)
}

fn fit_coefficients<T: Copy + Into<i128>>(samples: &[([T; 4], f64, f64)]) -> Option<IndexMap<&'static str, f64>> {
    let active: Vec<usize> = (0..4).filter(|k| samples.iter().any(|row| row.0[*k].into() != 0)).collect();
    if active.is_empty() {
        return None;
    }
    let columns: Vec<Vec<f64>> = active
        .iter()
        .map(|k| samples.iter().map(|row| row.0[*k].into() as f64 / 1_000_000.0).collect())
        .collect();
    if !independent(&columns) {
        return None;
    }
    let mut residuals: Vec<f64> = samples.iter().map(|s| s.1).collect();
    let mut weights = vec![0.0f64; columns.len()];
    for _ in 0..120 {
        let mut change = 0.0f64;
        for (i, col) in columns.iter().enumerate() {
            let old = weights[i];
            let numerator = sum(col.iter().zip(&residuals).map(|(x, y)| x * y));
            let denominator = sum(col.iter().map(|x| x * x));
            weights[i] = 0.0f64.max(old + numerator / denominator);
            let delta = weights[i] - old;
            residuals = col.iter().zip(&residuals).map(|(x, y)| y - delta * x).collect();
            change = change.max(delta.abs() / 1.0f64.max(old));
        }
        if change < 0.00001 {
            break;
        }
    }
    Some(active.iter().zip(weights).map(|(k, w)| (TOKEN_FIELDS[*k], w)).collect())
}

pub fn predict(weights: &IndexMap<&'static str, f64>, mix: &[i64; 4]) -> Option<Num> {
    predict_total(weights, &mix.map(i128::from))
}

fn predict_total(weights: &IndexMap<&'static str, f64>, mix: &[i128; 4]) -> Option<Num> {
    if TOKEN_FIELDS
        .iter()
        .enumerate()
        .any(|(i, k)| mix[i] != 0 && !weights.contains_key(k))
    {
        return None;
    }
    Some(sum_floats(
        mix.iter()
            .zip(TOKEN_FIELDS)
            .map(|(n, k)| *n as f64 * weights.get(k).copied().unwrap_or(0.0) / 1_000_000.0),
    ))
}

pub fn weights_value(weights: &IndexMap<&'static str, f64>) -> Value {
    let mut map = Map::new();
    for (k, v) in weights {
        map.insert((*k).to_owned(), py::float_value(*v));
    }
    Value::Object(map)
}

/// Fit result for one model, in output order.
pub struct Fit {
    pub weights: IndexMap<&'static str, f64>,
    pub spans: usize,
    pub held_out: usize,
    pub mae: f64,
    pub simple_mae: f64,
    pub worst: f64,
}

impl Fit {
    pub fn to_value(&self) -> Value {
        py::object([
            ("pp_per_million", weights_value(&self.weights)),
            ("spans", Value::from(self.spans)),
            ("held_out", Value::from(self.held_out)),
            ("mae_pp", py::float_value(self.mae)),
            ("simple_mae_pp", py::float_value(self.simple_mae)),
            ("worst_held_out_error_pp", py::float_value(self.worst)),
        ])
    }
}

fn model_key(v: &Value) -> String {
    py::repr(v)
}

/// Single-model spans only; the final third is held out against the simpler fuel-rate estimate.
pub fn learn(observations: &[(f64, f64, f64)], calls: &[Call]) -> IndexMap<String, (Value, Fit)> {
    learn_totals(observations, calls)
}

pub(crate) fn learn_totals<P: Copy + Into<i128>>(
    observations: &[(f64, f64, f64)],
    calls: &[PricedCall<P>],
) -> IndexMap<String, (Value, Fit)> {
    let mut groups: IndexMap<String, (Value, Vec<ReportSample>)> = IndexMap::new();
    let mut cursor = 0;
    for (left, right, delta) in observations {
        while cursor < calls.len() && calls[cursor].at <= *left {
            cursor += 1;
        }
        let mut included = Vec::new();
        while cursor < calls.len() && calls[cursor].at <= *right {
            included.push(&calls[cursor]);
            cursor += 1;
        }
        if included.is_empty() || included.iter().any(|r| r.price.is_none()) {
            continue;
        }
        let mut models: Vec<&Value> = Vec::new();
        for r in &included {
            if !models.iter().any(|m| py::eq(m, &r.model)) {
                models.push(&r.model);
            }
        }
        let total_micro: i128 = included.iter().map(|r| r.price.unwrap().into()).sum();
        let total = crate::pricing::report_fuel(total_micro);
        if models.len() != 1 || total == 0.0 {
            continue;
        }
        let mut mix = [0i128; 4];
        for (k, slot) in mix.iter_mut().enumerate() {
            *slot = included.iter().map(|r| i128::from(r.tokens[k].as_i64().unwrap_or(0))).sum();
        }
        let model = models[0].clone();
        groups
            .entry(model_key(&model))
            .or_insert_with(|| (model, Vec::new()))
            .1
            .push((mix, *delta, total));
    }
    let mut result = IndexMap::new();
    for (k, (model, samples)) in groups {
        let samples: Vec<ReportSample> = samples[samples.len().saturating_sub(60)..].to_vec();
        if samples.len() < 12 {
            continue;
        }
        let cut = samples.len() * 2 / 3;
        let (train, test) = samples.split_at(cut);
        let Some(weights) = fit_coefficients(train) else { continue };
        let prior = median(&train.iter().map(|(_, y, cost)| y / cost).collect::<Vec<_>>());
        let mut errors = Vec::new();
        let mut naive = Vec::new();
        for (mix, target, cost) in test {
            let Some(prediction) = predict_total(&weights, mix) else { break };
            errors.push((target - prediction.as_f64()).abs());
            naive.push((target - prior * cost).abs());
        }
        if errors.len() != test.len() || sum(errors.iter().copied()) > sum(naive.iter().copied()) + 1e-8 {
            continue;
        }
        if let Some(final_weights) = fit_coefficients(&samples) {
            let fit = Fit {
                weights: final_weights,
                spans: samples.len(),
                held_out: test.len(),
                mae: sum(errors.iter().copied()) / test.len() as f64,
                simple_mae: sum(naive.iter().copied()) / test.len() as f64,
                worst: errors.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            };
            result.insert(k, (model, fit));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpriced_call_needs_no_type_annotation() {
        let call = Call {
            at: 0.0,
            price: None,
            model: "sample".into(),
            tokens: [0; 4].map(Into::into),
        };
        assert!(call.price.is_none());
    }

    #[test]
    fn wide_training_data_preserves_positive_token_weights() {
        let mut spans = Vec::new();
        let mut calls = Vec::new();
        for i in 0..12 {
            let start = f64::from(i);
            spans.push((start, start + 1.0, 5.0));
            for _ in 0..1025 {
                calls.push(Call {
                    at: start + 0.5,
                    price: Some(1 << 54),
                    model: Value::from("m"),
                    tokens: [0, 0, 0, crate::parser::TOKEN_LIMIT].map(Value::from),
                });
            }
        }
        let result = learn(&spans, &calls);
        let fit = &result.values().next().unwrap().1;
        assert_eq!((fit.spans, fit.held_out), (12, 4));
        assert!((fit.weights["output"] * (1025 * crate::parser::TOKEN_LIMIT as i128) as f64 / 1e6 - 5.0).abs() < 1e-10);
    }
}
