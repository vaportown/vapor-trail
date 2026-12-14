// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Extract reproducible text-model reference rates from a models.dev API snapshot.
//!
//! cargo run --example refresh_prices -- reference/models.dev-YYYY-MM-DD.json.gz --date YYYY-MM-DD --out data/rates.json

use std::io::Read;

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
    let (json, _, _) = vapor_trail::pricing::extract_rates_json(&source, &date).expect("extract rates");
    if !args.iter().any(|a| a == "--allow-quarantined") {
        vapor_trail::pricing::validate_bundled_rates_json(&json).expect("validate rates bounds");
    }
    std::fs::write(&out, json).expect("write rates");
}
