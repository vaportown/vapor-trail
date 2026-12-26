// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::Saved;
use crate::error::{Error, Result};
use crate::pricing::SCALE;
use serde_json::{json, Value};
use std::collections::BTreeSet;

fn arm(saved: &Saved, name: &str) -> Result<Value> {
    let mut cases = Vec::new();
    let mut accepted = 0;
    let mut failed = 0;
    let mut sealed = 0;
    let mut attempt_count = 0;
    let mut fully_priced = 0;
    let mut timed = 0;
    let mut cpu_us = 0_u64;
    let mut known_microfuel = 0_i128;
    let mut bases = BTreeSet::new();
    for case in &saved.manifest.cases {
        let origin = if name == "solo" { &case.solo } else { &case.delegated };
        let checked_output = saved.outputs.get(&origin.task);
        let verdict = match checked_output {
            Some(digest) if digest == &case.expected_sha256 => {
                accepted += 1;
                "passed"
            }
            Some(_) => {
                failed += 1;
                "failed"
            }
            None => "unjudged",
        };
        let closed = saved.sealed.contains(&origin.task);
        sealed += usize::from(closed);
        let attempts: Vec<_> = saved.attempts.values().filter(|r| r.receipt.task == origin.task).collect();
        for attempt in &attempts {
            attempt_count += 1;
            fully_priced += usize::from(attempt.usage.unknown_reason.is_none());
            bases.insert(&attempt.usage.basis);
            known_microfuel += i128::from(attempt.usage.known_microfuel);
            if let Some(n) = attempt.receipt.cpu_us {
                timed += 1;
                cpu_us = cpu_us
                    .checked_add(n)
                    .ok_or_else(|| Error::Value("comparison CPU exceeds integer range".into()))?;
            }
        }
        let receipts: Vec<_> = attempts
            .iter()
            .map(|entry| json!({"receipt": entry.receipt, "usage": entry.usage}))
            .collect();
        cases.push(
            json!({"case":case.id,"origin":origin,"input_sha256":case.input_sha256,"expected_sha256":case.expected_sha256,
            "observed_output_sha256":checked_output,"external_check":verdict,"inventory_closed":closed, "mission_passes_path":format!("/v1/missions/{}/passes",origin.mission),"attempts":receipts}),
        );
    }
    let eligible = cases.len();
    let judged = accepted + failed;
    let same_basis = bases.len() <= 1;
    let subtotal = i64::try_from(known_microfuel).ok().filter(|_| same_basis);
    let complete = sealed == eligible && fully_priced == attempt_count && subtotal.is_some();
    let per_confirmed = if complete && accepted > 0 {
        Some(known_microfuel as f64 / SCALE as f64 / accepted as f64)
    } else {
        None
    };
    let success_share = if judged > 0 { Some(accepted as f64 / judged as f64) } else { None };
    Ok(json!({
        "configuration_sha256":if name=="solo"{&saved.manifest.solo_config_sha256}else{&saved.manifest.delegated_config_sha256},
        "sample":{"matched":eligible,"inventory_closed":sealed,"confirmed_success":accepted,"failed":failed,"unjudged":eligible-judged,
            "confirmed_share_of_all":accepted as f64/eligible as f64,"judged":judged,
            "success_share_of_judged":success_share},
        "estimated_api_equivalent":{"price_bases":bases,"known_microfuel":subtotal,
            "total_microfuel":subtotal.filter(|_| complete),"fully_priced_attempts":fully_priced,"attempts":attempt_count,
            "fuel_per_confirmed_success":per_confirmed,"final_fuel_per_success":per_confirmed.filter(|_|judged==eligible)},
        "execution_host":{"known_worker_cpu_us":cpu_us,"total_worker_cpu_us":(sealed==eligible && timed==attempt_count).then_some(cpu_us),"timed_attempts":timed},
        "subscription":{"account_window":saved.meters.get(name),"attributable_usage_pp":Value::Null},
        "cases":cases
    }))
}

pub(super) fn render(saved: &Saved) -> Result<Value> {
    Ok(
        json!({"version":1,"comparison":saved.manifest.id,"host":saved.manifest.host,"criterion_sha256":saved.manifest.criterion_sha256,
        "solo":arm(saved,"solo")?,"delegated":arm(saved,"delegated")?}),
    )
}
