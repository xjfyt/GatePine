"""Isolated process checks for the optional UTC hourly aggregate archive."""
import contextlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.smoke import Admin, HOST, LOCAL, fetch, fixture_ports, gateway, random_password  # noqa: E402

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
HOURS = "GATEPINE_METRICS_HISTORY_HOURS"
PATH = "/metrics/hourly"
CONTENT = b"private-body-for-hourly-aggregate-test"


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY to check hourly history")
class HourlyHistory(unittest.TestCase):
    def setUp(self):
        data = tempfile.TemporaryDirectory(prefix="gatepine-hourly-")
        self.addCleanup(data.cleanup)
        self.folder = Path(data.name)
        self.database = self.folder / "metrics-hourly.db"
        self.password = random_password()
        self.ports = fixture_ports()
        self.stack = contextlib.ExitStack()
        self.addCleanup(self.stack.close)

    def start(self, hours=None, initialized=False):
        self.stack.close()
        env = {} if hours is None else {HOURS: str(hours)}
        self.guest = self.stack.enter_context(
            gateway(BINARY, self.folder, self.ports["admin"], initialized, extra_env=env)
        )
        self.admin = self.guest.session("operator1", self.password, "admin", bootstrap=not initialized)

    def install(self):
        folder = self.folder / "sites" / "portal"
        folder.mkdir(exist_ok=True)
        (folder / "index.html").write_bytes(CONTENT)
        config = {
            "listeners": [dict(id="web", protocol="http", bind=LOCAL, port=self.ports["web"])],
            "routes": [dict(listenerId="web", id="private-site-name", host=HOST,
                            pathPrefix="/", action="static", mount="portal")],
        }
        self.admin.call("/publish", {"baseRevision": 0, "reason": "isolated history", "config": config})

    def history(self, hours=24, expected="ready"):
        deadline = time.monotonic() + 10
        while True:
            result = self.admin.call(f"{PATH}?hours={hours}")
            if result["status"] != "starting" or time.monotonic() >= deadline:
                self.assertEqual(result["status"], expected)
                return result
            time.sleep(0.02)

    def test_default_is_off_and_never_touches_an_old_database(self):
        self.start()
        self.assertNotIn("hourly", self.admin.call("/metrics"))
        report = self.history(expected="disabled")
        self.assertFalse(report["enabled"])
        self.assertEqual(report["series"], [])
        self.assertEqual(report["retentionHours"], 0)
        self.stack.close()
        self.assertFalse(self.database.exists())
        self.database.write_bytes(b"do not touch")
        self.start(0, initialized=True)
        self.history(expected="disabled")
        self.stack.close()
        self.assertEqual(self.database.read_bytes(), b"do not touch")

    def test_configuration_and_query_bounds_and_permissions(self):
        for value in ("-1", "745", "3.5"):
            env = {k: v for k, v in os.environ.items() if not k.startswith("GATEPINE_")}
            env[HOURS] = value
            command = [str(Path(BINARY).resolve()), "--data-dir", str(self.folder),
                       "--admin", f"{LOCAL}:{self.ports['admin']}"]
            result = subprocess.run(command, cwd=self.folder, env=env, capture_output=True, timeout=5)
            self.assertEqual(result.returncode, 2)
        self.start(744)
        self.guest.call(PATH, expected=(401,))
        large = self.history(744)
        self.assertEqual(len(large["series"]), 744)
        self.assertEqual(len(self.admin.call(PATH)["series"]), 24)
        self.assertTrue(large["enabled"])
        self.assertEqual(self.admin.call("/metrics")["hourly"]["retentionHours"], 744)
        for query in ("hours=0", "hours=745", "hours=1.2", "hours=1&hours=1", "other=1", "hours="):
            self.admin.call(PATH + "?" + query, expected=(422,))
        for name, scope, status in (("observations", "metrics:read", 200), ("config", "config:read", 403)):
            response = self.admin.call("/tokens", {"name": name, "role": "viewer", "scopes": [scope]})
            client = Admin(self.ports["admin"], response["token"])
            client.call(PATH, expected=(status,))
            if status == 403:
                client.call(PATH + "?hours=0", expected=(403,))

    def test_restarts_retain_only_typed_aggregates_and_count_traffic_once(self):
        self.start(12)
        self.history()
        self.install()
        for round_no in range(1, 3):
            self.assertEqual(fetch(self.ports["web"], "/")[1], CONTENT)
            fetch(self.ports["web"], "/missing", expected=404)
            self.assertEqual(self.admin.call("/metrics")["requests"], 2)
            self.stack.close()
            data = self.database.read_bytes()
            for marker in (CONTENT, self.password.encode(), self.admin.token.encode(),
                           b"private-site-name", HOST.encode()):
                self.assertNotIn(marker, data)
            self.start(12, initialized=True)
            report = self.history(744)
            self.assertEqual(len(report["series"]), 12)
            recorded = [row["summary"] for row in report["series"] if row["summary"]]
            self.assertEqual(sum(r["requests"] for r in recorded), 2 * round_no)
            self.assertEqual(sum(r["errors"] for r in recorded), round_no)
            self.assertEqual(sum(r["httpSamples"] for r in recorded), 2 * round_no)
            self.assertGreaterEqual(sum(r["bytesOut"] for r in recorded), len(CONTENT) * round_no)
            self.assertEqual(report["series"][0]["state"], "missing")
            self.assertIsNone(report["series"][0]["summary"])
            self.assertTrue(any(row["state"] == "partial" for row in report["series"]))
            self.assertEqual(self.admin.call("/metrics")["requests"], 0)

    def test_bad_archive_degrades_without_stopping_forwarding(self):
        self.database.write_bytes(b"not a metrics database")
        self.start(24)
        self.install()
        self.assertEqual(fetch(self.ports["web"], "/")[1], CONTENT)
        report = self.history(expected="degraded")
        self.assertIsNone(report["updatedAt"])
        self.assertGreater(report["writeFailures"], 0)
        self.assertEqual(report["series"], [])
        self.assertEqual(self.admin.call("/metrics")["requests"], 1)
        self.stack.close()
        self.assertEqual(self.database.read_bytes(), b"not a metrics database")

    @unittest.skipUnless(os.environ.get("GATEPINE_TEST_LIVE_MINUTES") == "1",
                         "set GATEPINE_TEST_LIVE_MINUTES=1 for natural minute rollover")
    def test_committed_minute_is_visible_before_process_exit(self):
        self.start(24)
        self.install()
        self.history()
        self.assertEqual(fetch(self.ports["web"], "/")[1], CONTENT)
        deadline = time.monotonic() + 66
        while time.monotonic() < deadline:
            rows = self.history()["series"]
            if sum(row["summary"]["requests"] for row in rows if row["summary"]) == 1:
                self.assertTrue(any(row["state"] == "partial" for row in rows))
                return
            time.sleep(0.5)
        self.fail("completed minute not archived before shutdown")


if __name__ == "__main__":
    unittest.main()
