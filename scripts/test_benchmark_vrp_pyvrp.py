import unittest

import benchmark_vrp_pyvrp as bench


class BenchmarkVrpPyvrpTest(unittest.TestCase):
    def test_best_known_reads_both_cost_spellings(self):
        self.assertEqual(bench.best_known("Route #1: 1 2\nCost 27591\n"), 27591.0)
        self.assertEqual(bench.best_known("Route #1: 1 0 2\nCost: 15006\nOptimal: True\n", 10.0), 1500.6)
        self.assertIsNone(bench.best_known("Route #1: 1 2\n"))

    def test_gap_is_percent_above_the_reference(self):
        self.assertAlmostEqual(bench.gap_percent(1010.0, 1000.0), 1.0)
        self.assertAlmostEqual(bench.gap_percent(990.0, 1000.0), -1.0)
        self.assertIsNone(bench.gap_percent(None, 1000.0))
        self.assertIsNone(bench.gap_percent(10.0, None))

    def test_bench_line_without_a_valid_plan_has_no_cost(self):
        line = bench.parse_bench_line("X-n101-k25 27650.00 true 1200 10.01 4.20 0")
        self.assertEqual(line["cost"], 27650.0)
        self.assertEqual(line["iterations"], 1200)
        self.assertIsNone(bench.parse_bench_line("X 27650.00 false 1200 10.01 4.20 0")["cost"])
        self.assertIsNone(bench.parse_bench_line("X 27650.00 true 1200 10.01 4.20 2")["cost"])
        with self.assertRaises(ValueError):
            bench.parse_bench_line("nothing useful")

    def test_pyvrp_seeds_do_not_repeat_across_runs(self):
        seeds = bench.pyvrp_seeds(1, 16) + bench.pyvrp_seeds(2, 16)
        self.assertEqual(len(set(seeds)), 32)

    def test_summary_averages_seeds_then_instances(self):
        def row(instance, ours, theirs):
            return {
                "set": "cvrp",
                "instance": instance,
                "best_known": 100.0,
                "netweevil_cost": ours,
                "pyvrp_best_cost": theirs,
                "netweevil_gap": bench.gap_percent(ours, 100.0),
                "pyvrp_best_gap": bench.gap_percent(theirs, 100.0),
                "pyvrp_one_gap": bench.gap_percent(theirs, 100.0),
            }

        rows = [row("a", 101.0, 102.0), row("a", 103.0, 102.0), row("b", 104.0, 101.0), row("b", None, 101.0)]
        table, totals = bench.summarize(rows)
        self.assertAlmostEqual(table[0]["netweevil_gap"], 2.0)
        self.assertAlmostEqual(table[1]["netweevil_gap"], 4.0)
        self.assertEqual(table[1]["netweevil_failed"], 1)
        self.assertAlmostEqual(totals[0]["netweevil_gap"], 3.0)
        self.assertAlmostEqual(totals[0]["pyvrp_best_gap"], 1.5)
        self.assertEqual(totals[0]["netweevil_wins"], 0)
        self.assertEqual(totals[0]["pyvrp_wins"], 1)
        report = bench.render(
            table,
            totals,
            {"pyvrp": "0.14.1", "time_s": 10, "threads": 16, "seeds": [1, 2], "load": "0.1", "processors": 16},
        )
        self.assertIn("| cvrp | a | 100 | +2.00% | +2.00% | +2.00% |", report)
        self.assertIn("netweevil infeasible in 1 runs", report)


if __name__ == "__main__":
    unittest.main()
