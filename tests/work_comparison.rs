// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

#![cfg(unix)]

#[test]
fn matched_work_on_the_packaged_cli() {
    let result = std::process::Command::new("python3")
        .args(["-I", "tools/matched-work-journey.py", env!("CARGO_BIN_EXE_trail")])
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
}
