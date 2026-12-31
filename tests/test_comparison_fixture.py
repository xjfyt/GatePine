"""Small loopback checks for the comparison payload and client, without Docker."""
import contextlib
import http.server
import json
import os
from pathlib import Path
import select
import shutil
import subprocess
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.smoke import LOCAL, fetch, running_server

TOOLS = ROOT / "scripts" / "comparison"
NODE = shutil.which("node")
SIZE = 64 * 1024


class AdminStub(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self):
        payloads = {
            ("GET", "/admin/v1/status"): {"initialized": False, "version": "fixture"},
            ("POST", "/admin/v1/bootstrap"): {"token": "local-only"},
            ("POST", "/admin/v1/publish"): {"revision": 1},
            ("GET", "/admin/v1/metrics"): {"errors": 0, "requests": 1, "rssBytes": 0},
        }
        payload = payloads.get((self.command, self.path))
        if payload is None:
            return self.send_error(404)
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        data = json.dumps(payload).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    do_GET = do_POST = reply


class RejectAfterProbe(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_GET(self):
        self.server.calls += 1
        # Both gateway labels pass the initial probe, then fail in the timed windows.
        healthy = self.server.calls <= 2
        data = b"pong" * (SIZE // 4) if healthy else b"unavailable"
        self.send_response(200 if healthy else 503)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


@unittest.skipUnless(NODE and os.name == "posix", "comparison fixtures need Node.js and POSIX pipes")
class ComparisonFixture(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        major = subprocess.check_output([NODE, "-p", "process.versions.node.split('.')[0]"], timeout=5)
        if int(major) < 18:
            raise unittest.SkipTest("comparison client requires Node.js 18+")
        stack = contextlib.ExitStack()
        cls.addClassCleanup(stack.close)
        admin = running_server(stack, http.server.ThreadingHTTPServer, AdminStub)
        cls.admin_port = admin.server_port
        origin = stack.enter_context(subprocess.Popen(
            [NODE, TOOLS / "origin.cjs"], stdout=subprocess.PIPE,
            env={"ORIGIN_BIND": LOCAL, "ORIGIN_PORT": "0", "RESPONSE_BYTES": str(SIZE)},
        ))
        stack.callback(origin.kill)
        if not select.select([origin.stdout], [], [], 5)[0]:
            raise TimeoutError("comparison fixture did not bind within five seconds")
        cls.origin_port = int(origin.stdout.readline())

    def client(self, size, gateway_port=None):
        # Both gateway labels point directly at the synthetic origin for this check.
        params = dict(origin=LOCAL, gatepine=LOCAL, nginx=LOCAL, setup="fixture",
                      adminPort=self.admin_port, originPort=self.origin_port, gatewayPort=gateway_port or self.origin_port,
                      responseBytes=size, rounds=1, windowMs=10, warmupMs=0, concurrency=1, rate=100)
        return subprocess.run([NODE, TOOLS / "client.mjs"], input=json.dumps(params),
                              capture_output=True, text=True, env={}, timeout=10)

    def test_client_verifies_large_body_and_records_both_modes(self):
        headers, body = fetch(self.origin_port, "/echo?probe=1", headers={"Host": "bench.test"})
        self.assertEqual(int(headers["Content-Length"]), SIZE)
        self.assertEqual(body, b"pong" * (SIZE // 4))
        run = self.client(SIZE)
        self.assertEqual(run.returncode, 0, run.stderr)
        result = json.loads(run.stdout)
        self.assertEqual(result["version"], "fixture")
        self.assertEqual(result["direct"]["errors"], 0)
        for mode in ("throughput", "fixed"):
            self.assertCountEqual([row["host"] for row in result[mode]], ["nginx", "gatepine"])
            for row in result[mode]:
                self.assertEqual(row["errors"], 0)
                self.assertGreater(row["requests"], 0)
                if mode == "fixed":
                    self.assertEqual(row["requests"], 1)
                    self.assertGreaterEqual(row["scheduledLatencyMs"]["p99"], row["latencyMs"]["p99"])

    def test_client_rejects_a_successful_reply_with_the_wrong_size(self):
        run = self.client(4)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn("origin incorrect reply, HTTP 200", run.stderr)
        self.assertEqual(run.stdout.strip(), "")

    def test_measured_failures_keep_the_report_and_yield_no_goodput(self):
        with contextlib.ExitStack() as stack:
            server = running_server(stack, http.server.ThreadingHTTPServer, RejectAfterProbe)
            server.calls = 0
            run = self.client(SIZE, gateway_port=server.server_port)
        self.assertEqual(run.returncode, 0, run.stderr)
        result = json.loads(run.stdout)
        for row in result["throughput"] + result["fixed"]:
            self.assertEqual(row["errorsByType"], {"http503": row["requests"]})
            self.assertEqual(row["errorRate"], 1)
            self.assertEqual(row["rps"], 0)
            self.assertIsNone(row["latencyMs"])
