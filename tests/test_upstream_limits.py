"""Service admission and response progress on isolated, real HTTP connections."""
import contextlib
import copy
import http.client
import http.server
import json
import os
import sys
import tempfile
import threading
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (HOST, LOCAL, TIMEOUT, fetch, fixture_ports, gateway,
                           random_password, running_server)

if __package__:
    from . import test_ai_gateway as ai
else:
    import test_ai_gateway as ai

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
EVENT = b"data: tick\n\n"
END = b"data: done\n\n"
BLOCK = b"0123456789abcdef" * 4096


class Disconnectable:
    def handle(self):
        # Abandoning a stream can reset the origin socket during a write
        # or the following keep-alive read. Surface every other I/O error.
        try:
            super().handle()
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True


class Provider(Disconnectable, ai.Provider):
    def finish_json(self, value):
        if not self.server.pause_json:
            return super().finish_json(value)
        packet = ai.wire(value)
        self.send_header("Content-Length", str(len(packet)))
        self.end_headers()
        self.wfile.write(packet[:1])
        self.server.release.wait(TIMEOUT)
        self.wfile.write(packet[1:])


class Origin(Disconnectable, http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def do_GET(self):
        path = self.path
        self.server.hits.append(path)
        if path == "/slow/headers":
            self.server.waiting.set()
            self.server.release.wait(TIMEOUT)
        self.send_response(503 if path == "/slow/busy" else 200)
        if path == "/slow/download":
            self.send_header("Content-Length", str(len(BLOCK) * 128))
            self.end_headers()
            for _ in range(128):
                self.wfile.write(BLOCK)
        elif path in ("/slow/paused", "/slow/progress", "/slow/cancel"):
            count = {"/slow/paused": 1, "/slow/progress": 9, "/slow/cancel": 80}[path]
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(EVENT) * count + len(END)))
            self.end_headers()
            for n in range(count):
                if n:
                    self.server.release.wait(.09)
                self.wfile.write(EVENT)
            if path == "/slow/paused":
                self.server.release.wait(TIMEOUT)
            self.wfile.write(END)
        else:
            self.send_header("Content-Length", "2")
            self.end_headers()
            if path == "/slow/first-byte":
                self.server.release.wait(TIMEOUT)
            self.wfile.write(b"ok")


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class UpstreamLimits(unittest.TestCase):
    def setUp(self):
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        self.origin = running_server(stack, http.server.ThreadingHTTPServer, Origin)
        self.origin.waiting = threading.Event()
        self.origin.hits = []
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-limit-"))
        ports = fixture_ports()
        self.port = ports["web"]
        guest = stack.enter_context(gateway(BINARY, folder, ports["admin"], False))
        stack.callback(self.origin.release.set)
        self.admin = guest.session("local", random_password(), "admin", bootstrap=True)
        ids = ("slow", "fast")
        self.config = {
            "listeners": [{"id": "web", "bind": LOCAL, "port": self.port, "protocol": "http"}],
            "services": [{"id": name, "protocol": "http", "endpoints": [
                {"host": LOCAL, "port": self.origin.server_port}]} for name in ids],
            "routes": [{"id": name, "listenerId": "web", "host": HOST, "pathPrefix": "/" + name,
                        "action": "proxy", "serviceId": name} for name in ids],
        }
        self.service = self.config["services"][0]
        self.revision = 0

    def publish(self, **patch):
        self.service.update(patch)
        result = self.admin.call("/publish", {"baseRevision": self.revision, "config": self.config,
                                              "reason": "Isolated service limit test"})
        self.revision += 1
        self.assertEqual(result["revision"], self.revision)

    @contextlib.contextmanager
    def stream(self, path):
        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)) as conn:
            conn.request("GET", path, headers={"Host": HOST})
            with conn.getresponse() as response:
                self.assertEqual(response.status, 200)
                self.assertEqual(response.read(len(EVENT)), EVENT)
                yield response

    def expect(self, active, *, rejected=0, idle=0, reason=None, status=None, revision=None):
        # Delivery, lease drop and access logging can happen on separate workers.
        deadline = time.monotonic() + 3
        expected = (active, rejected, idle)
        while True:
            metrics = self.admin.call("/metrics")
            rows = metrics["serviceLimits"]
            self.assertEqual([row["service"] for row in rows], ["slow"])
            row = rows[0]
            self.assertEqual((row["maxInFlight"], row["responseIdleMs"]),
                             (self.service.get("maxInFlight", 0), self.service.get("responseIdleMs", 0)))
            values = (row["inFlight"], row["rejected"], row["idleTimeouts"])
            logs = [(e["reason"], e["status"], e["revision"]) for e in metrics["logs"]
                    if reason and e["service"] == "slow"]
            target = (reason, status, revision or self.revision)
            if values == expected and (not reason or target in logs):
                return
            if time.monotonic() >= deadline:
                self.fail(f"expected {expected} and {target}, got {values} and {logs}")
            time.sleep(.025)

    def test_busy_service_isolated_until_last_byte(self):
        self.publish(maxInFlight=1, retries=2)
        with self.stream("/slow/paused") as response:
            self.expect(1)
            # All denials must bypass the shared origin and passive health counter.
            for _ in range(4):
                fetch(self.port, "/slow/other", 503)
            self.assertEqual(fetch(self.port, "/fast")[1], b"ok")
            self.expect(1, rejected=4, reason="service_busy", status=503)
            self.assertEqual(self.origin.hits, ["/slow/paused", "/fast"])
            self.origin.release.set()
            self.assertEqual(response.read(), END)
        self.expect(0, rejected=4)
        self.assertEqual(fetch(self.port, "/slow/other")[1], b"ok")

    def test_simultaneous_arrivals_cannot_overbook_one_service(self):
        self.publish(maxInFlight=2)
        ready = threading.Barrier(8, timeout=TIMEOUT)

        def start(conn):
            ready.wait()
            conn.request("GET", "/slow/paused", headers={"Host": HOST})
            return conn.getresponse()

        with contextlib.ExitStack() as stack:
            clients = [stack.enter_context(contextlib.closing(
                http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT))) for _ in range(8)]
            with ThreadPoolExecutor(max_workers=8) as workers:
                replies = list(workers.map(start, clients))
            self.assertEqual(sorted(r.status for r in replies), [200] * 2 + [503] * 6)
            self.expect(2, rejected=6)
            self.assertEqual(self.origin.hits, ["/slow/paused"] * 2)
            self.origin.release.set()
            for response in replies:
                if response.status == 200:
                    self.assertEqual(response.read(), EVENT + END)
        self.expect(0, rejected=6)

    def test_quota_survives_republish_and_shrinking_while_active(self):
        self.publish(maxInFlight=1)
        with self.stream("/slow/paused") as first:
            self.publish(note="same service")
            fetch(self.port, "/slow/another", 503)
            self.publish(maxInFlight=2)
            with self.stream("/slow/paused") as second:
                self.expect(2, rejected=1)
                self.publish(maxInFlight=1)
                fetch(self.port, "/slow/another", 503)
                self.expect(2, rejected=2)
                self.origin.release.set()
                self.assertEqual(second.read(), END)
            self.assertEqual(first.read(), END)
        self.expect(0, rejected=2, reason="upstream", status=200, revision=1)
        self.publish(maxInFlight=0, responseIdleMs=0)
        self.assertEqual(self.admin.call("/metrics")["serviceLimits"], [])

    def test_cancel_stream_releases_slot_without_idle_failure(self):
        self.publish(maxInFlight=1, responseIdleMs=1000)
        with self.stream("/slow/cancel"):
            self.expect(1)
        self.expect(0, reason="cancelled", status=499)
        fetch(self.port, "/slow/available")

    def test_response_header_deadline_is_separate_and_holds_slot(self):
        self.publish(maxInFlight=1, timeoutMs=800, responseIdleMs=100)
        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)) as conn:
            conn.request("GET", "/slow/headers", headers={"Host": HOST})
            self.assertTrue(self.origin.waiting.wait(TIMEOUT))
            self.expect(1)
            fetch(self.port, "/slow/another", 503)
            self.assertEqual(conn.getresponse().status, 504)
        self.expect(0, rejected=1, reason="upstream_timeout", status=504)
        self.origin.release.set()
        fetch(self.port, "/slow/available")

    def test_idle_after_response_headers_truncates_without_retry(self):
        self.publish(maxInFlight=1, responseIdleMs=350, retries=3)
        started = time.monotonic()
        with self.stream("/slow/paused") as response:
            # HTTP 200 has already reached the caller; the failure is visible
            # through the incomplete response and the final log entry.
            with self.assertRaises((http.client.IncompleteRead, ConnectionResetError)):
                response.read()
        elapsed = time.monotonic() - started
        self.assertGreaterEqual(elapsed, .30)
        self.assertLess(elapsed, 3)
        self.expect(0, idle=1, reason="idle_timeout", status=504)
        self.assertEqual(self.origin.hits, ["/slow/paused"])
        fetch(self.port, "/slow/available")

    def test_idle_budget_applies_before_first_body_byte(self):
        self.publish(responseIdleMs=350)
        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)) as conn:
            conn.request("GET", "/slow/first-byte", headers={"Host": HOST})
            with conn.getresponse() as response:
                self.assertEqual(response.status, 200)
                with self.assertRaises((http.client.IncompleteRead, ConnectionResetError)):
                    response.read()
        self.expect(0, idle=1, reason="idle_timeout", status=504)

    def test_progress_resets_deadline_even_without_concurrency_limit(self):
        self.publish(responseIdleMs=500)
        self.assertEqual(fetch(self.port, "/slow/progress")[1], EVENT * 9 + END)
        self.expect(0, reason="upstream", status=200)

    def test_slow_reader_does_not_trigger_origin_idle_timeout(self):
        self.publish(responseIdleMs=450, maxInFlight=1)
        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)) as conn:
            conn.request("GET", "/slow/download", headers={"Host": HOST})
            with conn.getresponse() as response:
                self.assertEqual(response.status, 200)
                # Fill the downstream TCP buffers for longer than the idle budget.
                time.sleep(.75)
                for _ in range(128):
                    self.assertEqual(response.read(len(BLOCK)), BLOCK)
                self.assertEqual(response.read(), b"")
        self.expect(0, reason="upstream", status=200)

    def test_upstream_503_and_no_healthy_have_distinct_reasons(self):
        self.publish(maxInFlight=1)
        for _ in range(3):
            fetch(self.port, "/slow/busy", 503)
        self.expect(0, reason="upstream", status=503)
        fetch(self.port, "/slow/busy", 503)
        self.expect(0, reason="no_healthy", status=503)
        self.assertEqual(self.origin.hits, ["/slow/busy"] * 3)

    def test_invalid_limits_keep_previous_revision(self):
        self.publish(maxInFlight=1)
        for patch in [{"maxInFlight": 1_000_001}, {"responseIdleMs": 86_400_001},
                      {"protocol": "tcp", "maxInFlight": 1}, {"protocol": "udp", "responseIdleMs": 1}]:
            with self.subTest(patch=patch):
                config = copy.deepcopy(self.config)
                # Use an unreferenced service so a protocol mismatch in a route
                # cannot mask a missing validation check.
                config["services"].append(dict(self.config["services"][1], id="extra", **patch))
                self.admin.call("/preview", {"config": config, "baseRevision": 1}, expected=(422,))
        self.assertEqual(self.admin.call("/config")["revision"], 1)
        self.expect(0)


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class AiServiceLimits(unittest.TestCase):
    def setUp(self):
        self.gw = ai.AiGateway()
        self.addCleanup(self.gw.doCleanups)
        self.gw.setUp()
        self.gw.origin.RequestHandlerClass = Provider
        self.gw.origin.pause_json = False
        self.gw.services[0]["maxInFlight"] = 1

    def counts(self):
        rows = self.gw.admin.call("/metrics")["serviceLimits"]
        self.assertEqual([r["service"] for r in rows], ["openai"])
        return rows[0]["inFlight"], rows[0]["rejected"], rows[0]["idleTimeouts"]

    def reasons(self):
        return [(r["reason"], r["status"]) for r in self.gw.admin.call("/metrics")["logs"]
                if r["service"] == "openai"]

    def test_separate_deployments_share_capacity_of_one_service(self):
        gw = self.gw
        gw.policy["consumers"] = [{"id": "caller", "keyEnvs": [gw.policy.pop("apiKeyEnv")]}]
        gw.targets.append(dict(gw.targets[0], id="second", alias="second", model="other"))
        gw.targets.append(dict(gw.targets[1], id="backup", alias="second", priority=1))
        gw.publish()
        with gw.stream() as first:
            self.assertEqual(next(gw.deltas(first, "chat-openai")), ai.ANSWER[0])
            with gw.request(ai.CHAT, {"model": "second", "messages": ai.MESSAGES}, 503) as denied:
                self.assertEqual(json.load(denied)["error"]["code"], "service_busy")
            self.assertEqual(self.counts(), (1, 1, 0))
            self.assertIn(("service_busy", 503), self.reasons())
            # An admitted business request can still hit a local service cap.
            # Neither deployment was called, so neither quota should be spent.
            caller, = gw.admin.call("/metrics")["consumers"]
            self.assertEqual((caller["requests"], caller["windowRequests"], caller["rejected"]),
                             (2, 2, 0))
            stats = gw.stats()
            for deployment in ("second", "backup"):
                for key in ("requests", "errors", "windowRequests", "cooldownSeconds", "active"):
                    self.assertEqual(stats[deployment][key], 0, f"{deployment} {key}")
            self.assertEqual(len(gw.origin.calls), 1)
            gw.chat("chat-anthropic")
            gw.origin.release.set()
            first.read()
        self.assertEqual(self.counts(), (0, 1, 0))
        gw.chat("second")
        self.assertEqual(len(gw.origin.calls), 3)
        self.assertEqual(gw.origin.calls[-1][2]["model"], "other")

    def test_idle_mid_json_returns_sanitized_error_and_releases_slot(self):
        gw = self.gw
        gw.services[0]["responseIdleMs"] = 350
        gw.publish()
        gw.origin.pause_json = True
        try:
            gw.chat(expected=502)
            self.assertEqual(self.counts(), (0, 0, 1))
            self.assertIn(("idle_timeout", 502), self.reasons())
        finally:
            gw.origin.pause_json = False
            gw.origin.release.set()
        gw.chat()

    def test_timeout_mid_translation_does_not_replay_or_charge_usage(self):
        gw = self.gw
        gw.services[0]["responseIdleMs"] = 500
        gw.targets[1].update(alias="chat-openai", priority=1)
        gw.publish()
        with gw.stream() as response:
            self.assertEqual(next(gw.deltas(response, "chat-openai")), ai.ANSWER[0])
            with self.assertRaises((http.client.IncompleteRead, ConnectionResetError)):
                response.read()
        self.assertEqual(self.counts(), (0, 0, 1))
        self.assertIn(("idle_timeout", 504), self.reasons())
        self.assertEqual(len(gw.origin.calls), 1)
        row = gw.stats()["openai"]
        self.assertEqual((row["active"], row["errors"], row["usageSamples"]), (0, 1, 0))
        gw.chat()
