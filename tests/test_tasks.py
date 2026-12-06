import json
import tempfile
import unittest
import io
from contextlib import redirect_stdout
from pathlib import Path

from trail.cli import main
from trail.quota import active_durations


class HistoricalEstimates(unittest.TestCase):
    def test_unmeasured_failed_attempt_remains_visible(self):
        with tempfile.TemporaryDirectory() as root:
            base = ["--db", str(Path(root) / "state")]
            output = io.StringIO()
            with redirect_stdout(output):
                self.assertEqual(
                    main(
                        base + ["task", "fix-1", "--kind", "bug", "--outcome", "failed"]
                    ),
                    0,
                )
                self.assertEqual(main(base + ["estimate", "--kind", "bug"]), 0)
            self.assertEqual(
                json.loads(output.getvalue().splitlines()[-1])["incomplete_tasks"], 1
            )

    def test_concurrent_time_counted_once(self):
        self.assertEqual(
            active_durations([(0, 3600, 10)], [(0, 3600), (900, 1800)]), [10.0]
        )
