import contextlib
import io
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from trail.cli import main
from trail import calibration
from trail.index import open_db
from trail.pricing import price_call
from trail.quota import bucket_report, record


def charge(model="gpt-6.2-sol", provider="openai", **overrides):
    row = dict(
        model=model,
        provider=provider,
        input=100_000,
        cache_read=0,
        cache_write=0,
        output=10_000,
    )
    row.update(overrides)
    return price_call(row)


class Accounting(unittest.TestCase):
    def test_price(self):
        self.assertEqual(charge(), 30_000_000)
        self.assertEqual(charge("gpt-6.2-astra"), 120_000_000)
        self.assertEqual(charge(input=0, cache_read=100_000), 11_000_000)
        self.assertEqual(charge(input=272_001, output=0), 108_800_400)
        self.assertIsNone(charge(input=300_000, method="total_delta"))
        self.assertEqual(
            charge(input=300_000, output=0, method="last_call"), 120_000_000
        )
        self.assertIsNone(charge(model="some-new-model"))
        self.assertIsNone(charge(provider="google"))
        self.assertEqual(
            charge("gemini-4-neon-medium", "google"), charge("gemini-4-neon", "google")
        )
        self.assertIsNone(charge("gemini-4-neon-invented", "google"))
        self.assertIsNone(charge(input=None))

    def test_cache_replacement_and_reasoning_subset(self):
        self.assertEqual(
            charge(
                "claude-opus-5-5",
                "anthropic",
                input=0,
                output=0,
                cache_write=100_000,
                cache_write_1h=30_000,
            ),
            59_000_000,
        )
        self.assertEqual(charge(reasoning=9000), charge())
        self.assertIsNone(charge(cache_write_1h=1))

    def test_spans_and_outside_traffic(self):
        now = 1800000000
        reads = [
            dict(
                at=now + i * 30,
                used=i * 4,
                reset=now + 3600,
                provider="openai",
                plan="p",
                bucket="weekly",
            )
            for i in range(8)
        ]
        calls = [
            (now + i * 30 - 1, 4_000_000, "gpt-6.2-sol", (100, 0, 0, 100))
            for i in range(1, 7)
        ]
        info = bucket_report(reads, calls, now + 220, 10)
        self.assertEqual(info["unattributed_movement_pp"], 4)
        self.assertEqual(info["fit"], "yes")
        self.assertEqual(info["validation"]["spans"], 6)
        self.assertEqual(info["validation"]["held_out"], 3)
        self.assertEqual(bucket_fit(reads, calls, now + 220, 200), "no")
        self.assertEqual(bucket_fit(reads, calls, now + 4000, 10), "unknown")
        self.assertEqual(
            bucket_fit(
                [dict(r, bucket="group-fable-weekly") for r in reads],
                calls,
                now + 220,
                10,
            ),
            "unknown",
        )

    def test_model_fit_requires_diversity(self):
        samples = [
            (
                [1_000_000 * (1 + i % 4), 0, 0, 1_000_000 * (1 + i % 3)],
                (1 + i % 4) * 2 + (1 + i % 3) * 7,
                1.0,
            )
            for i in range(24)
        ]
        weights = calibration.coefficients(samples)
        self.assertAlmostEqual(weights["input"], 2, places=2)
        self.assertAlmostEqual(weights["output"], 7, places=2)
        self.assertIsNone(calibration.coefficients([([1, 2, 0, 0], 5, 1.0)] * 20))

    def test_meter_batch_is_atomic(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "db"
            first = dict(
                at=1000,
                used=4,
                reset=2000,
                provider="openai",
                account="A",
                bucket="weekly",
            )
            stdin = io.TextIOWrapper(
                io.BytesIO(json.dumps([first, dict(first, used=5)]).encode())
            )
            with patch("sys.stdin", stdin), contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(main(["--db", str(path), "meter-batch"]), 1)
            db = open_db(path)
            self.assertEqual(db.execute("SELECT count(*) FROM meters").fetchone()[0], 0)
            record(db, "A", "openai", "weekly", 4, 2000, 1000)
            record(db, "A", "openai", "weekly", 4, 2000, 1000)
            self.assertEqual(db.execute("SELECT count(*) FROM meters").fetchone()[0], 1)
            db.close()


def bucket_fit(*args):
    return bucket_report(*args)["fit"]


class AccountState(unittest.TestCase):
    def test_retains_expired_bucket_and_can_compare_fresh_window(self):
        from trail.quota import forecast, schema

        db = open_db(":memory:")
        schema(db)
        record(db, "P", "openai", "weekly", 20, 50000, 9000)
        record(db, "P", "openai", "primary", 40, 9500, 9000)
        result = forecast(db, "P", requested=20, as_of=10000)
        self.assertEqual(result["fit"], "unknown")
        states = {b["bucket"]: b["stale"] for b in result["buckets"]}
        self.assertEqual(states, {"primary": True, "weekly": False})
        db.close()

    def test_no_positive_recommendation_on_unqualified_data(self):
        reads = [
            dict(
                at=5000 + i * 30,
                used=4 * i,
                reset=8000,
                provider="openai",
                plan="p",
                bucket="weekly",
            )
            for i in range(4)
        ]
        calls = [
            (5000 + 30 * i, 4_000_000, "gpt-6.2-sol", (100, 0, 0, 5))
            for i in range(1, 4)
        ]
        report = bucket_report(reads, calls, 5100, 1)
        self.assertEqual(report["fit"], "unknown")
        self.assertEqual(report["validation"]["held_out"], 0)

    def test_latest_conflict_and_named_cap(self):
        from trail.quota import forecast, schema

        db = open_db(":memory:")
        schema(db)
        db.executescript("""DROP VIEW trail_native_meters;
            CREATE VIEW trail_native_meters AS SELECT 'openai' provider,'P' account,'weekly' bucket,
            1001 at,2300 reset,0 used,'pro' plan;""")
        record(db, "P", "openai", "weekly", 100, 1900, 1000, "pro")
        record(db, "P", "openai", "weekly", 100, 1900, 1001, "pro")
        result = forecast(db, "P", requested=1, as_of=1002)
        self.assertEqual(result["fit"], "unknown")
        self.assertTrue(result["buckets"][0]["conflicting_latest"])
        record(db, "Q", "anthropic", "group-fable-weekly", 100, 1900, 1000, "Ultra")
        self.assertEqual(
            forecast(db, "Q", 1, 1002, model="claude-opus-5-5")["fit"], "unknown"
        )
        self.assertEqual(
            forecast(db, "Q", 1, 1002, bucket="group-fable-weekly")["fit"], "no"
        )
        db.close()
