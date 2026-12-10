#!/usr/bin/env python3
# Copyright (c) 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Package a precompiled `trail` Rust binary into a PEP 427 Python binary wheel (.whl).

Zero external build dependencies: uses only Python's standard library (zipfile, hashlib, base64).
Installing the resulting wheel (`pip install vapor_trail-*.whl` or `uvx --from vapor-trail trail`)
places the `trail` binary directly on PATH via `.data/scripts/trail`.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import os
from pathlib import Path
import stat
import zipfile

TARGET_TO_WHEEL_TAG = {
    "aarch64-apple-darwin": "macosx_11_0_arm64",
    # The glibc binary needs glibc 2.39. The static musl binaries need no C library, so they
    # carry a musllinux tag and an old manylinux tag. On glibc 2.39 or later pip ranks the
    # manylinux_2_39 wheel first; on older glibc only the static wheel matches.
    "x86_64-unknown-linux-gnu": "manylinux_2_39_x86_64",
    "aarch64-unknown-linux-musl": "musllinux_1_2_aarch64.manylinux_2_17_aarch64.manylinux2014_aarch64",
    "x86_64-unknown-linux-musl": "musllinux_1_2_x86_64.manylinux_2_17_x86_64.manylinux2014_x86_64",
}


def urlsafe_sha256(data: bytes) -> tuple[str, int]:
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode("ascii")
    return f"sha256={digest}", len(data)


def build_metadata(version: str, readme_text: str) -> bytes:
    lines = [
        "Metadata-Version: 2.1",
        "Name: vapor-trail",
        f"Version: {version}",
        "Summary: Local coding agent transcript ledger pricing token cache tiers in cents and forecasting quota runway",
        "Home-page: https://vapor.town/studio#trail",
        "License: MIT",
        "Keywords: claude-code,codex,antigravity,ai-agents,token-usage,prompt-caching,vapor",
        "Requires-Python: >=3.8",
        "Classifier: Development Status :: 4 - Beta",
        "Classifier: Environment :: Console",
        "Classifier: Intended Audience :: Developers",
        "Classifier: License :: OSI Approved :: MIT License",
        "Classifier: Operating System :: MacOS :: MacOS X",
        "Classifier: Operating System :: POSIX :: Linux",
        "Classifier: Topic :: Software Development :: Quality Assurance",
        "Project-URL: Homepage, https://vapor.town/studio#trail",
        "Project-URL: Cost Calculator, https://vapor.town/tools/agent-cost-calculator",
        "Project-URL: Market Map, https://vapor.town/blog/measuring-ai-subscription-subsidies",
        "Project-URL: Documentation, https://vapor.town/docs/coding-agent-pricing-and-quotas",
        "Project-URL: Repository, https://github.com/vaportown/vapor-trail",
        "Project-URL: Issues, https://github.com/vaportown/vapor-trail/issues",
        "Description-Content-Type: text/markdown",
        "",
        readme_text.strip(),
        "",
    ]
    return "\n".join(lines).encode("utf-8")


def build_wheel_file(plat_tag: str) -> bytes:
    lines = [
        "Wheel-Version: 1.0",
        "Generator: vapor-trail-build-wheel",
        "Root-Is-Purelib: false",
    ]
    for tag in plat_tag.split("."):
        lines.append(f"Tag: py3-none-{tag}")
    lines.append("")
    return "\n".join(lines).encode("utf-8")


def write_deterministic_entry(zf: zipfile.ZipFile, arcname: str, payload: bytes, executable: bool = False) -> None:
    info = zipfile.ZipInfo(arcname, date_time=(2026, 12, 7, 0, 0, 0))
    info.compress_type = zipfile.ZIP_DEFLATED
    mode = 0o755 if executable else 0o644
    info.external_attr = (stat.S_IFREG | mode) << 16
    zf.writestr(info, payload, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, help="Path to compiled trail binary")
    parser.add_argument("--target", required=True, choices=sorted(TARGET_TO_WHEEL_TAG))
    parser.add_argument("--version", required=True, help="Crate version (e.g. 0.2.1)")
    parser.add_argument("--readme", default="README.md", help="Path to README.md")
    parser.add_argument("--license", default="LICENSE", help="Path to LICENSE")
    parser.add_argument("--out-dir", default="dist", help="Output directory")
    args = parser.parse_args()

    binary_bytes = Path(args.binary).read_bytes()
    readme_text = Path(args.readme).read_text(encoding="utf-8")
    license_bytes = Path(args.license).read_bytes()
    plat_tag = TARGET_TO_WHEEL_TAG[args.target]

    dist_name = f"vapor_trail-{args.version}"
    dist_info = f"{dist_name}.dist-info"
    data_scripts = f"{dist_name}.data/scripts"
    wheel_name = f"{dist_name}-py3-none-{plat_tag}.whl"

    os.makedirs(args.out_dir, exist_ok=True)
    out_path = Path(args.out_dir) / wheel_name

    entries: list[tuple[str, bytes, bool]] = [
        (f"{data_scripts}/trail", binary_bytes, True),
        (f"{dist_info}/LICENSE", license_bytes, False),
        (f"{dist_info}/METADATA", build_metadata(args.version, readme_text), False),
        (f"{dist_info}/WHEEL", build_wheel_file(plat_tag), False),
    ]

    record_lines: list[str] = []
    for arcname, payload, _ in entries:
        digest, size = urlsafe_sha256(payload)
        record_lines.append(f"{arcname},{digest},{size}")
    record_arc = f"{dist_info}/RECORD"
    record_lines.append(f"{record_arc},,")
    record_bytes = ("\n".join(record_lines) + "\n").encode("utf-8")

    with zipfile.ZipFile(out_path, "w") as zf:
        for arcname, payload, executable in entries:
            write_deterministic_entry(zf, arcname, payload, executable=executable)
        write_deterministic_entry(zf, record_arc, record_bytes, executable=False)

    print(out_path)


if __name__ == "__main__":
    main()
