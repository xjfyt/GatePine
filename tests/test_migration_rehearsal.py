"""The migration drill is fixture-only and always blocks partially imported sites."""
import copy
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import unittest
from unittest.mock import patch


SCRIPT = Path(__file__).resolve().parents[1] / "scripts/migration-rehearsal.py"
SPEC = importlib.util.spec_from_file_location("rehearsal", SCRIPT)
drill = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(drill)
BINARY = os.environ.get("GATEPINE_TEST_BINARY")


def cli(*args):
    return subprocess.run([sys.executable, "-B", str(SCRIPT), *args],
                          capture_output=True, text=True, timeout=90)


class FixtureReview(unittest.TestCase):
    def setUp(self):
        self.reports = drill.reports(18080, 18081)
        self.base = drill.baseline({"web": 18080, "secure": 18443}, 18082, {"id": "fixture"})

    def test_offline_review_keeps_partial_skips_visible(self):
        with patch("socket.socket", side_effect=AssertionError("must not use network")):
            rows = {row["host"]: row for row in drill.plan(drill.reports(18080, 18081))}
        self.assertEqual({key for key, row in rows.items() if row["eligible"]}, set(drill.PREFIX))
        self.assertTrue(all(row["manual"] for row in rows.values()))
        self.assertFalse(rows[drill.TLS_ONLY]["automatic"])
        self.assertTrue(rows[drill.TLS_ONLY]["refused"])
        partial = rows[drill.LOCKED]
        self.assertTrue(partial["refused"])
        self.assertEqual([r["prefix"] for r in partial["automatic"]], ["/"])
        actions = rows[drill.PORTAL]["automatic"]
        self.assertEqual({r["exact"] for r in actions if r["prefix"] == "/api"}, {True, False})
        self.assertEqual({r["action"] for r in actions}, {"static", "proxy", "redirect"})
        proxies = [r for r in actions if r["action"] == "proxy"]
        self.assertEqual(len(proxies), 3)
        self.assertEqual([(r["prefix"], r["exact"]) for r in proxies],
                         [("/api", True), ("/api", False), ("/catalog", False)])
        for rule in proxies:
            self.assertEqual(rule["hostHeader"], {"mode": "requestAuthority"})
            self.assertFalse(rule["preserveHost"])
            self.assertEqual(rule["rewritePrefix"], "/v2")
        self.assertTrue(self.base["services"][0]["preserveHost"])
        self.assertNotIn("hostHeader", self.base["services"][0])
        self.assertFalse(any("hostHeader" in r for r in rows[drill.ORDERS]["automatic"]))
        fixed, added = [r for r in actions if r["action"] == "redirect"]
        self.assertEqual(fixed["redirectCode"], 308)
        self.assertNotIn("redirectKeepQuery", fixed)
        self.assertEqual(added, dict(prefix="/catalog", exact=True, methods=[], action="redirect",
                                     redirectCode=301, redirect="/catalog/", redirectKeepQuery=True))
        self.assertEqual([r["mount"] for r in actions if r["action"] == "static"], ["portal"])

    def test_skip_even_one_rule_refuses_whole_site(self):
        report = self.reports[drill.PORTAL]
        report["skipped"].append({"at": "server:1", "reason": "omitted rule"})
        with self.assertRaisesRegex(AssertionError, "跳过项"):
            drill.candidate(self.base, drill.PORTAL, report, 18080, 18081)
        with self.assertRaisesRegex(AssertionError, "可迁移范围"):
            drill.plan(self.reports)

    def test_refuse_changed_fixture_bind_target_domain_or_service(self):
        for path, value in [
            (("listeners", 0, "bind"), "192.0.2.1"),
            (("listeners", 0, "port"), 80),
            (("services", 0, "endpoints", 0, "host"), "192.0.2.8"),
            (("services", 0, "endpoints", 0, "port"), 18082),
            (("services", 0, "hostHeader"), {"mode": "requestName"}),
            (("services", 0, "preserveHost"), True),
            (("routes", 0, "host"), drill.ORDERS),
            (("routes", 0, "serviceId"), "old"),
            (("routes", 0, "exactPath"), False),
            (("routes", -1, "redirect"), f"https://{drill.PORTAL}/catalog/"),
            (("routes", -1, "redirectKeepQuery"), False),
            (("routes", -1, "redirectCode"), 308),
            (("routes", -1, "serviceId"), "old"),
        ]:
            with self.subTest(path=path):
                site = copy.deepcopy(self.reports[drill.PORTAL])
                current = site["config"]
                for key in path[:-1]:
                    current = current[key]
                current[path[-1]] = value
                with self.assertRaises(AssertionError):
                    drill.candidate(self.base, drill.PORTAL, site, 18080, 18081)

    def test_changes_only_selected_site_and_retains_manual_policy(self):
        saved = copy.deepcopy(self.base)
        for host in drill.PREFIX:
            merged = drill.candidate(self.base, host, self.reports[host], 18080, 18081)
            self.assertEqual(self.base, saved)
            self.assertEqual(merged["certificates"], saved["certificates"])
            self.assertEqual(merged["listeners"], saved["listeners"])
            others = [r for r in saved["routes"] if r["host"] != host]
            self.assertEqual([r for r in merged["routes"] if r["host"] != host], others)
            proxies = [r for r in merged["routes"] if r["host"] == host and r["action"] == "proxy"]
            self.assertTrue(proxies)
            self.assertTrue(all(r["policyIds"] == ["browser"] and r["serviceId"] != "old"
                                for r in proxies))
            self.assertTrue(all("policyIds" not in r for r in self.reports[host]["config"]["routes"]))
            catalog = [r for r in merged["routes"] if r.get("redirect") == "/catalog/"]
            self.assertEqual([r["listenerId"] for r in catalog],
                             ["http-18080", "secure"] if host == drill.PORTAL else [])
            self.assertTrue(all(r["redirectKeepQuery"] and "policyIds" not in r for r in catalog))

    def test_cli_does_not_accept_external_targets_or_echo_gateway_secrets(self):
        self.assertEqual(cli("--plan-only", "--admin", "https://gateway.example.test").returncode, 2)
        self.assertEqual(cli("--plan-only", "--binary", "unused").returncode, 2)
        result = cli("--plan-only")
        self.assertEqual(result.returncode, 0, result.stderr)
        data = json.loads(result.stdout)
        self.assertEqual(data["status"], "planned")
        self.assertNotIn("runs", data)
        self.assertEqual(len(data["sites"]), 4)
        self.assertNotIn("config", data)
        self.assertNotIn("keyPem", result.stdout)

    @unittest.skipUnless(BINARY and shutil.which("openssl"), "requires GatePine and openssl")
    def test_publish_hold_both_origins_restore_each_site_and_drain(self):
        result = cli("--binary", BINARY)
        self.assertEqual(result.returncode, 0, result.stderr)
        data = json.loads(result.stdout)
        self.assertEqual(data["status"], "passed")
        self.assertNotIn("keyPem", result.stdout)
        self.assertNotIn("PRIVATE KEY", result.stdout)
        self.assertEqual([r["host"] for r in data["runs"]], list(drill.PREFIX))
        for run, revision in zip(data["runs"], (1, 3)):
            self.assertTrue(run["staleRollbackBlocked"])
            self.assertEqual({run["host"], run["controlSite"]}, set(drill.PREFIX))
            self.assertEqual(run["baseRevision"], revision)
            self.assertEqual(run["candidateRevision"], revision + 1)
            self.assertEqual(run["restoredRevision"], revision + 2)
            self.assertGreaterEqual(run["rollbackMs"], 0)
            self.assertGreaterEqual(run["restoredMs"], run["rollbackMs"])
            self.assertEqual(run["heldStreams"], 2)
            self.assertEqual((run["remainingRequests"], run["remainingConnections"]), (0, 0))
