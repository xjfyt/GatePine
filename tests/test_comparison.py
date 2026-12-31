"""Offline tests for the comparison matrix and its fail-closed throughput check."""
import contextlib
import io
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.comparison import run


def fixture():
    def row(host, rps, p99):
        timing = dict(p99=p99)
        return dict(round=1, host=host, requests=rps, errors=0, ms=1000, rps=rps,
                    latencyMs=timing, scheduledLatencyMs=timing, dispatchLagMs=timing)
    return dict(throughput=[row("nginx", 50000, .8), row("gatepine", 49999, .6)],
                fixed=[row("gatepine", 2000, .2), row("nginx", 2000, .1)],
                parameters={"windowMs": 1000}, gatepineMetrics={"errors": 0},
                direct={"errors": 0, "rps": 60000})


class ComparisonTests(unittest.TestCase):
    def test_legacy_defaults(self):
        cases, require = run.parse_cases([])
        self.assertFalse(require)
        self.assertEqual(len(cases), 1)
        self.assertEqual(vars(cases[0]), {
            "image": "gatepine:local", "concurrency": 16, "responseBytes": 4, "rate": 2000,
            "rounds": 3, "windowMs": 2250, "warmupMs": 500,
        })

    def test_all_cases_and_extended_deadline(self):
        cases, _ = run.parse_cases(["--concurrency", "1,64", "--response-bytes", "4,65536",
                                    "--window-ms", "30000", "--rounds", "9"])
        self.assertEqual([(c.responseBytes, c.concurrency) for c in cases],
                         [(4, 1), (4, 64), (65536, 1), (65536, 64)])
        self.assertGreater(run.client_timeout(cases[0]), 30 * (9 * 4 + 1))

    def test_refuse_bad_cases_before_docker(self):
        for argv in (["--concurrency", "1,1"], ["--concurrency", "16,"],
                     ["--concurrency", "0"], ["--concurrency", "65"],
                     ["--response-bytes", "0"], ["--response-bytes", "1048577"],
                     ["--warmup-ms", "0"], ["--window-ms", "30001"],
                     ["--rate", "20001"], ["--gatepine-image=-x"],
                     ["--concurrency", "1,2,3,4,5", "--response-bytes", "1,2,3,4"]):
            with self.subTest(argv=argv), contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit):
                    run.parse_cases(argv)

    def test_medians_use_full_precision_and_round_pairs(self):
        result = fixture()
        run.summarize(result)
        self.assertTrue(result["errorFree"])
        self.assertEqual(result["ratio"]["throughputRps"], 1.0)
        self.assertFalse(result["medianAtLeastNginx"])
        self.assertEqual(result["ratio"]["fixedP99Ms"], 2.0)
        self.assertEqual(result["median"]["gatepine"]["measuredSuccess"], 51999)
        result["throughput"].extend([
            dict(result["throughput"][1], round=2, rps=54000),
            dict(result["throughput"][0], round=2, rps=50000)])
        run.summarize(result)
        self.assertTrue(result["medianAtLeastNginx"])
        self.assertEqual(result["roundRatios"][1]["throughputRps"], 1.08)
        self.assertEqual(result["median"]["gatepine"]["throughputRps"], 51999.5)

    def test_failed_samples_report_counts_and_null_percentiles(self):
        result = fixture()
        result["fixed"][0].update(errors=2000, latencyMs=None,
                                  scheduledLatencyMs=None, dispatchLagMs=None)
        result["throughput"][1].update(rps=51000)
        run.summarize(result)
        self.assertFalse(result["errorFree"])
        self.assertFalse(result["medianAtLeastNginx"])
        self.assertIsNone(result["ratio"]["fixedP99Ms"])
        record = result["median"]["gatepine"]
        self.assertEqual(record["measuredErrors"], 2000)
        self.assertEqual(record["measuredSuccess"], 49999)
        self.assertAlmostEqual(record["measuredErrorRate"], 2000 / 51999)

    def test_warnings_and_ancillary_errors(self):
        result = fixture()
        result["direct"].update(rps=40000, errors=1)
        result["fixed"][0]["ms"] = 1600
        run.summarize(result)
        self.assertFalse(result["errorFree"])
        self.assertEqual(len(result["warnings"]), 3)
        result["direct"]["errors"] = 0
        result["gatepineMetrics"]["errors"] = 2
        run.summarize(result)
        self.assertFalse(result["errorFree"])

    def test_cli_preserves_reports_and_optional_threshold(self):
        result = fixture()
        run.summarize(result)

        def main(*argv):
            stdout = io.StringIO()
            with patch.object(run, "compare", return_value=result), contextlib.redirect_stdout(stdout), \
                    contextlib.redirect_stderr(io.StringIO()):
                status = run.main(list(argv))
            return status, json.loads(stdout.getvalue())

        self.assertEqual(main(), (0, result))
        self.assertEqual(main("--require-throughput"), (1, result))
        self.assertEqual(main("--concurrency", "1,16"), (0, {"cases": [result, result]}))
        result["errorFree"] = False
        self.assertEqual(main(), (1, result))
