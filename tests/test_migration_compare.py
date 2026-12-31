"""Keep the real Nginx comparison fixture-only and strict on both sides."""
import contextlib
import copy
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/migration-compare.py"
SPEC = importlib.util.spec_from_file_location("migration_compare", SCRIPT)
tool = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(tool)
BINARY = os.environ.get("GATEPINE_TEST_BINARY")
NGINX = os.environ.get("GATEPINE_TEST_NGINX")
PORT, TARGET = 18080, 18081


class Comparison(unittest.TestCase):
    def setUp(self):
        self.cases = tool.probes(PORT, TARGET)
        self.before = [case.nginx for case in self.cases]
        self.after = [case.gatepine for case in self.cases]

    def result(self):
        return tool.compare(self.cases, self.before, self.after)

    def test_only_fixed_loopback_site_and_complete_draft(self):
        sites = Path("/tmp/gp-compare-test/sites")
        with patch("socket.socket", side_effect=AssertionError("unexpected network use")):
            source = tool.fixture(PORT, TARGET, sites)
            self.assertIn(f"listen 127.0.0.1:{PORT};", source)
            self.assertNotIn("include ", source)
            report = tool.migrate.nginx(source, sites_root=sites)
            tool.validate(report, PORT, TARGET)
        self.assertTrue(report["warnings"])
        for path, value in [
            (("skipped",), [dict(reason="omitted")]),
            (("config", "listeners", 0, "bind"), "0.0.0.0"),
            (("config", "services", 0, "endpoints", 0, "host"), "192.0.2.1"),
            (("config", "services", 0, "hostHeader"), {"mode": "requestName"}),
            (("config", "services", 0, "preserveHost"), True),
            (("config", "services", 1, "preserveHost"), True),
            (("config", "services", 2, "hostHeader", "value"), "different.example.test"),
            (("config", "routes", 0, "host"), "other.example.test"),
            (("config", "routes", -2, "mount"), "different-site"),
            (("config", "routes", -1, "exactPath"), False),
            (("config", "routes", -1, "redirect"), f"http://{tool.HOST}/api/"),
            (("config", "routes", -1, "redirectCode"), 308),
            (("config", "routes", -1, "redirectKeepQuery"), False),
            (("config", "routes", -1, "serviceId"), "svc-1"),
            (("config", "routes", -1, "pathPrefix"), "/legacy"),
            (("config", "routes", -1, "methods"), ["GET"]),
            (("config", "routes", 5, "redirectKeepQuery"), True),
        ]:
            draft = copy.deepcopy(report)
            cursor = draft
            for key in path[:-1]:
                cursor = cursor[key]
            cursor[path[-1]] = value
            with self.subTest(path=path), self.assertRaises(AssertionError):
                tool.validate(draft, PORT, TARGET)
        for directory in ("relative", "/tmp/a;extra", "/tmp/$variable"):
            with self.assertRaises(AssertionError):
                tool.fixture(PORT, TARGET, Path(directory))

    def test_known_differences_are_specific_and_do_not_imply_equivalence(self):
        result = self.result()
        self.assertEqual((result["unexpectedCases"], result["knownDifferences"]), (0, 6))
        self.assertFalse(result["equivalent"])
        self.assertEqual({row["path"] for row in result["cases"] if row["reason"]},
                         {"/api", "/apix", "/v1x", "/legacy" + tool.QUERY,
                          "/docs" + tool.QUERY, "/"})
        self.assertEqual(len(self.cases), 21)
        self.before[0] = tool.Reply(200)
        self.assertIn("nginx.status", self.result()["cases"][0]["unexpected"])

    def test_missing_slash_keeps_location_and_body_differences_independent(self):
        row, complete, missing = self.result()["cases"][:3]
        self.assertEqual(row["path"], "/api")
        self.assertEqual(row["differences"], ["body", "location"])
        self.assertEqual((row["nginxStatus"], row["gatepineStatus"]), (301, 301))
        self.assertEqual((row["nginxOriginCalls"], row["gatepineOriginCalls"]), (0, 0))
        self.assertEqual((row["nginxLocationForm"], row["gatepineLocationForm"]), ("absolute", "relative"))
        self.assertEqual((row["nginxBodyKind"], row["gatepineBodyKind"]), ("defaultHtml", "empty"))
        self.assertEqual((complete["nginxOriginCalls"], complete["gatepineOriginCalls"]), (1, 1))
        self.assertEqual(complete["differences"], [])
        self.assertEqual(missing["differences"], ["body"])
        self.assertEqual(self.before[0], tool.Reply(301, tool.DEFAULT_PAGE,
                                                    f"http://{tool.HOST}:{PORT}/api/"))
        self.assertEqual(self.after[0], tool.Reply(301, "", "/api/"))
        for side, rows in (("nginx", self.before), ("gatepine", self.after)):
            for field, value in [("body", "do-not-report"), ("location", "/do-not-report")]:
                with self.subTest(side=side, field=field):
                    original = rows[0]
                    rows[0] = original._replace(**{field: value})
                    report = self.result()
                    self.assertEqual(report["cases"][0]["unexpected"], [side + "." + field])
                    self.assertNotIn("do-not-report", json.dumps(report))
                    rows[0] = original

    def test_normalized_literal_and_raw_authorities_are_distinct(self):
        raw = f"{tool.HOST.upper()}.:{PORT}"
        expected = {
            "/host": f"GET {tool.HOST} /echo",
            "/fixed": "GET Origin.Example.Test:8443 /echo",
            "/api/list": f"GET {raw} /v2/list",
        }
        actual = {case.path: case.gatepine.upstream for case in self.cases if case.host == raw}
        self.assertEqual(actual, {path: (value,) for path, value in expected.items()})

    def test_default_port_elision_is_a_regression_on_either_side(self):
        index = next(i for i, case in enumerate(self.cases) if case.path == "/api/default-port")
        self.assertEqual(self.cases[index].host, tool.HOST + ":80")
        explicit = f"GET {tool.HOST}:80 /v2/default-port"
        omitted = f"GET {tool.HOST} /v2/default-port"
        wrong = tool.Reply(200, omitted, upstream=(omitted,))
        for side, rows in (("nginx", self.before), ("gatepine", self.after)):
            with self.subTest(side=side):
                original = rows[index]
                self.assertEqual(original, tool.Reply(200, explicit, upstream=(explicit,)))
                rows[index] = wrong
                self.assertEqual(self.result()["cases"][index]["unexpected"],
                                 [side + ".body", side + ".upstream"])
                rows[index] = original

    def test_identical_regression_and_extra_origin_call_are_not_matches(self):
        wrong = tool.Reply(200, "do-not-report")
        self.before[1] = self.after[1] = wrong
        self.after[0] = self.after[0]._replace(upstream=("GET do-not-report /api",))
        result = self.result()
        self.assertEqual(result["unexpectedCases"], 2)
        self.assertEqual(result["cases"][0]["unexpected"], ["gatepine.upstream"])
        self.assertEqual(result["cases"][0]["gatepineOriginCalls"], 1)
        self.assertEqual(result["cases"][1]["differences"], [])
        self.assertIn("nginx.body", result["cases"][1]["unexpected"])
        self.assertIn("gatepine.body", result["cases"][1]["unexpected"])
        self.assertNotIn("do-not-report", json.dumps(result))
        with self.assertRaises(AssertionError):
            tool.compare(self.cases, self.before, self.after[:-1])

    def test_known_redirect_and_query_cases_still_require_exact_results(self):
        index = next(i for i, case in enumerate(self.cases) if case.path == "/docs" + tool.QUERY)
        self.after[index] = self.after[index]._replace(location="/docs/")
        query = next(i for i, case in enumerate(self.cases) if case.path == "/api/list" + tool.QUERY)
        self.after[query] = self.after[query]._replace(body=self.after[query].body.replace("page=2&", ""))
        result = self.result()
        self.assertEqual(result["cases"][index]["unexpected"], ["gatepine.location"])
        self.assertEqual(result["cases"][query]["unexpected"], ["gatepine.body"])

    def test_cli_rejects_external_inputs_and_can_require_equivalence(self):
        argv = [str(SCRIPT), "--binary", "unused"]
        for flag in ("--config", "--admin", "--origin", "--host"):
            with patch.object(sys, "argv", argv + [flag, "unused"]), patch.object(tool, "run") as run:
                with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as exit_:
                    tool.main()
                self.assertEqual(exit_.exception.code, 2)
                run.assert_not_called()
        for flags, code in [([], 0), (["--require-equivalent"], 1)]:
            with patch.object(sys, "argv", argv + flags), patch.object(tool, "run", return_value=self.result()):
                with contextlib.redirect_stdout(io.StringIO()):
                    self.assertEqual(tool.main(), code)
        self.after[0] = self.before[0]
        with patch.object(sys, "argv", argv), patch.object(tool, "run", return_value=self.result()):
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(tool.main(), 1)

    @unittest.skipUnless(BINARY and NGINX, "set GATEPINE_TEST_BINARY and GATEPINE_TEST_NGINX")
    def test_replay_same_site_on_both_real_binaries(self):
        result = subprocess.run([sys.executable, "-B", str(SCRIPT), "--binary", BINARY, "--nginx", NGINX],
                                capture_output=True, text=True, timeout=90)
        self.assertEqual(result.returncode, 0, result.stderr or result.stdout)
        data = json.loads(result.stdout)
        self.assertEqual(data["status"], "checked")
        # A real run uses an ephemeral port. Check its domain and range,
        # then require the same authority on every corresponding request.
        domain, port = data["cases"][0]["host"].rsplit(":", 1)
        self.assertEqual(domain, tool.HOST)
        self.assertTrue(1024 <= int(port) <= 65535)
        expected = self.result()["cases"]
        for row, probe in zip(expected, tool.probes(int(port), TARGET)):
            row["host"] = probe.host
        self.assertEqual(data["cases"], expected)
        self.assertFalse(data["equivalent"])
