"""Build a deterministic stand-alone executable zipapp from the reviewed tree."""

import argparse
from pathlib import Path
from zipfile import ZIP_STORED, ZipFile, ZipInfo


def build(destination):
    root = Path(__file__).resolve().parents[1]
    files = {
        "__main__.py": b"from trail.cli import main\nraise SystemExit(main())\n",
        "LICENSE": (root / "LICENSE").read_bytes(),
        "LICENSE.models.dev": (root / "reference/LICENSE.models.dev").read_bytes(),
    }
    for path in sorted((root / "trail").iterdir()):
        if path.suffix in (".py", ".json"):
            files["trail/" + path.name] = path.read_bytes()
    destination.parent.mkdir(parents=True, exist_ok=True)
    with destination.open("wb") as handle:
        handle.write(b"#!/usr/bin/env python3\n")
        with ZipFile(handle, "w", compression=ZIP_STORED) as archive:
            for name, data in sorted(files.items()):
                info = ZipInfo(name, (2026, 1, 1, 0, 0, 0))
                info.create_system = 3
                info.external_attr = 0o100644 << 16
                archive.writestr(info, data)
    destination.chmod(0o755)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    build(parser.parse_args().output)
