import json
import tempfile
import unittest
import io
from contextlib import redirect_stdout
from pathlib import Path

from trail import tasks
from trail.cli import main
from trail.index import open_db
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


class TaskCohorts(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.db = open_db(Path(root.name) / "state.db")
        self.addCleanup(self.db.close)
        tasks.schema(self.db)
        self.db.execute("INSERT INTO sources(src,harness,active) VALUES('s','codex',1)")

    def task(self, ident, outcome, exchanges, kind="feature"):
        self.db.execute(
            "INSERT INTO tasks(id,kind,outcome) VALUES(?,?,?)", (ident, kind, outcome)
        )
        self.db.executemany(
            "INSERT INTO task_exchanges VALUES(?,?)", [(ex, ident) for ex in exchanges]
        )

    def exchange(self, ident, begin, end, status="completed"):
        self.db.execute(
            "INSERT INTO exchanges(src,id,started,ended,status) VALUES('s',?,?,?,?)",
            (ident, begin, end, status),
        )

    def usage(self, exchange, ident, tokens=(0, 0, 0, 0), model="gpt-4o-mini"):
        self.db.execute(
            """INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method)
               VALUES('s',?,?,?,1,?,?,?,?,'receipt')""",
            (exchange, ident, model, *tokens),
        )

    def test_tokens_priced_subset_timing_and_unlinked_outcomes(self):
        self.task("accepted", "accepted", ["a", "b"])
        self.task("failure", "failed", ["c", "d"])
        self.task("unlinked", "failed", [])
        self.task("partial", "abandoned", ["e", "nofuel"])
        self.task("pending", "open", ["inflight"])
        self.task("other", "failed", [], "docs")
        for ex, start, end, status in [
            ("a", 20, 40, "completed"),
            ("b", 30, 70, "completed"),
            ("c", 1, 20, "completed"),
            ("d", 25, 70, "open"),
            ("e", 5, 15, "completed"),
            ("nofuel", 20, 30, "completed"),
        ]:
            self.exchange(ex, start, end, status)
        self.usage("a", "a1", (10, 6, 0, 4))
        self.usage("b", "b1", (10, 6, 0, 4))
        self.usage("c", "c1", (40, 18, 0, 12))
        self.usage(
            "d", "d1", (0, 0, 10, 0)
        )  # OpenAI write rate unavailable for this model.
        self.usage("e", "e1")
        report = tasks.task_estimate(self.db, "feature", 1)
        self.assertEqual(
            (report["outcomes_recorded"], report["accepted_outcomes"]), (4, 1)
        )
        self.assertEqual(
            (report["tasks_missing_usage"], report["incomplete_tasks"]), (2, 3)
        )
        (cohort,) = report["cohorts"]
        self.assertEqual(
            (
                cohort["completed_tasks"],
                cohort["fully_priced_tasks"],
                cohort["timed_tasks"],
            ),
            (2, 1, 1),
        )
        self.assertEqual(
            cohort["tokens"],
            {
                "input": {"p50": 30, "p90": 38},
                "cache_read": {"p50": 15, "p90": 17.4},
                "cache_write": {"p50": 5, "p90": 9},
                "output": {"p50": 10, "p90": 11.6},
            },
        )
        self.assertEqual(cohort["total_tokens"], {"p50": 60, "p90": 76})
        self.assertEqual(cohort["observed_span_seconds"], {"p50": 50, "p90": 50})
        self.assertEqual(cohort["observed_acceptance_share"], 0.5)
        self.assertEqual(cohort["within_budget_share"], 1)
        self.assertIsNone(cohort["observed_fuel_per_accepted_result"])

    def test_many_exchanges_cross_batch_boundary_and_unrelated_history_is_never_scanned(
        self,
    ):
        # Abort a read that scans unrelated rows. The budget is in SQLite VM instructions,
        # so it also exercises the regression when the selected kind is empty.
        background = [(str(i),) for i in range(7000)]
        self.db.executemany(
            "INSERT INTO exchanges(src,id,started,ended,status) VALUES('s',?,1,5,'completed')",
            background,
        )
        self.db.executemany(
            """INSERT INTO calls(src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,method)
            VALUES('s',?,?,'gpt-4o-mini',2,100,0,0,0,'receipt')""",
            [(x, x) for (x,) in background],
        )
        self.task("selected", "accepted", ["0"])
        self.db.set_progress_handler(lambda: 1, 5000)
        try:
            self.assertEqual(tasks.task_estimate(self.db, "unknown")["cohorts"], [])
            (cohort,) = tasks.task_estimate(self.db, "feature", 0)["cohorts"]
        finally:
            self.db.set_progress_handler(None, 0)
        self.assertEqual(cohort["within_budget_share"], 0)
        self.assertIsNotNone(cohort["observed_fuel_per_accepted_result"])
        self.task("multi", "accepted", [str(i) for i in range(1, 406)], "batch")
        self.usage("405", "multi-model", (0, 0, 0, 5), "unpriced")
        (many,) = tasks.task_estimate(self.db, "batch")["cohorts"]
        self.assertEqual(many["models"], ("gpt-4o-mini", "unpriced"))
        self.assertEqual(many["tokens"]["input"]["p50"], 40500)
        self.assertIsNone(many["historical_budget_p50"])
        self.assertEqual(many["timed_tasks"], 1)
