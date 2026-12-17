// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The Windows preview accepts only standard input. Indexed reads need
//! source identity checks, even when the caller asks for summaries alone.

use clap::{Arg, ArgAction, Command};
use std::io::Write;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn command() -> Command {
    Command::new("trail")
        .about("Windows preview. Reads standard input only. Local indexing is unavailable.")
        .arg(Arg::new("version").long("version").action(ArgAction::SetTrue))
        .arg_required_else_help(true)
        .subcommand(
            Command::new("chapters").about("Read turn summaries from standard input").arg(
                Arg::new("expand")
                    .long("expand")
                    .value_name("FIRST_TURN")
                    .value_parser(clap::value_parser!(u32))
                    .help("include the turn summaries in this chapter"),
            ),
        )
        .subcommand(Command::new("helper-receipt").about("Price one model worker result using bundled rates"))
        .subcommand(Command::new("licenses").about("Print the licenses for Vapor Trail and its bundled prices"))
}

pub fn main<I, T>(argv: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let args = match command().try_get_matches_from(argv) {
        Ok(args) => args,
        Err(error) => {
            let _ = error.print();
            return error.exit_code();
        }
    };
    let stdin = std::io::stdin().lock();
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let result = match args.subcommand() {
        None if args.get_flag("version") => writeln!(out, "vapor-trail {VERSION}").map_err(Into::into),
        Some(("chapters", opts)) => crate::chapters::read(stdin, &mut out, opts.get_one::<u32>("expand").copied()),
        Some(("helper-receipt", _)) => crate::pricing::helper_receipt(stdin, &mut out),
        Some(("licenses", _)) => write!(
            out,
            "{}\n{}",
            include_str!("../LICENSE"),
            include_str!("../reference/LICENSE.models.dev")
        )
        .map_err(Into::into),
        _ => return 2,
    };
    match result.and_then(|()| out.flush().map_err(Into::into)) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("trail: {error}");
            1
        }
    }
}
