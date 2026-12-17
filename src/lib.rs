// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Vapor Trail: local agent transcripts, model fuel, and account forecasts.
//!
//! The library backs the `trail` binary. Its modules keep the SQL, JSON, and
//! numeric behavior of Trail 0.1 so existing indexes and callers keep working.

// Ported functions keep the argument lists and row shapes of the reference implementation.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

// Persistent records require owner-only files, stable source identity and
// checked replay. Keep this code out of the Windows preview until each
// corresponding Windows operation has passed its own tests.
#[cfg(unix)]
pub mod approvals;
#[cfg(unix)]
pub mod badge;
#[cfg(unix)]
pub mod buildlog;
#[cfg(unix)]
pub mod calibration;
pub mod chapters;
#[cfg(unix)]
mod checked_write;
#[cfg_attr(windows, path = "windows_cli.rs")]
pub mod cli;
#[cfg(unix)]
pub mod db;
pub mod error;
#[cfg(unix)]
pub mod history;
#[cfg(unix)]
pub mod index;
#[cfg(unix)]
pub mod install;
#[cfg(unix)]
pub mod mission;
#[cfg(unix)]
pub mod parser;
#[cfg(unix)]
pub mod plans;
pub mod pricing;
pub mod py;
#[cfg(unix)]
pub mod quota;
#[cfg(unix)]
pub mod redaction_client;
#[cfg(unix)]
mod session_waits;
#[cfg(unix)]
pub mod status;
#[cfg(unix)]
pub mod tasks;
#[cfg(unix)]
pub mod turn_fuel;
#[cfg(unix)]
pub mod work_comparison;
