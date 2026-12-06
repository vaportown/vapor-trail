import hashlib
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from tools.install import LABEL, service, verified_install
from tools.package import build


class Distribution(unittest.TestCase):
    def test_installs_exact_bytes_and_preserves_foreign_executable(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            app = root / "bundle.pyz"
            build(app)
            sha = hashlib.sha256(app.read_bytes()).hexdigest()
            with self.assertRaises(ValueError):
                verified_install(app, "bad", root)
            path, version = verified_install(app, sha, root)
            self.assertEqual(path.read_bytes(), app.read_bytes())
            self.assertTrue(version.startswith("vapor-trail "))
            path.write_bytes(b"other executable")
            with self.assertRaises(ValueError):
                verified_install(app, sha, root)
            self.assertEqual(path.read_bytes(), b"other executable")

    def test_foreign_systemd_unit_is_preserved(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            units = root / "systemd/user"
            units.mkdir(parents=True)
            timer = units / (LABEL + ".timer")
            timer.write_bytes(b"foreign")
            with (
                patch.dict("os.environ", {"XDG_CONFIG_HOME": folder}),
                patch("sys.platform", "linux"),
            ):
                with self.assertRaises(ValueError):
                    service(root / "trail")
            self.assertEqual(timer.read_bytes(), b"foreign")
            self.assertFalse((units / (LABEL + ".service")).exists())
