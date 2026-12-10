// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Extract reproducible text-model reference rates from a models.dev API snapshot.
//!
//! cargo run --example refresh_prices -- reference/models.dev-YYYY-MM-DD.json.gz --date YYYY-MM-DD --out data/rates.json

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::io::Read;
use vapor_trail::py;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let (Some(snapshot), Some(date), Some(out)) = (args.first().filter(|a| !a.starts_with("--")), flag("--date"), flag("--out")) else {
        eprintln!("usage: refresh_prices SNAPSHOT --date YYYY-MM-DD --out PATH");
        std::process::exit(2);
    };
    let mut source = std::fs::read(snapshot).expect("snapshot");
    if snapshot.ends_with(".gz") {
        let mut plain = Vec::new();
        flate2::read::GzDecoder::new(&source[..]).read_to_end(&mut plain).expect("gzip");
        source = plain;
    }
    let catalog: Value = serde_json::from_slice(&source).expect("models.dev JSON");
    let mut providers = Map::new();
    for provider in ["anthropic", "google", "openai"] {
        let mut models: Vec<(&String, &Value)> = catalog[provider]["models"].as_object().expect("models").iter().collect();
        models.sort_by(|a, b| a.0.cmp(b.0));
        let mut rates = Map::new();
        for (name, model) in models {
            let Some(cost) = model.get("cost").and_then(Value::as_object) else {
                continue;
            };
            let text = model["modalities"]["output"]
                .as_array()
                .is_some_and(|o| o.iter().any(|m| m == "text"));
            if text && cost.contains_key("input") && cost.contains_key("output") {
                rates.insert(name.clone(), Value::Object(cost.clone()));
            }
        }
        providers.insert(provider.into(), Value::Object(rates));
    }
    let digest: String = Sha256::digest(&source).iter().map(|b| format!("{b:02x}")).collect();
    let result = py::object([
        ("date", Value::String(date)),
        ("source", Value::String("https://models.dev/api.json".into())),
        ("sha256", Value::String(digest)),
        ("providers", Value::Object(providers)),
    ]);
    let style = py::Style {
        indent: Some(2),
        ..py::DEFAULT.sorted()
    };
    std::fs::write(&out, py::dumps(&result, style) + "\n").expect("write rates");
}
