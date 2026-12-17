// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

#![cfg(unix)]

// spec[verify trail.event.append-once]
#[test]
fn read_approval_waits_from_both_offline_sources() {
    let output = std::process::Command::new("python3")
        .args(["-I", "tests/session_waits_journey.py", env!("CARGO_BIN_EXE_trail")])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}
