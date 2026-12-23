import unittest

from report import Trial, from_result, summarize


def trial(task, reward=1):
    return Trial("oxen", "trial", task, reward, 1000, 900, 200)


class ReportTests(unittest.TestCase):
    def test_attempts_tasks_and_suites_are_weighted_separately(self):
        rows = [
            trial("terminal/a"),
            trial("terminal/a", 0),
            trial("terminal/b"),
            trial("deep/c", 0),
        ]
        stats = summarize(rows)
        self.assertEqual(stats["score"], 0.375)
        self.assertEqual(stats["passes"], 2)
        self.assertEqual(stats["scored"], 4)
        self.assertAlmostEqual(
            stats["usd"], (100 * 0.13 + 900 * 0.002 + 200 * 0.59) / 1e6
        )
        self.assertEqual(stats["output"], 200)

    def test_ungraded_trials_are_visible_and_missing_tasks_block_a_score(self):
        rows = [trial("terminal/a"), trial("deep/b", None)]
        stats = summarize(rows)
        self.assertIsNone(stats["score"])
        self.assertEqual(stats["ungraded"], 1)
        rows.append(trial("deep/b", 0))
        self.assertEqual(summarize(rows)["score"], 0.5)

    def test_valid_failure_counts_even_if_the_cli_did_not_export_usage(self):
        result = {
            "task_name": "datacurve/example",
            "trial_name": "attempt",
            "reward_valid": True,
            "verifier_result": {"rewards": {"reward": 0.0}},
            "agent_result": None,
        }
        row = from_result("local", result)
        self.assertEqual(row.task, "deep-swe/example")
        stats = summarize([row])
        self.assertEqual(stats["score"], 0)
        self.assertIsNone(stats["usd"])
        result["reward_valid"] = False
        self.assertIsNone(from_result("local", result).reward)

    def test_mixed_models_and_bad_cache_counts_are_rejected(self):
        with self.assertRaises(ValueError):
            from_result("local", {"agent_info": {"model_info": {"name": "other"}}})
        with self.assertRaises(ValueError):
            summarize([Trial("oxen", "one", "deep/a", 0, 50, 60, 10)])
