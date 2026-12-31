"""Per-plugin drain against a disposable gateway, Unix peers and an SSE origin."""
import contextlib
import http.client
import http.server
import json
import os
from pathlib import Path
import runpy
import select
import socket
import socketserver
import sys
import tempfile
import threading
import unittest

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
sys.path.insert(0, str(SCRIPTS))
from smoke import (Admin, HOST, LOCAL, TIMEOUT, fetch, fixture_ports, gateway,
                   random_password, running_server)

fixture = runpy.run_path(str(SCRIPTS / "plugin-smoke.py"))
sys.path.pop(0)
BINARY = os.environ.get("GATEPINE_TEST_BINARY")
PATH = "/metrics/plugins"
V1, V2 = "meter-v1", "meter-v2"
COUNTERS = ("inFlight", "allowed", "denied", "unavailable", "busy", "reportPending",
            "reportAcknowledged", "reportFailed", "reportRetries")
RESULTS = ("lastAuthorization", "lastReport")


class Origin(fixture["Origin"]):
    def end_headers(self):
        # A cancelled SSE closes its upstream socket. Do not try to read
        # another HTTP request on that connection during fixture teardown.
        self.send_header("Connection", "close")
        super().end_headers()


class Peer(socketserver.StreamRequestHandler):
    """One v1 frame per connection, with a barrier at either RPC."""
    timeout = TIMEOUT

    def handle(self):
        event = json.loads(fixture["frame"](self.rfile)[4:])
        event.pop("bearer", None)
        peer, kind = self.server, event["kind"]
        peer.events.append(event)
        if peer.hold == kind:
            peer.paused.set()
            if not peer.resume.wait(TIMEOUT):
                return
        action = peer.authorize if kind == "authorize" else peer.finish
        if action is None:
            return
        raw = json.dumps({"version": 1, "requestId": event["requestId"], "action": action}).encode()
        self.wfile.write(len(raw).to_bytes(4, "big") + raw)


@unittest.skipUnless(BINARY and os.name == "posix", "set GATEPINE_TEST_BINARY on Unix")
class PluginDrain(unittest.TestCase):
    def start(self, enabled=True):
        self.stack = contextlib.ExitStack()
        self.addCleanup(self.stack.close)
        # Keep the socket paths short on macOS as well as Linux.
        folder = Path(self.stack.enter_context(
            tempfile.TemporaryDirectory(prefix="gp-pd-", dir="/tmp"))).resolve()
        self.plugin_dir = folder / "plugins"
        self.plugin_dir.mkdir(mode=0o700)
        data = folder / "data"
        data.mkdir(mode=0o700)
        self.team = random_password()
        env = {"GATEPINE_KEY_TEAM": self.team}
        if enabled:
            env["GATEPINE_PLUGIN_DIR"] = str(self.plugin_dir)
        origin = running_server(self.stack, http.server.ThreadingHTTPServer, Origin)
        origin.calls, origin.leaked = [], False
        self.origin = origin
        ports = fixture_ports()
        self.web = ports["web"]
        self.guest = self.stack.enter_context(gateway(BINARY, data, ports["admin"], False, extra_env=env))
        self.admin = self.guest.session("loopback", random_password(), "admin", bootstrap=True)
        self.revision = 0
        self.draft = fixture["config"](self.web, origin)
        self.meter = next(p["plugin"] for p in self.draft["policies"] if p["id"] == "usage")
        self.meter["timeoutMs"] = 5000

    def peer(self, name, hold=None):
        path = str(self.plugin_dir / (name + ".sock"))
        peer = self.stack.enter_context(socketserver.UnixStreamServer(path, Peer))
        peer.events, peer.authorize, peer.finish = [], "allow", "ack"
        peer.hold, peer.paused, peer.resume = hold, threading.Event(), threading.Event()
        thread = threading.Thread(target=peer.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        self.stack.callback(thread.join)
        self.stack.callback(peer.shutdown)
        self.stack.callback(peer.resume.set)
        return peer

    def publish(self, preview=False):
        change = {"baseRevision": self.revision, "config": self.draft, "reason": "Plugin drain"}
        if preview:
            self.admin.call("/preview", change)
            return
        result = self.admin.call("/publish", change)
        self.revision += 1
        self.assertEqual(result["revision"], self.revision)

    def rows(self, actor=None, evictions=0):
        snapshot = (actor or self.admin).call(PATH)
        self.assertEqual(set(snapshot), {"enabled", "revision", "capacity", "evictions", "rows"})
        self.assertTrue(snapshot["enabled"])
        self.assertEqual(snapshot["revision"], self.revision)
        self.assertEqual(snapshot["capacity"], 512)
        self.assertEqual(snapshot["evictions"], evictions)
        rows = snapshot["rows"]
        encoded = json.dumps(rows)
        private = (self.team, self.admin.token, str(self.plugin_dir))
        self.assertFalse(any(value in encoded for value in private))
        ids = [r["id"] for r in rows]
        self.assertEqual(ids, sorted(set(ids)))
        self.assertLessEqual(sum(r["sampled"] for r in rows), snapshot["capacity"])
        for row in rows:
            self.assertEqual(set(row), {"id", "configured", "sampled", *COUNTERS,
                                        *RESULTS, "lastAuthorizationAt", "lastReportAt"})
            for field in RESULTS:
                if row[field] is None:
                    self.assertIsNone(row[field + "At"])
                else:
                    self.assertRegex(row[field + "At"], r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$")
            if not row["sampled"]:
                self.assertTrue(row["configured"])
                self.assertTrue(all(row[key] == 0 for key in COUNTERS))
                self.assertTrue(all(row[key] is None for key in RESULTS))
        return {row["id"]: row for row in rows}

    def drained(self, name, *, evictions=0, **expected):
        def settled():
            row = self.rows(evictions=evictions)[name]
            return row["inFlight"] == row["reportPending"] == 0

        fixture["wait_until"](settled, "plugin did not drain: " + name)
        row = self.rows(evictions=evictions)[name]
        for field, value in expected.items():
            self.assertEqual(row[field], value, field)
        return row

    def meter_request(self, status=200):
        headers = {"X-API-Key": self.team}
        return fetch(self.web, "/meter", status, headers=headers)[0].get("X-Request-Id")

    def test_disabled_host(self):
        self.start(enabled=False)
        self.draft.update(policies=[], routes=[], aiTargets=[])
        self.publish()
        self.assertEqual(self.admin.call(PATH), {"enabled": False, "revision": 1,
                                                "capacity": 512, "evictions": 0, "rows": []})
        self.assertNotIn("plugins", self.admin.call("/metrics"))

    def test_scopes_preview_placeholders_shared_id_denials_and_offline(self):
        self.start()
        self.assertEqual(self.rows(), {})
        peer = self.peer(V1)
        # Leave this real listener unaccepted. Even a connect followed by an
        # immediate close would put it in the readable set on Unix.
        idle = self.stack.enter_context(socket.socket(socket.AF_UNIX, socket.SOCK_STREAM))
        idle.bind(str(self.plugin_dir / "unused.sock"))
        idle.listen(1)
        self.draft["policies"][0]["plugin"].update(id=V1, report=True)
        self.draft["policies"].extend([{"id": "unused-policy", "plugin": {"id": "Meter-v1"}},
                                       {"id": "no-route", "plugin": {"id": "unused"}}])
        self.publish(preview=True)
        self.assertEqual(self.rows(), {})
        self.publish()
        self.guest.call(PATH, expected=(401,))
        for scope in ("config:read", "metrics:read"):
            key = self.admin.call("/tokens", {
                "role": "viewer", "name": scope.split(":")[0], "scopes": [scope]})["token"]
            client = Admin(self.guest.port, key)
            if scope == "config:read":
                client.call(PATH, expected=(403,))
            else:
                rows = self.rows(client)
                self.assertEqual(list(rows), ["Meter-v1", V1, "unused"])
                self.assertFalse(any(row["sampled"] for row in rows.values()))
        self.assertFalse(select.select([idle], [], [], 0)[0], "metrics or preview probed the plugin")
        self.assertFalse(peer.events)
        fetch(self.web, "/auth", 401)
        self.drained(V1, lastAuthorization="rejected", denied=1)
        self.assertFalse(peer.events)
        peer.authorize = "forbidden"
        fetch(self.web, "/auth", 403, headers={"Authorization": "Bearer " + random_password()})
        self.drained(V1, lastAuthorization="denied", denied=2, lastReport=None)
        peer.authorize = "ack"  # A valid reply type, but invalid for authorization.
        self.meter_request(503)
        self.drained(V1, lastAuthorization="unavailable", unavailable=1, lastReport=None)
        peer.authorize = "allow"
        self.meter_request()
        self.drained(V1, allowed=1, denied=2, reportAcknowledged=1, lastAuthorization="allowed")
        self.assertEqual([(e["kind"], e["policy"]) for e in peer.events],
                         [("authorize", "login"), ("authorize", "usage"),
                          ("authorize", "usage"), ("finish", "usage")])
        self.meter["id"] = V2
        self.publish()
        self.meter_request(503)
        self.drained(V2, lastAuthorization="offline", unavailable=1, lastReport=None)
        self.drained(V1, configured=True, allowed=1, denied=2, reportAcknowledged=1)
        self.assertEqual(self.origin.calls, ["/meter"])
        self.assertFalse(self.origin.leaked)

    def test_full_authorization_rejects_new_id_and_cancellation_releases_both_slots(self):
        self.start()
        peer = self.peer(V1, "authorize")
        # Hold the first RPC. Keep the remaining connections in the kernel
        # backlog so the test needs neither 64 threads nor a sleep.
        peer.socket.listen(128)
        peer.authorize = None
        self.publish()
        with contextlib.ExitStack() as clients:
            for _ in range(64):
                client = clients.enter_context(contextlib.closing(
                    http.client.HTTPConnection(LOCAL, self.web, timeout=TIMEOUT)))
                client.request("GET", "/meter", headers={"Host": HOST, "X-API-Key": self.team})
            self.assertTrue(peer.paused.wait(TIMEOUT))
            fixture["wait_until"](lambda: self.rows()[V1]["reportPending"] == 64, "authorization limit")
            self.meter["id"] = V2
            self.publish()
            row = self.rows()[V1]
            self.assertTrue(row["sampled"])
            self.assertFalse(row["configured"])
            self.assertEqual((row["inFlight"], row["reportPending"]), (64, 64))
            self.meter_request(503)
            self.drained(V2, lastAuthorization="busy", busy=1, unavailable=0)
        row = self.drained(V1, lastAuthorization=None, lastReport=None)
        self.assertTrue(all(row[key] == 0 for key in COUNTERS))
        self.assertFalse(self.origin.calls)
        self.assertEqual(len(peer.events), 1)

    def test_sse_swap_rollback_and_cancel_preserve_original_receipt(self):
        self.start()
        first, second = self.peer(V1), self.peer(V2)
        self.publish()
        # A normal HTTP request on v2 must settle while v1 still owns the old SSE.
        body = {"model": "demo", "stream": True, "messages": [{"role": "user", "content": "ping"}]}
        headers = {"Host": HOST, "Authorization": "Bearer " + self.team, "Content-Type": "application/json"}
        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.web, timeout=TIMEOUT)) as client:
            client.request("POST", "/ai/v1/chat/completions", json.dumps(body), headers)
            with client.getresponse() as stream:
                self.assertEqual(stream.status, 200)
                self.assertIn(b"hello", stream.readline())
                old = stream.headers["X-Request-Id"]
                self.meter["id"] = V2
                self.publish()
                new = self.meter_request()
                self.drained(V2, configured=True, allowed=1, reportAcknowledged=1)
                row = self.rows()[V1]
                self.assertFalse(row["configured"])
                self.assertEqual((row["inFlight"], row["reportPending"], row["reportAcknowledged"]),
                                 (0, 1, 0))
                self.assertEqual(len(first.events), 1)
                self.origin.release.set()
                self.assertIn(b"data: [DONE]", stream.read())
        self.drained(V1, configured=False, reportAcknowledged=1, lastReport="acknowledged")
        self.assertEqual(first.events[-1]["usage"], {"inputTokens": 7, "outputTokens": 3})

        def rollback():
            result = self.admin.call("/rollback", {"baseRevision": 2, "revision": 1,
                                                   "reason": "Rollback with v2 SSE"})
            self.assertEqual(result["revision"], 3)
            self.revision = 3
            self.assertFalse(self.rows()[V2]["configured"])
            self.assertEqual(self.rows()[V2]["reportPending"], 1)

        self.origin.release.clear()
        cancelled = fixture["chat"](self.web, self.team, rollback)
        self.drained(V2, configured=False, reportAcknowledged=2, reportFailed=0)
        self.origin.release.set()
        restored = self.meter_request()
        self.drained(V1, configured=True, reportAcknowledged=2, reportFailed=0)
        for peer, expected in ((first, [(old, 1, 200), (restored, 3, 200)]),
                               (second, [(new, 2, 200), (cancelled, 2, 499)])):
            self.assertEqual([(e["requestId"], e["revision"], e["status"])
                              for e in peer.events if e["kind"] == "finish"], expected)
        self.assertFalse(self.origin.leaked)

    def test_unacknowledged_report_retries_against_original_peer(self):
        self.start()
        first, second = self.peer(V1, "finish"), self.peer(V2)
        first.finish = None
        self.publish()
        old = self.meter_request()
        self.assertTrue(first.paused.wait(TIMEOUT))
        self.meter["id"] = V2
        self.publish()
        self.meter_request()
        self.drained(V2, reportAcknowledged=1, reportRetries=0, reportFailed=0)
        self.assertEqual(self.rows()[V1]["reportPending"], 1)
        first.resume.set()
        self.drained(V1, configured=False, reportRetries=2, reportFailed=1,
                     lastReport="failed", lastAuthorization="allowed", reportAcknowledged=0)
        self.assertEqual([e["requestId"] for e in first.events if e["kind"] == "finish"], [old] * 3)
        self.assertEqual(len(second.events), 2)

    def test_idle_eviction_keeps_retired_sse_and_configured_placeholders(self):
        self.start()
        first = self.peer(V1)
        self.publish()

        def fill():
            # Keep the retired SSE active while newer, idle IDs fill the sample table.
            route = self.draft["routes"][1]
            ids = [f"missing-{n:03}" for n in range(512)]
            self.draft.update(aiTargets=[], policies=[{"id": key, "plugin": {"id": key}} for key in ids],
                              routes=[{**route, "id": key, "pathPrefix": "/" + key, "policyIds": [key]}
                                      for key in ids])
            self.publish()
            with contextlib.closing(http.client.HTTPConnection(LOCAL, self.web, timeout=TIMEOUT)) as client:
                for key in ids:
                    client.request("GET", "/" + key, headers={"Host": HOST})
                    with client.getresponse() as response:
                        self.assertEqual(response.status, 503)
                        response.read()
            rows = self.rows(evictions=1)
            self.assertEqual(set(rows), {V1, *ids})
            self.assertEqual(sum(not row["sampled"] for row in rows.values()), 1)
            self.assertFalse(rows[V1]["configured"])
            self.assertEqual(rows[V1]["reportPending"], 1)
            self.assertEqual(sum(rows[key]["unavailable"] for key in ids), 511)
            self.assertEqual(self.admin.call("/metrics")["plugins"]["unavailable"], 512)

        cancelled = fixture["chat"](self.web, self.team, fill)
        self.drained(V1, evictions=1, configured=False, reportAcknowledged=1)
        self.assertEqual((first.events[-1]["requestId"], first.events[-1]["status"]), (cancelled, 499))
        self.origin.release.set()

        # Even a completely disjoint, full configuration must leave all
        # historical samples intact. Placeholder rows cost no sample slots.
        self.draft.update(routes=[], policies=[
            {"id": f"policy-{n}", "plugin": {"id": f"cold-{n}"}} for n in range(4096)])
        self.publish()
        rows = self.rows(evictions=1)
        self.assertEqual(len(rows), 4096 + 512)
        self.assertEqual(sum(row["configured"] for row in rows.values()), 4096)
        self.assertTrue(all(row["configured"] != row["sampled"] for row in rows.values()))


if __name__ == "__main__":
    unittest.main()
