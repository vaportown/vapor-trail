// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Install a verified release binary and optionally enable incremental indexing.

use crate::error::{value, Result};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const LABEL: &str = "town.vapor.trail.index";
/// Present in every Rust release so an upgrade can recognize its own prior install.
pub const MARKER: &str = "vapor-trail executable identity: town.vapor.trail";

/// Kept in the binary as data: a string used only as a search needle can be optimized away.
#[used]
static EMBEDDED_MARKER: [u8; MARKER.len()] = {
    let mut out = [0u8; MARKER.len()];
    let bytes = MARKER.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        out[i] = bytes[i];
        i += 1;
    }
    out
};

pub struct InstallArgs {
    pub sha256: String,
    pub prefix: Option<String>,
    pub background: bool,
}

fn atomic(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let (name, mut file) = crate::index::temp_file(parent, ".trail-install-")?;
    let result = (|| -> Result<()> {
        file.write_all(data)?;
        file.sync_all()?;
        fs::set_permissions(&name, fs::Permissions::from_mode(mode))?;
        drop(file);
        fs::rename(&name, path)?;
        Ok(())
    })();
    if name.exists() {
        let _ = fs::remove_file(&name);
    }
    result
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// A prior Vapor Trail install: this Rust binary, or the 0.1 Python zipapp.
fn ours(data: &[u8]) -> bool {
    let zipapp = data.starts_with(b"#!/usr/bin/env python3\n") && contains(data, b"trail/cli.py");
    zipapp || contains(data, std::hint::black_box(&EMBEDDED_MARKER[..]))
}

/// Returns the installed path, and whether it replaced other bytes of Trail's.
pub fn verified_install(sha: &str, prefix: &Path) -> Result<(PathBuf, bool)> {
    let source = std::env::current_exe()?;
    let data = fs::read(&source)?;
    let digest: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    if digest != sha.to_lowercase() {
        return value("release checksum mismatch");
    }
    let target = prefix.join("bin").join("trail");
    if target.is_symlink() {
        return value("installation target is already a symlink; choose another prefix");
    }
    let mut replaced = false;
    if target.exists() {
        match fs::read(&target) {
            Ok(prior) if ours(&prior) => replaced = prior != data,
            _ => return value("existing executable belongs to another application"),
        }
    }
    atomic(&target, &data, 0o755)?;
    Ok((target, replaced))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn plist(cmd: &[String], path_env: &str) -> Vec<u8> {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n",
    );
    out.push_str(&format!(
        "\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>PATH</key>\n\t\t<string>{}</string>\n\t</dict>\n",
        xml_escape(path_env)
    ));
    out.push_str(&format!("\t<key>Label</key>\n\t<string>{LABEL}</string>\n"));
    out.push_str("\t<key>LowPriorityIO</key>\n\t<true/>\n\t<key>Nice</key>\n\t<integer>10</integer>\n");
    out.push_str("\t<key>ProcessType</key>\n\t<string>Background</string>\n\t<key>ProgramArguments</key>\n\t<array>\n");
    for arg in cmd {
        out.push_str(&format!("\t\t<string>{}</string>\n", xml_escape(arg)));
    }
    out.push_str("\t</array>\n\t<key>StartInterval</key>\n\t<integer>900</integer>\n</dict>\n</plist>\n");
    out.into_bytes()
}

fn run(program: &str, args: &[&str]) -> Result<()> {
    let status = Command::new(program).args(args).status()?;
    if !status.success() {
        return value(format!(
            "Command '{program} {}' returned non-zero exit status {}.",
            args.join(" "),
            status.code().unwrap_or(-1)
        ));
    }
    Ok(())
}

const DEFPATH: &str = "/bin:/usr/bin";

fn scheduled_command(target: &Path) -> Vec<String> {
    vec![crate::index::path_str(target), "sync".into()]
}

fn launch_agent() -> PathBuf {
    crate::index::home().join("Library/LaunchAgents").join(format!("{LABEL}.plist"))
}

fn launchd_domain() -> String {
    // SAFETY: getuid has no preconditions.
    format!("gui/{}", unsafe { libc::getuid() })
}

/// What launchd says about a job, or `None` when it is not loaded.
fn loaded_job(job: &str) -> Option<String> {
    let out = Command::new("launchctl").args(["print", job]).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Look five times a second until `done`, for at most `seconds`.
fn wait_until(seconds: u64, done: impl Fn() -> bool) -> bool {
    let started = Instant::now();
    while !done() {
        if started.elapsed() > Duration::from_secs(seconds) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    true
}

/// Reload the job this installer wrote for `target`, if it is loaded. launchd holds a job to the
/// signature its program had at login, so after an upgrade macOS can refuse the next run once and
/// file a crash report.
fn reload(target: &Path) -> Result<()> {
    let agent = launch_agent();
    let written = plist(&scheduled_command(target), DEFPATH);
    // `service` refuses a linked file, so leave its job loaded.
    if !cfg!(target_os = "macos") || agent.is_symlink() || !fs::read(agent).is_ok_and(|data| data == written) {
        return Ok(());
    }
    let job = format!("{}/{LABEL}", launchd_domain());
    // Nested sections have states of their own, one tab further in.
    let idle = || loaded_job(&job).is_none_or(|state| state.lines().any(|line| line == "\tstate = not running"));
    if !idle() {
        eprintln!("trail: waiting up to a minute for the current indexing run to finish");
        if !wait_until(60, idle) {
            eprintln!(
                "trail: the indexing run didn't end in time, so macOS can refuse the next one once. To prevent that, run `launchctl bootout {job}` after this run ends, then install again with --background"
            );
            return Ok(());
        }
    }
    if loaded_job(&job).is_none() {
        return Ok(());
    }
    // A run can start right before `bootout`. launchd then keeps the job until the run has ended.
    if run("launchctl", &["bootout", &job]).is_err() || !wait_until(25, || loaded_job(&job).is_none()) {
        return value(format!(
            "the program is installed, but launchd didn't unload its indexing job; run `launchctl bootout {job}`, then install again with --background"
        ));
    }
    service(target).or_else(|error| {
        value(format!(
            "the program is installed, but its indexing job isn't loaded; install again with --background to load it: {error}"
        ))
    })
}

pub fn service(target: &Path) -> Result<()> {
    let cmd = scheduled_command(target);
    if cfg!(target_os = "macos") {
        let path = launch_agent();
        let path_env = DEFPATH.to_owned();
        let label_line = format!("<key>Label</key>\n\t<string>{LABEL}</string>");
        if path.is_symlink() || (path.exists() && !contains(&fs::read(&path)?, label_line.as_bytes())) {
            return value("unexpected existing launch agent");
        }
        let domain = launchd_domain();
        let loaded = loaded_job(&format!("{domain}/{LABEL}")).is_some();
        let data = plist(&cmd, &path_env);
        if loaded && path.exists() && fs::read(&path)? == data {
            return Ok(());
        }
        if loaded {
            return value(format!(
                "loaded indexer configuration differs; let the current run finish, unload it with `launchctl bootout {domain}/{LABEL}`, then install again"
            ));
        }
        atomic(&path, &data, 0o600)?;
        run("launchctl", &["bootstrap", &domain, &crate::index::path_str(&path)])
    } else if cfg!(target_os = "linux") {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::index::home().join(".config"));
        let units = config.join("systemd/user");
        let escape = |arg: &str| -> Result<String> {
            if arg.contains(['\n', '\r', '\0']) {
                return value("invalid unit command path");
            }
            Ok(format!(
                "\"{}\"",
                arg.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%").replace('$', "$$")
            ))
        };
        let marker = "# Managed by Vapor Trail installer.\n";
        for suffix in [".service", ".timer"] {
            let destination = units.join(format!("{LABEL}{suffix}"));
            if destination.is_symlink() || (destination.exists() && !fs::read(&destination)?.starts_with(marker.as_bytes())) {
                return value("existing user unit belongs to another application");
            }
        }
        let exec = cmd.iter().map(|s| escape(s)).collect::<Result<Vec<_>>>()?.join(" ");
        atomic(
            &units.join(format!("{LABEL}.service")),
            format!("{marker}[Unit]\nDescription=Vapor Trail incremental index\n[Service]\nType=oneshot\nNice=10\nExecStart={exec}\n")
                .as_bytes(),
            0o600,
        )?;
        atomic(
            &units.join(format!("{LABEL}.timer")),
            format!("{marker}[Unit]\nDescription=Refresh the Vapor Trail index\n[Timer]\nOnStartupSec=2min\nOnUnitInactiveSec=15min\n[Install]\nWantedBy=timers.target\n").as_bytes(),
            0o600,
        )?;
        run("systemctl", &["--user", "daemon-reload"])?;
        run("systemctl", &["--user", "enable", "--now", &format!("{LABEL}.timer")])
    } else {
        value("background indexing requires macOS or systemd user timers")
    }
}

/// A scheduled indexer written by the Trail 0.1 installer, which ran the zipapp through python3.
fn stale_schedule() -> Option<String> {
    let home = crate::index::home();
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    [
        home.join("Library/LaunchAgents").join(format!("{LABEL}.plist")),
        config.join("systemd/user").join(format!("{LABEL}.service")),
    ]
    .into_iter()
    .find(|p| fs::read(p).is_ok_and(|data| contains(&data, b"python3") || contains(&data, b"/python")))
    .map(|p| crate::index::path_str(&p))
}

pub fn command(args: &InstallArgs, out: &mut dyn Write) -> Result<()> {
    let prefix = match &args.prefix {
        Some(p) => crate::index::expanduser(p),
        None => crate::index::home().join(".local"),
    };
    let prefix = crate::mission::resolve(&prefix);
    let (target, replaced) = verified_install(&args.sha256, &prefix)?;
    if replaced {
        reload(&target)?;
    }
    if args.background {
        service(&target)?;
    } else if let Some(job) = stale_schedule() {
        // A 0.1 schedule runs `python3 -I .../trail sync`, which fails on this binary.
        eprintln!("trail: {job} still starts Trail 0.1 with python3; rerun install with --background to switch it to this binary");
    }
    writeln!(
        out,
        "vapor-trail {} installed at {}",
        env!("CARGO_PKG_VERSION"),
        crate::index::path_str(&target)
    )?;
    Ok(())
}
