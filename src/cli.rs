// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The `trail` command line: the same verbs, flags, output, and exit codes as Trail 0.1.

use crate::error::{value, Error, Result};
use crate::index::{self, ExportArgs, Filters, SyncArgs, SyncOptions};
#[cfg(unix)]
use crate::install;
use crate::py::{self, object};
use crate::{approvals, badge, mission, plans, quota, status, tasks};
use clap::{Arg, ArgAction, ArgMatches, Command};
use rusqlite::Connection;
use serde_json::Value;
use std::io::{Read, Write};
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const LICENSE: &str = include_str!("../LICENSE");
const LICENSE_MODELS_DEV: &str = include_str!("../reference/LICENSE.models.dev");

/// `json.loads` for a byte payload.
pub fn loads(raw: &[u8]) -> Result<Value> {
    let text = std::str::from_utf8(raw).map_err(|e| Error::Value(e.to_string()))?;
    Ok(serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text))?)
}

pub fn database_path() -> String {
    if let Some(db) = std::env::var_os("TRAIL_DB").filter(|v| !v.is_empty()) {
        return index::path_str(&index::expanduser(&db.to_string_lossy()));
    }
    let data = match std::env::var_os("XDG_DATA_HOME") {
        Some(d) => index::normalize(Path::new(&d)),
        None => index::home().join(".local/share"),
    };
    index::path_str(&index::normalize(&data.join("vapor-trail").join("trail.sqlite3")))
}

/// Python's `int(text)` for a command-line argument.
fn python_digits(text: &str) -> Option<String> {
    let t = py::strip(text);
    let (sign, body) = match t.as_bytes().first() {
        Some(b'+') => ("", &t[1..]),
        Some(b'-') => ("-", &t[1..]),
        _ => ("", t),
    };
    let b = body.as_bytes();
    if b.is_empty() || b[0] == b'_' || b[b.len() - 1] == b'_' || body.contains("__") {
        return None;
    }
    Some(format!("{sign}{}", body.replace('_', "")))
}

pub fn parse_int(text: &str) -> std::result::Result<i64, String> {
    python_digits(text)
        .filter(|d| d.trim_start_matches('-').bytes().all(|c| c.is_ascii_digit()))
        .and_then(|d| d.parse().ok())
        .ok_or_else(|| format!("invalid int value: {}", py::repr_str(text)))
}

/// Python's `float(text)`.
pub fn parse_float(text: &str) -> std::result::Result<f64, String> {
    let t = py::strip(text);
    let lower = t.to_ascii_lowercase();
    let bare = lower.trim_start_matches(['+', '-']);
    let named = matches!(bare, "inf" | "infinity" | "nan");
    let digits_ok = |s: &str| {
        let parts: Vec<&str> = s.split(|c: char| !c.is_ascii_digit() && c != '_').collect();
        parts.iter().all(|p| !p.starts_with('_') && !p.ends_with('_') && !p.contains("__"))
    };
    let parsed = if named {
        lower.parse::<f64>().ok()
    } else if t.bytes().all(|c| c.is_ascii_digit() || b"+-.eE_".contains(&c)) && digits_ok(t) {
        t.replace('_', "").parse::<f64>().ok()
    } else {
        None
    };
    parsed.ok_or_else(|| format!("invalid float value: {}", py::repr_str(text)))
}

fn finite_number(text: &str) -> std::result::Result<f64, String> {
    let n = parse_float(text).map_err(|_| "expected a number".to_owned())?;
    if !n.is_finite() || n < 0.0 {
        return Err("expected a finite, nonnegative number".into());
    }
    Ok(n)
}

fn opt(name: &'static str) -> Arg {
    Arg::new(name).long(name).action(ArgAction::Set).allow_negative_numbers(true)
}

fn flag(name: &'static str) -> Arg {
    Arg::new(name).long(name).action(ArgAction::SetTrue)
}

fn many(name: &'static str) -> Arg {
    Arg::new(name).long(name).action(ArgAction::Append).allow_negative_numbers(true)
}

fn providers() -> [&'static str; crate::index::ALL_PROVIDERS.len()] {
    crate::index::ALL_PROVIDERS.map(|(_, p)| p)
}

fn sub(name: &'static str, about: &'static str) -> Command {
    Command::new(name).about(about).args_override_self(true).infer_long_args(true)
}

pub fn command() -> Command {
    let filters = |c: Command| {
        c.arg(opt("since").value_name("YYYY-MM-DD"))
            .arg(opt("until").value_name("YYYY-MM-DD").help("exclusive UTC day"))
            .arg(opt("project"))
    };
    let cmd = Command::new("trail")
        .about("Local transcripts, model fuel and account forecasts")
        .disable_version_flag(true)
        .infer_long_args(true)
        .args_override_self(true)
        .arg(
            Arg::new("version")
                .long("version")
                .action(ArgAction::SetTrue)
                .help("show program's version number and exit"),
        )
        .arg(opt("db"))
        .subcommand(
            sub("bind-window", "Bind one verified native session lease to its payer")
                .arg(opt("provider").required(true).value_parser(providers()))
                .arg(opt("session").required(true).help("native session ID"))
                .arg(opt("account").required(true).help("opaque verified payer key"))
                .arg(opt("from").required(true).value_parser(parse_float).help("inclusive Unix seconds"))
                .arg(opt("until").required(true).value_parser(parse_float).help("exclusive Unix seconds")),
        )
        .subcommand(
            sub("sync", "Incrementally index local native agent transcripts")
                .arg(many("codex").value_name("PATH"))
                .arg(many("claude").value_name("PATH"))
                .arg(many("agy").value_name("PATH"))
                .arg(
                    many("grok")
                        .value_name("PATH")
                        .help("Grok Build sessions directory or one session’s meta.json"),
                )
                .arg(flag("rebuild").help("replay selected sources with the current parser"))
                .arg(flag("include-text").help("retain local human prompts and terminal answers for selected sources"))
                .arg(opt("account").help("explicit verified payer alias for a single private source"))
                .arg(opt("project").help("explicit project alias for a single source")),
        )
        .subcommand(
            sub("show", "Show one exchange with per-call metering and tool timing")
                .arg(Arg::new("id").required(true).allow_negative_numbers(true))
                .arg(flag("include-text").help("read private prompt and final locally, without saving new text"))
                .arg(opt("source").help("native indexed transcript file, located automatically in standard roots otherwise")),
        )
        .subcommand(sub("summary-attachment", "Read one attachment from a verified local turn"))
        .subcommand(sub("summary-verify", "Verify an ordered prefix of protected native turn revisions"))
        .subcommand(sub(
            "summary-input",
            "Read one verified finished parent turn for a local summary producer",
        ))
        .subcommand(sub(
            "history-documents",
            "Read selected local human prompts for search from a JSON request on stdin",
        ))
        .subcommand(
            filters(sub("list", "Page through indexed exchanges"))
                .arg(opt("limit").value_parser(parse_int).default_value("25"))
                .arg(opt("after").help("exclusive exchange cursor returned as next")),
        )
        .subcommand(
            filters(sub("export", "Export private exchanges or aggregate receipts"))
                .arg(opt("format").value_parser(["buildlog", "exchanges"]).default_value("buildlog"))
                .arg(opt("scope").help("strictly reviewed project capture manifest"))
                .arg(opt("output").short('o').help("atomic destination; stdout if omitted"))
                .arg(flag("include-text").help("include opted-in private text for exchanges only")),
        )
        .subcommand(
            sub("plan", "confirm a subscription SKU for a payer as of a date")
                .arg(opt("account").required(true))
                .arg(opt("provider").required(true).value_parser(providers()))
                .arg(opt("sku").required(true))
                .arg(
                    opt("at")
                        .value_parser(parse_int)
                        .help("effective UTC Unix timestamp, defaults to now"),
                ),
        )
        .subcommand(sub(
            "accounts",
            "list observed plans, quota windows and unattributed native readings",
        ))
        .subcommand(
            sub(
                "quota-windows",
                "list each verified quota window with the priced usage bound to its account",
            )
            .arg(
                opt("since")
                    .value_parser(parse_int)
                    .help("UTC Unix timestamp; list whole windows whose last reading is at or after it"),
            ),
        )
        .subcommand(
            sub("meter", "record a provider quota observation")
                .arg(opt("account").required(true))
                .arg(opt("provider").required(true).value_parser(providers()))
                .arg(opt("bucket").required(true))
                .arg(opt("used").required(true).value_parser(finite_number))
                .arg(opt("reset").required(true).value_parser(parse_int))
                .arg(opt("at").value_parser(parse_int))
                .arg(opt("plan")),
        )
        .subcommand(
            sub("forecast", "estimate quota runway and test a proposed budget")
                .arg(opt("account").required(true))
                .arg(opt("fuel").value_parser(finite_number))
                .arg(opt("as-of").value_parser(parse_int))
                .arg(opt("bucket"))
                .arg(opt("model").help("exact model for public reference and calibrated token mixes"))
                .arg(
                    opt("mix")
                        .num_args(4)
                        .value_parser(parse_int)
                        .value_names(["INPUT", "READ", "WRITE", "OUTPUT"]),
                ),
        )
        .subcommand(
            sub("fuel", "report token classes, priced fuel, and pricing coverage")
                .arg(opt("account"))
                .arg(opt("exchange"))
                .arg(opt("task"))
                .arg(opt("month").help("UTC calendar month, YYYY-MM"))
                .arg(opt("fee").value_parser(finite_number).help("actual monthly fee in USD")),
        )
        .subcommand(
            sub("task", "group exchange receipts and record an outcome")
                .arg(Arg::new("id").required(true).allow_negative_numbers(true))
                .arg(opt("kind"))
                .arg(many("exchange"))
                .arg(opt("budget").value_parser(finite_number))
                .arg(opt("outcome").value_parser(["open", "accepted", "failed", "abandoned"]))
                .arg(opt("evidence").help("private receipt, e.g. a merged PR URL")),
        )
        .subcommand(
            sub(
                "estimate",
                "estimate task tokens, fuel, elapsed time, and acceptance from recorded outcomes",
            )
            .arg(opt("kind").required(true))
            .arg(opt("budget").value_parser(finite_number))
            .arg(flag("validate-fuel").help("check earlier fuel estimates against later tasks of this kind")),
        )
        .subcommand(
            sub(
                "work-comparison",
                "compare matched work using indexed usage and an external output check",
            )
            .subcommand_required(true)
            .subcommand(
                sub("import", "record a comparison batch from standard input").after_long_help(include_str!("work_comparison/guide.md")),
            )
            .subcommand(sub("show", "show saved outcomes, Fuel, and measurement coverage").arg(Arg::new("id").required(true))),
        )
        .subcommand(sub("turn-fuel", "compare a turn with earlier measured turns").arg(Arg::new("exchange").required(true)))
        .subcommand(sub("baseline", "show dated public plan/model measurements"))
        .subcommand(
            sub("price-references", "list model IDs for a provider from local rate tables")
                .arg(opt("provider").required(true).value_parser(providers())),
        )
        .subcommand(
            sub(
                "helper-receipt",
                "Price a model worker result from standard input without saving it",
            )
            .arg(flag("batch").help("Read a JSON array of 1 to 192 reports (64 KiB total) and return receipts in order")),
        )
        .subcommand(
            sub("mission-receipt", "price the native sessions from one Mission pass")
                .arg(flag("live").help("report observed_microfuel so far, including open turns, without settling the pass")),
        )
        .subcommand(
            sub("status", "show local activity, modeled fuel and measurement coverage")
                .arg(opt("since").help("inclusive UTC date, defaults to seven days ago"))
                .arg(flag("json")),
        )
        .subcommand(
            sub("badge", "render a zero-prompt-byte GitHub README SVG scorecard snippet")
                .arg(opt("days").value_parser(parse_int).default_value("30"))
                .arg(opt("fee").value_parser(finite_number).default_value("200"))
                .arg(opt("theme").value_parser(["dark", "paper"]).default_value("dark"))
                .arg(flag("markdown").help("print Markdown snippet ready for README.md"))
                .arg(flag("json")),
        );
    #[cfg(unix)]
    let cmd = cmd.subcommand(sub(
        "refresh-prices",
        "fetch the latest models.dev reference rates into the local cache",
    ));
    let cmd = cmd
        .subcommand(sub(
            "licenses",
            "print the licenses for Vapor Trail and its bundled models.dev prices",
        ))
        .subcommand(
            sub(
                "chapters",
                "Read turn summaries from stdin or recorded activity from one indexed session",
            )
            .arg(
                opt("source-key")
                    .requires("current-completion")
                    .help("require the exact registered native source identity"),
            )
            .arg(
                flag("current-completion")
                    .requires("from-session")
                    .conflicts_with_all(["expand", "verify-digests", "completion-only"])
                    .help("read a successful completion only for the newest native turn"),
            )
            .arg(
                flag("completion-only")
                    .requires("from-session")
                    .conflicts_with_all(["expand", "verify-digests"])
                    .help("read the latest successful turn identity and native completion time"),
            )
            .arg(
                flag("verify-digests")
                    .requires("from-session")
                    .help("read supplied summaries from stdin and verify their exchange IDs"),
            )
            .arg(
                opt("from-session")
                    .value_name("SESSION_ID")
                    .help("summarize indexed activity for this parent session"),
            )
            .arg(
                opt("expand")
                    .value_name("FIRST_TURN")
                    .value_parser(clap::value_parser!(u32))
                    .help("include the turn summaries in this chapter"),
            ),
        )
        .subcommand(
            sub("session-waits", "measure recorded approval waits for one wrapper session")
                .arg(opt("session").required(true).help("Vapor wrapper session ID"))
                .arg(
                    flag("events-page")
                        .requires_all(["host", "log", "after"])
                        .help("read one saved host event page from stdin"),
                )
                .arg(opt("host").requires("events-page").help("expected host of the saved event page"))
                .arg(
                    opt("log")
                        .requires("events-page")
                        .help("expected log identity of the saved event page"),
                )
                .arg(
                    opt("after")
                        .requires("events-page")
                        .value_parser(clap::value_parser!(u64))
                        .help("original page cursor"),
                ),
        )
        .subcommand(sub("meter-batch", "record a JSON array of account observations from stdin"))
        .subcommand(
            sub("record-approvals", "record a JSON array of Vapor approval records from stdin")
                .arg(flag("include-text").help("keep the command, reasons, and folder; metadata only without it")),
        )
        .subcommand(
            sub("approvals", "list Vapor approval requests as vapor.approval trail events")
                .arg(opt("session").help("Vapor session ID"))
                .arg(flag("all").help("every recorded state, not only the latest")),
        );
    #[cfg(unix)]
    let cmd = cmd.subcommand(
        sub("install", "install this verified release binary and optionally schedule indexing")
            .arg(opt("sha256").required(true).help("trusted release asset digest"))
            .arg(opt("prefix").help("installation prefix, defaults to ~/.local"))
            .arg(flag("background").help("schedule metadata-only indexing every 15 minutes")),
    );
    cmd.subcommand(
        sub(
            "parity-call",
            "call one library function with JSON arguments from stdin (test harness)",
        )
        .hide(true)
        .arg(Arg::new("function").required(true)),
    )
}

fn s(m: &ArgMatches, k: &str) -> Option<String> {
    m.get_one::<String>(k).cloned()
}

fn strings(m: &ArgMatches, k: &str) -> Vec<String> {
    m.get_many::<String>(k).map(|v| v.cloned().collect()).unwrap_or_default()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn print(out: &mut dyn Write, v: &Value) -> Result<()> {
    writeln!(out, "{}", py::report_json(v))?;
    Ok(())
}

fn meter_batch(db: &Connection, out: &mut dyn Write) -> Result<()> {
    let mut payload = Vec::new();
    std::io::stdin().lock().take(1_048_577).read_to_end(&mut payload)?;
    if payload.len() > 1_048_576 {
        return value("meter batch exceeds 1 MiB");
    }
    let rows = loads(&payload)?;
    let rows = match rows.as_array() {
        Some(r) if r.len() <= 4096 => r,
        _ => return value("expected an array of at most 4096 meter observations"),
    };
    // Validate and commit the entire refresh together.
    db.execute_batch("SAVEPOINT meter_batch")?;
    let result = (|| -> Result<()> {
        for r in rows {
            let provider = r
                .as_object()
                .and_then(|m| m.get("provider"))
                .and_then(Value::as_str)
                .filter(|p| crate::index::known_provider(p));
            let (Some(m), Some(provider)) = (r.as_object(), provider) else {
                return value("unknown provider");
            };
            let get = |k: &str| m.get(k).ok_or_else(|| Error::Key(k.to_owned()));
            quota::record(
                db,
                get("account")?,
                provider,
                get("bucket")?,
                get("used")?,
                get("reset")?,
                get("at")?,
                m.get("plan"),
            )?;
        }
        Ok(())
    })();
    if result.is_err() {
        db.execute_batch("ROLLBACK TO meter_batch")?;
    }
    db.execute_batch("RELEASE meter_batch")?;
    result?;
    print(out, &object([("recorded", Value::from(rows.len()))]))
}

fn run(name: &str, m: &ArgMatches, db: &Connection, out: &mut dyn Write) -> Result<()> {
    let filters = || Filters {
        since: s(m, "since"),
        until: s(m, "until"),
        project: s(m, "project"),
    };
    match name {
        "bind-window" => index::bind_window(
            db,
            m.get_one::<String>("provider").unwrap(),
            m.get_one::<String>("session").unwrap(),
            m.get_one::<String>("account").unwrap(),
            *m.get_one::<f64>("from").unwrap(),
            *m.get_one::<f64>("until").unwrap(),
            out,
        ),
        "sync" => index::cmd_sync_with_grok(
            db,
            &SyncArgs {
                codex: strings(m, "codex"),
                claude: strings(m, "claude"),
                agy: strings(m, "agy"),
                rebuild: m.get_flag("rebuild"),
                include_text: m.get_flag("include-text"),
                account: s(m, "account"),
                project: s(m, "project"),
            },
            &strings(m, "grok"),
            out,
        ),
        "show" => index::cmd_show(
            db,
            m.get_one::<String>("id").unwrap(),
            m.get_flag("include-text"),
            s(m, "source").as_deref(),
            out,
        ),
        "list" => index::cmd_list(db, &filters(), *m.get_one::<i64>("limit").unwrap(), s(m, "after").as_deref(), out),
        "summary-verify" => crate::chapters::input::verify(db, std::io::stdin().lock(), out),
        "summary-attachment" => crate::chapters::input::attachment(db, std::io::stdin().lock(), out),
        "summary-input" => crate::chapters::input::read(db, std::io::stdin().lock(), out),
        "history-documents" => crate::history::read(db, std::io::stdin().lock(), out),
        "export" => index::cmd_export(
            db,
            &ExportArgs {
                filters: filters(),
                format: s(m, "format").unwrap_or_default(),
                scope: s(m, "scope"),
                output: s(m, "output"),
                include_text: m.get_flag("include-text"),
            },
            out,
        ),
        "plan" => {
            let at = m.get_one::<i64>("at").copied().unwrap_or_else(now);
            db.execute_batch("BEGIN IMMEDIATE")?;
            let sources = quota::meter_sources(db)?;
            let confirmed = plans::confirm(
                db,
                &sources,
                m.get_one::<String>("account").unwrap(),
                m.get_one::<String>("provider").unwrap(),
                m.get_one::<String>("sku").unwrap(),
                at,
            );
            match confirmed {
                Ok(()) => db.execute_batch("COMMIT")?,
                Err(e) => {
                    let _ = db.execute_batch("ROLLBACK");
                    return Err(e);
                }
            }
            print(out, &object([("confirmed", Value::Bool(true))]))
        }
        "accounts" => print(out, &quota::accounts(db)?),
        "quota-windows" => print(out, &crate::quota_windows::windows(db, m.get_one::<i64>("since").copied())?),
        "meter" => {
            let at = m.get_one::<i64>("at").copied().unwrap_or_else(now);
            // Python's sqlite3 opened an implicit transaction before the insert.
            db.execute_batch("BEGIN")?;
            quota::record(
                db,
                &Value::String(s(m, "account").unwrap()),
                m.get_one::<String>("provider").unwrap(),
                &Value::String(s(m, "bucket").unwrap()),
                &py::float_value(*m.get_one::<f64>("used").unwrap()),
                &Value::from(*m.get_one::<i64>("reset").unwrap()),
                &Value::from(at),
                s(m, "plan").map(Value::String).as_ref(),
            )?;
            print(out, &object([("recorded", Value::Bool(true))]))
        }
        "forecast" => {
            let mix: Option<Vec<i64>> = m.get_many::<i64>("mix").map(|v| v.copied().collect());
            let model = s(m, "model");
            if let Some(mix) = &mix {
                if model.as_deref().is_none_or(str::is_empty) || mix.iter().min().copied().unwrap_or(0) < 0 {
                    return value("a token mix needs an exact model and nonnegative counts");
                }
            }
            let mix = mix.map(|v| [v[0], v[1], v[2], v[3]]);
            let result = quota::forecast(
                db,
                m.get_one::<String>("account").unwrap(),
                m.get_one::<f64>("fuel").copied(),
                m.get_one::<i64>("as-of").copied(),
                s(m, "bucket").as_deref(),
                model.as_deref(),
                mix,
            )?;
            print(out, &result)
        }
        "fuel" => {
            let report = tasks::report(
                db,
                &tasks::ReportArgs {
                    account: s(m, "account"),
                    exchange_id: s(m, "exchange"),
                    task: s(m, "task"),
                    month: s(m, "month"),
                    fee: m.get_one::<f64>("fee").copied(),
                },
            )?;
            writeln!(out, "{}", py::usage_json(&report))?;
            Ok(())
        }
        "task" => print(
            out,
            &tasks::assign(
                db,
                &tasks::AssignArgs {
                    id: s(m, "id").unwrap(),
                    kind: s(m, "kind"),
                    exchange: strings(m, "exchange"),
                    budget: m.get_one::<f64>("budget").copied(),
                    outcome: s(m, "outcome"),
                    evidence: s(m, "evidence"),
                },
            )?,
        ),
        "estimate" => {
            // Keep task links, terminal timings and receipts from the same index snapshot.
            db.execute_batch("BEGIN")?;
            print(
                out,
                &tasks::estimate_with_validation(
                    db,
                    m.get_one::<String>("kind").unwrap(),
                    m.get_one::<f64>("budget").copied(),
                    m.get_flag("validate-fuel"),
                )?,
            )
        }
        "chapters" if m.get_flag("completion-only") || m.get_flag("current-completion") => crate::chapters::completion::read(
            db,
            m.get_one::<String>("from-session").unwrap(),
            m.get_flag("current-completion"),
            m.get_one::<String>("source-key").map(String::as_str),
            out,
        ),
        "chapters" => crate::chapters::indexed::read(
            db,
            m.get_one::<String>("from-session").unwrap(),
            m.get_flag("verify-digests").then(|| std::io::stdin().lock()),
            m.get_one::<u32>("expand").copied(),
            out,
        ),
        "work-comparison" => match m.subcommand() {
            Some(("import", _)) => print(out, &crate::work_comparison::import(db, std::io::stdin().lock())?),
            Some(("show", sub)) => print(out, &crate::work_comparison::show(db, sub.get_one::<String>("id").unwrap())?),
            _ => value("expected import or show"),
        },
        "session-waits" => print(out, &crate::session_waits::trail(db, m.get_one::<String>("session").unwrap())?),
        "turn-fuel" => print(out, &crate::turn_fuel::compare(db, m.get_one::<String>("exchange").unwrap())?),
        "baseline" => print(out, &crate::pricing::benchmarks()),
        "mission-receipt" if m.get_flag("live") => mission::live_command(db, out),
        "mission-receipt" => mission::command(db, out),
        "status" => status::display(db, s(m, "since").as_deref(), m.get_flag("json"), out),
        "badge" => badge::command(
            db,
            &badge::BadgeArgs {
                days: *m.get_one::<i64>("days").unwrap(),
                fee: *m.get_one::<f64>("fee").unwrap(),
                theme: s(m, "theme").unwrap_or_else(|| "dark".into()),
                json: m.get_flag("json"),
            },
            out,
        ),
        "meter-batch" => meter_batch(db, out),
        "record-approvals" => {
            let mut payload = Vec::new();
            std::io::stdin().lock().take(1_048_577).read_to_end(&mut payload)?;
            print(out, &approvals::record(db, &payload, m.get_flag("include-text"))?)
        }
        "approvals" => print(out, &approvals::list(db, s(m, "session").as_deref(), m.get_flag("all"))?),
        other => value(format!("unknown command: {other}")),
    }
}

/// Run the command line and return the process exit status.
pub fn main<I, T>(argv: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let mut argv: Vec<std::ffi::OsString> = argv.into_iter().map(Into::into).collect();
    if argv.len() <= 1 {
        argv.truncate(1);
        if argv.is_empty() {
            argv.push("trail".into());
        }
        argv.push("status".into());
    }
    let mut cmd = command();
    let matches = match cmd.try_get_matches_from_mut(argv) {
        Ok(m) => m,
        Err(e) => {
            let _ = e.print();
            return e.exit_code();
        }
    };
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    if matches.get_flag("version") {
        let _ = writeln!(out, "vapor-trail {VERSION}");
        let _ = out.flush();
        return 0;
    }
    let Some((name, sub)) = matches.subcommand() else {
        let e = cmd.error(
            clap::error::ErrorKind::MissingSubcommand,
            "the following arguments are required: command",
        );
        let _ = e.print();
        return 2;
    };
    #[cfg(unix)]
    // SAFETY: umask has no preconditions.
    unsafe {
        libc::umask(0o077);
    }
    let result = if name == "licenses" {
        write!(out, "{}\n{}", LICENSE, LICENSE_MODELS_DEV).map_err(Error::from)
    } else if name == "refresh-prices" {
        #[cfg(unix)]
        {
            let db_path = s(&matches, "db")
                .map(|p| index::normalize(Path::new(&p)))
                .unwrap_or_else(|| PathBuf::from(database_path()));
            crate::pricing::refresh_rates_cache_for_db(5, Some(&db_path)).and_then(|report| print(&mut out, &report))
        }
        #[cfg(windows)]
        {
            unreachable!("Unix-only command")
        }
    } else if name == "session-waits" && sub.get_flag("events-page") {
        crate::session_waits::host(
            std::io::stdin().lock(),
            sub.get_one::<String>("session").unwrap(),
            sub.get_one::<String>("host").unwrap(),
            sub.get_one::<String>("log").unwrap(),
            *sub.get_one::<u64>("after").unwrap(),
        )
        .and_then(|report| print(&mut out, &report))
    } else if name == "price-references" {
        let provider = sub.get_one::<String>("provider").expect("required provider");
        print(&mut out, &serde_json::json!(crate::pricing::price_references(provider)))
    } else if name == "helper-receipt" {
        if sub.get_flag("batch") {
            crate::pricing::helper_receipts(std::io::stdin().lock(), &mut out)
        } else {
            crate::pricing::helper_receipt(std::io::stdin().lock(), &mut out)
        }
    } else if name == "chapters" && sub.get_one::<String>("from-session").is_none() {
        crate::chapters::read(std::io::stdin().lock(), &mut out, sub.get_one::<u32>("expand").copied())
    } else if name == "parity-call" {
        let path = s(&matches, "db").unwrap_or_else(database_path);
        parity_call(&path, sub.get_one::<String>("function").unwrap(), &mut out)
    } else if name == "install" {
        #[cfg(unix)]
        {
            install::command(
                &install::InstallArgs {
                    sha256: s(sub, "sha256").unwrap(),
                    prefix: s(sub, "prefix"),
                    background: sub.get_flag("background"),
                },
                &mut out,
            )
        }
        #[cfg(windows)]
        {
            unreachable!("Unix-only command")
        }
    } else {
        let path = s(&matches, "db")
            .map(|p| index::path_str(&index::normalize(Path::new(&p))))
            .unwrap_or_else(database_path);
        (|| -> Result<()> {
            if name == "session-waits" || (name == "work-comparison" && sub.subcommand_name() == Some("show")) {
                return run(name, sub, &index::open_report_db(&path)?, &mut out);
            }
            let db = index::open_db(&path)?;
            quota::schema(&db)?;
            tasks::schema(&db)?;
            run(name, sub, &db, &mut out)?;
            out.flush()?;
            if !db.is_autocommit() {
                db.execute_batch("COMMIT")?;
            }
            Ok(())
        })()
    };
    let flushed = out.flush();
    match result.and(flushed.map_err(Error::from)) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("trail: {e}");
            1
        }
    }
}

fn arg_str(a: &Value, k: &str) -> Option<String> {
    a.get(k).and_then(Value::as_str).map(str::to_owned)
}

/// Run one library function on an existing database, for the differential test harness.
fn parity_call(path: &str, function: &str, out: &mut dyn Write) -> Result<()> {
    // Keep parity tests deterministic against the bundled rates only.
    #[cfg(unix)]
    crate::pricing::disable_rates_cache();
    // A test hook that skips open_db's checks for non-Trail fixtures; refuse it outside the harness.
    if std::env::var_os("TRAIL_PARITY_HARNESS").is_none_or(|v| v != "1") {
        return value("parity-call is only available to the parity harness");
    }
    let raw = Connection::open(path)?;
    let id: i64 = raw.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    let db = if id == index::APPLICATION_ID {
        drop(raw);
        index::open_db(path)?
    } else {
        raw
    };
    let mut input = Vec::new();
    std::io::stdin().lock().read_to_end(&mut input)?;
    let a = loads(&input)?;
    let result = match function {
        "sync_file" => {
            let opts = SyncOptions {
                keep_text: a["keep_text"].as_bool().unwrap_or(false),
                account: arg_str(&a, "account"),
                project: arg_str(&a, "project"),
                rebuild: a["rebuild"].as_bool().unwrap_or(false),
                read_exchange: a["read_exchange"].as_array().map(|v| v.iter().map(py::str_of).collect()),
            };
            let harness = arg_str(&a, "harness").unwrap_or_default();
            let path = index::normalize(Path::new(&arg_str(&a, "path").unwrap_or_default()));
            let (state, count) = index::sync_file(&db, &harness, &path, &opts)?;
            Value::Array(vec![Value::String(state.into()), Value::from(count)])
        }
        "exchange_detail" => Value::Object(index::exchange_detail(
            &db,
            &arg_str(&a, "eid").unwrap_or_default(),
            a["include_text"].as_bool().unwrap_or(false),
        )?),
        "daily" => index::daily(
            &db,
            &Filters {
                since: arg_str(&a, "since"),
                until: arg_str(&a, "until"),
                project: arg_str(&a, "project"),
            },
        )?,
        "forecast" => {
            let mix = a["mix"].as_array().map(|v| {
                let n: Vec<i64> = v.iter().map(|x| x.as_i64().unwrap_or(0)).collect();
                [n[0], n[1], n[2], n[3]]
            });
            quota::forecast(
                &db,
                &arg_str(&a, "account").unwrap_or_default(),
                a["requested"].as_f64(),
                a["as_of"].as_i64(),
                arg_str(&a, "bucket").as_deref(),
                arg_str(&a, "model").as_deref(),
                mix,
            )?
        }
        "task_estimate" => tasks::task_estimate(&db, &arg_str(&a, "kind").unwrap_or_default(), a["limit"].as_f64())?,
        "scoped_export" => crate::buildlog::scoped_export(&db, &a["scope"])?,
        "receipt" => mission::receipt(&db, &a["manifest"])?,
        "summary" => Value::Object(status::summary(&db, a["since"].as_f64().unwrap_or(0.0))?),
        other => return value(format!("unknown parity function: {other}")),
    };
    let body = if function == "summary" {
        py::usage_json(&result)
    } else {
        py::report_json(&result)
    };
    writeln!(out, "{body}")?;
    out.flush()?;
    if !db.is_autocommit() {
        db.execute_batch("COMMIT")?;
    }
    Ok(())
}
