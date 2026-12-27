// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Vapor Trail: local agent transcripts, model fuel, and account forecasts.
//!
//! The library backs the `trail` binary. Its modules keep the SQL, JSON, and
//! numeric behavior of Trail 0.1 so existing indexes and callers keep working.

// Ported functions keep the argument lists and row shapes of the reference implementation.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod approvals;
mod attribution;
pub mod badge;
pub mod buildlog;
pub mod calibration;
pub mod chapters;
mod checked_write;
pub mod cli;
pub mod db;
pub mod error;
pub mod history;
pub mod index;
#[cfg(unix)]
pub mod install;
pub mod mission;
pub mod parser;
pub mod plans;
pub mod pricing;
pub mod py;
pub mod quota;
pub mod quota_windows;
#[cfg(unix)]
pub mod redaction_client;
mod session_waits;
pub mod status;
pub mod tasks;
pub mod turn_fuel;
#[cfg(windows)]
mod windows;
pub mod work_comparison;
