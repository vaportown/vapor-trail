//! Install a verified release binary and optionally enable incremental indexing.

use crate::error::{value, Result};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

pub fn verified_install(sha: &str, prefix: &Path) -> Result<PathBuf> {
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
    if target.exists() {
        match fs::read(&target) {
            Ok(prior) if ours(&prior) => {}
            _ => return value("existing executable belongs to another application"),
        }
    }
    atomic(&target, &data, 0o755)?;
    Ok(target)
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file() && fs::metadata(p).is_ok_and(|m| m.permissions().mode() & 0o111 != 0))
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

pub fn service(target: &Path) -> Result<()> {
    // First sync can read a large history. host-run is used on workstations where installed.
    let runner = which("host-run");
    let mut cmd: Vec<String> = match &runner {
        Some(r) => [
            crate::index::path_str(r).as_str(),
            "--mode=heavy",
            "--lane=compute",
            "--local",
            "--label=trail-history-index",
            "--",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect(),
        None => Vec::new(),
    };
    cmd.push(crate::index::path_str(target));
    cmd.push("sync".into());
    if cfg!(target_os = "macos") {
        let path = crate::index::home().join("Library/LaunchAgents").join(format!("{LABEL}.plist"));
        let path_env = match &runner {
            Some(r) => {
                let mut parts = vec![crate::index::path_str(r.parent().unwrap_or(Path::new("/")))];
                for p in DEFPATH.split(':') {
                    if !parts.iter().any(|x| x == p) {
                        parts.push(p.to_owned());
                    }
                }
                parts.join(":")
            }
            None => DEFPATH.to_owned(),
        };
        let label_line = format!("<key>Label</key>\n\t<string>{LABEL}</string>");
        if path.is_symlink() || (path.exists() && !contains(&fs::read(&path)?, label_line.as_bytes())) {
            return value("unexpected existing launch agent");
        }
        // SAFETY: getuid has no preconditions.
        let domain = format!("gui/{}", unsafe { libc::getuid() });
        let loaded = Command::new("launchctl")
            .args(["print", &format!("{domain}/{LABEL}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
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
    let target = verified_install(&args.sha256, &prefix)?;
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
