"""Install a verified release zipapp and optionally enable incremental indexing."""

import argparse
import hashlib
import io
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
from zipfile import BadZipFile, ZipFile

LABEL = "town.vapor.trail.index"


def atomic(path, data, mode):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as f:
        name = f.name
        try:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
            os.fchmod(f.fileno(), mode)
            f.close()
            os.replace(name, path)
        finally:
            if os.path.exists(name):
                os.unlink(name)


def verified_install(asset, sha, prefix):
    data = asset.read_bytes()
    if hashlib.sha256(data).hexdigest() != sha.lower():
        raise ValueError("release checksum mismatch")
    with ZipFile(io.BytesIO(data)) as archive:
        if "trail/cli.py" not in archive.namelist():
            raise ValueError("expected a Vapor Trail zipapp")
    with tempfile.TemporaryDirectory() as staging:
        checked = Path(staging) / "trail.pyz"
        checked.write_bytes(data)
        version = subprocess.check_output(
            [sys.executable, "-I", str(checked), "--version"], text=True
        ).strip()
    if not version.startswith("vapor-trail "):
        raise ValueError("unexpected release identity")
    target = prefix / "bin" / "trail"
    if target.is_symlink():
        raise ValueError(
            "installation target is already a symlink; choose another prefix"
        )
    if target.exists():
        try:
            with ZipFile(target) as prior:
                if "trail/cli.py" not in prior.namelist():
                    raise ValueError(
                        "existing executable belongs to another application"
                    )
        except (OSError, BadZipFile) as e:
            raise ValueError(
                "existing executable belongs to another application"
            ) from e
    atomic(target, data, 0o755)
    return target, version


def service(target):
    # First sync can read a large history. host-run is used on workstations where installed.
    runner = shutil.which("host-run")
    cmd = (
        [
            runner,
            "--mode=heavy",
            "--lane=compute",
            "--local",
            "--label=trail-history-index",
            "--",
        ]
        if runner
        else []
    ) + [sys.executable, "-I", str(target), "sync"]
    if sys.platform == "darwin":
        path = Path.home() / "Library/LaunchAgents" / (LABEL + ".plist")
        arguments = {
            "Label": LABEL,
            "ProgramArguments": cmd,
            "StartInterval": 900,
            "ProcessType": "Background",
            "Nice": 10,
            "LowPriorityIO": True,
            "EnvironmentVariables": {
                "PATH": os.pathsep.join(
                    dict.fromkeys(
                        [str(Path(runner).parent)] + os.defpath.split(os.pathsep)
                    )
                )
                if runner
                else os.defpath
            },
        }
        if path.is_symlink() or (
            path.exists() and plistlib.loads(path.read_bytes()).get("Label") != LABEL
        ):
            raise ValueError("unexpected existing launch agent")
        domain = "gui/" + str(os.getuid())
        loaded = (
            subprocess.run(
                ["launchctl", "print", domain + "/" + LABEL], capture_output=True
            ).returncode
            == 0
        )
        data = plistlib.dumps(arguments)
        if loaded and path.exists() and data == path.read_bytes():
            return
        if loaded:
            raise ValueError(
                "loaded indexer configuration differs; finish the current run and unload it before changing its schedule"
            )
        atomic(path, data, 0o600)
        subprocess.run(["launchctl", "bootstrap", domain, str(path)], check=True)
    elif sys.platform.startswith("linux"):
        units = (
            Path(os.getenv("XDG_CONFIG_HOME", str(Path.home() / ".config")))
            / "systemd/user"
        )

        def escape(arg):
            if any(c in arg for c in "\n\r\0"):
                raise ValueError("invalid unit command path")
            return (
                '"'
                + arg.replace("\\", "\\\\")
                .replace('"', '\\"')
                .replace("%", "%%")
                .replace("$", "$$")
                + '"'
            )

        marker = b"# Managed by Vapor Trail installer.\n"
        for suffix in (".service", ".timer"):
            destination = units / (LABEL + suffix)
            if destination.is_symlink() or (
                destination.exists() and not destination.read_bytes().startswith(marker)
            ):
                raise ValueError("existing user unit belongs to another application")
        atomic(
            units / (LABEL + ".service"),
            (
                marker.decode()
                + "[Unit]\nDescription=Vapor Trail incremental index\n[Service]\nType=oneshot\nNice=10\nExecStart="
                + " ".join(escape(s) for s in cmd)
                + "\n"
            ).encode(),
            0o600,
        )
        atomic(
            units / (LABEL + ".timer"),
            marker
            + b"[Unit]\nDescription=Refresh the Vapor Trail index\n[Timer]\nOnStartupSec=2min\nOnUnitInactiveSec=15min\n[Install]\nWantedBy=timers.target\n",
            0o600,
        )
        subprocess.run(["systemctl", "--user", "daemon-reload"], check=True)
        subprocess.run(
            ["systemctl", "--user", "enable", "--now", LABEL + ".timer"], check=True
        )
    else:
        raise ValueError("background indexing requires macOS or systemd user timers")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("asset", type=Path)
    parser.add_argument("--sha256", required=True, help="trusted release asset digest")
    parser.add_argument("--prefix", type=Path, default=Path.home() / ".local")
    parser.add_argument(
        "--background",
        action="store_true",
        help="schedule metadata-only indexing every 15 minutes",
    )
    args = parser.parse_args()
    target, version = verified_install(
        args.asset, args.sha256, args.prefix.expanduser().resolve()
    )
    if args.background:
        service(target)
    print(version + " installed at " + str(target))
