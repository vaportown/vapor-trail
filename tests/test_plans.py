import unittest

from trail.index import open_db
from trail.plans import confirm
from trail.quota import forecast, meter_sources, record, schema


class PlanTests(unittest.TestCase):
    now = 1800000000

    def setUp(self):
        self.db = open_db(":memory:")
        schema(self.db)
        self.addCleanup(self.db.close)
        self.sources = meter_sources(self.db)

    def observe(self, plan, delta=0, provider="openai", name="weekly"):
        at = self.now + delta
        record(self.db, "A", provider, name, 25, at + 86400, at, plan)

    def report(self, delta=0, model="gpt-6.2-sol", bucket=None):
        return forecast(
            self.db,
            "A",
            requested=12,
            as_of=self.now + delta,
            model=model,
            bucket=bucket,
        )

    def test_price_coverage_uses_native_variant_and_observed_provider(self):
        self.assertFalse(self.report(model="gemini-4-carbon-medium")["has_reference_price"])
        self.observe("pro", provider="google")
        self.assertTrue(self.report(model="gemini-4-carbon-medium")["has_reference_price"])
        self.assertFalse(self.report(model="gemini-4-carbon-high")["has_reference_price"])
        self.assertFalse(self.report(model="gemini-44-carbon-medium")["has_reference_price"])
        self.assertFalse(self.report(model="gpt-6.2-sol")["has_reference_price"])
        self.observe("pro", provider="openai")
        self.assertFalse(self.report(model="gpt-6.2-sol")["has_reference_price"])

    def test_confirmed_reference_separate_from_account_fit(self):
        self.observe("pro")
        self.assertEqual(self.report()["published_benchmarks"], [])
        for _ in range(2):
            confirm(self.db, self.sources, "A", "openai", "ChatGPT Pro 200", self.now)
        report = self.report()
        self.assertEqual(report["fit"], "unknown")
        self.assertEqual(report["buckets"][0]["plan"], "pro")
        self.assertEqual(report["buckets"][0]["plan_source"], "owner_confirmed")
        (scenario,) = report["reference_scenarios"]
        self.assertAlmostEqual(
            scenario["remaining_week_fuel"], 4484 * 100 * 84 / 365.25 * 0.75, places=2
        )
        self.assertFalse(self.report(3700)["reference_scenarios"])
        self.assertFalse(self.report(model="some-other-model")["reference_scenarios"])
        self.assertFalse(self.report(-1)["plan_confirmations"])
        with self.assertRaises(ValueError):
            confirm(self.db, self.sources, "A", "openai", "Other", self.now)

    def test_plan_change_in_other_window_retires_confirmation(self):
        self.observe("pro")
        confirm(self.db, self.sources, "A", "openai", "ChatGPT Pro 200", self.now)
        self.observe("plus", 10, name="primary")
        report = self.report(11, bucket="weekly")
        self.assertFalse(report["reference_scenarios"])
        self.assertTrue(report["buckets"][0]["historical_plan"])
        self.observe("pro", 20)
        self.assertEqual(
            self.report(21)["plan_confirmations"]["openai"]["status"], "superseded"
        )
        self.assertFalse(self.report(21)["reference_scenarios"])

    def test_native_exact_and_capped_model(self):
        self.observe("Claude Ultra", provider="anthropic")
        report = self.report(model="claude-fable-5-2")
        self.assertEqual(report["published_benchmarks"][0]["weekly_share_cap"], 0.5)
        self.assertFalse(report["reference_scenarios"])
        self.assertEqual(report["buckets"][0]["plan_source"], "meter_observation")
        with self.assertRaises(ValueError):
            confirm(self.db, self.sources, "A", "anthropic", "Another", self.now)

    def test_confirm_before_first_observation(self):
        confirm(self.db, self.sources, "A", "openai", "ChatGPT Pro 200", self.now)
        self.observe(None, 5)
        self.assertEqual(
            self.report(6)["buckets"][0]["effective_plan"], "ChatGPT Pro 200"
        )
        self.assertFalse(self.report(-1)["buckets"])
        self.observe("pro", 7)
        self.assertEqual(len(self.report(8)["reference_scenarios"]), 1)
        self.observe("business", 10)
        self.assertFalse(self.report(11)["reference_scenarios"])

    def test_conflicting_latest_provider_plan(self):
        self.observe("pro")
        self.observe("plus", name="primary")
        with self.assertRaises(ValueError):
            confirm(self.db, self.sources, "A", "openai", "ChatGPT Pro 200", self.now)

    def test_exact_model_scopes_a_native_fable_cap(self):
        record(
            self.db,
            "A",
            "anthropic",
            "group-fable-weekly",
            100,
            self.now + 900,
            self.now,
            "Claude Ultra",
        )
        fable = self.report(model="claude-fable-5-2")
        self.assertEqual(fable["buckets"][0]["model_scope"], "applicable")
        self.assertEqual(fable["fit"], "no")
        opus = self.report(model="claude-opus-5-5")
        self.assertEqual(opus["buckets"][0]["model_scope"], "inapplicable")
        self.assertEqual(opus["fit"], "unknown")
        self.assertEqual(
            self.report(model="claude-opus-unverified")["buckets"][0]["model_scope"],
            "unknown",
        )

    def test_ambiguous_newest_plan_blocks_narrow_queries_and_reference(self):
        for reverse in (False, True):
            for name, plan in sorted(
                [("primary", "plus"), ("weekly", "ChatGPT Pro 200")], reverse=reverse
            ):
                self.observe(plan, name=name)
            result = self.report(bucket="weekly")
            self.assertEqual(result["fit"], "unknown")
            self.assertTrue(result["buckets"][0]["conflicting_plan"])
            self.assertFalse(result["reference_scenarios"])
            self.observe("ChatGPT Pro 200", 10)
            self.assertEqual(len(self.report(11)["reference_scenarios"]), 1)
            self.db.execute("DELETE FROM meters")

    def test_refinement_must_be_compatible_with_observed_family(self):
        self.observe("plus")
        with self.assertRaises(ValueError):
            confirm(self.db, self.sources, "A", "openai", "ChatGPT Pro 200", self.now)
