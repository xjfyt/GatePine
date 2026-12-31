"""Compare published affinity with real loopback traffic and offline simulation."""
import contextlib
import hashlib
import http.client
import http.server
import ipaddress
import json
import math
import os
import socketserver
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (HOST, LOCAL, TAIL, TIMEOUT, fixture_ports, gateway,
                           random_password, running_server)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
XFF = "X-Forwarded-For"
OLD, NEW, OTHER = ("GATEPINE_KEY_" + k for k in ("ORCHID", "ORCHID_NEXT", "IRIS"))
CLIENT = "192.0.2.1"
TRIAL = "192.0.2.5"
BOUNDARY = "192.0.2.9"
PORTAL = "https://portal.example.org"
IP = {"source": "clientIp", "sticky": True}
CONSUMER = {"source": "consumer", "sticky": True}


def digest(domain, *fields):
    encoded = (b"gp.affinity.v1." + domain, *fields)
    return hashlib.sha256(b"".join(len(x).to_bytes(4, "big") + x for x in encoded)).digest()


def winners(key, service):
    # Independent floating-point oracle for the ephemeral origin ports.
    # Allow a fixed-point rounding tie. The Rust tests pin exact tie behavior.
    scores = {}
    for node in service["endpoints"]:
        port = node["port"]
        tag = digest(b"endpoint", service["id"].encode(), b"http", LOCAL.encode(),
                     port.to_bytes(2, "big"))
        h = int.from_bytes(digest(b"rank", key, tag)[:8], "big") | 1
        scores[port] = (64 - math.log2(h)) / (node.get("weight") or 1)
    return {port for port, value in scores.items() if value <= min(scores.values()) + 2**-30}


class Origin(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def log_message(self, *_):
        pass

    def do_GET(self):
        s = self.server
        s.hits.append(s.label)
        if "X-API-Key" in self.headers:
            s.received_key = True
        if self.path == "/pending" and s.waiting:
            s.waiting.set()
            s.release.wait(TIMEOUT)
            self.close_connection = True
            return
        if s.disconnect or (self.path == "/retry" and len(s.hits) == 1):
            self.close_connection = True
            return
        stream = self.path == "/events"
        body = f"data: {s.label}\n\n".encode() if stream else s.label.encode()
        self.send_response(s.status)
        if stream:
            self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body) + (len(TAIL) if stream else 0)))
        self.end_headers()
        self.wfile.write(body)
        if stream and s.release.wait(TIMEOUT):
            self.wfile.write(TAIL)

    do_POST = do_GET


class Plugin(socketserver.StreamRequestHandler):
    """Keep just enough metadata to distinguish authorizations and completions."""
    timeout = TIMEOUT

    def handle(self):
        size = int.from_bytes(self.rfile.read(4), "big")
        if not 0 < size <= 16384:
            return
        req = json.loads(self.rfile.read(size))
        self.server.calls.append((req["kind"], req.get("consumerPolicy"), req.get("consumer"),
                                  req["requestId"], req.get("status"), "bearer" in req))
        action = "ack" if req["kind"] == "finish" else self.server.action
        reply = json.dumps({"version": 1, "requestId": req["requestId"], "action": action}).encode()
        self.wfile.write(len(reply).to_bytes(4, "big") + reply)
        if action == "ack":
            self.server.finished.set()


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class Affinity(unittest.TestCase):
    def setUp(self):
        self.stack = stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        self.nodes, self.endpoints, self.hits = {}, {}, []
        for name in "ABC":
            node = running_server(stack, http.server.ThreadingHTTPServer, Origin)
            node.label, node.hits, node.status = name, self.hits, 200
            node.received_key = node.disconnect = False
            node.waiting = None
            self.nodes[name] = node
            self.endpoints[name] = {"host": LOCAL, "port": node.server_port}
        ports = fixture_ports()
        self.port, self.control = ports["web"], ports["admin"]
        self.listener = {"id": "web", "protocol": "http", "bind": LOCAL, "port": self.port,
                         "trustedProxies": [LOCAL, "2001:db8:1::/48"]}
        self.stable = {"id": "stable", "protocol": "http",
                       "endpoints": [self.endpoints[k] for k in "AB"]}
        self.trial = {"id": "trial", "protocol": "http", "endpoints": [self.endpoints["C"]]}
        self.route = {"id": "orders", "listenerId": "web", "host": HOST, "action": "proxy",
                      "pathPrefix": "/", "serviceId": "stable", "affinity": IP}
        self.user = {"id": "orchid", "keyEnvs": [OLD]}
        self.policy = {"id": "users", "consumers": [self.user, {"id": "iris", "keyEnvs": [OTHER]}]}
        self.config = {"listeners": [self.listener], "routes": [self.route],
                       "services": [self.stable, self.trial], "policies": [self.policy]}
        self.env = {name: random_password() for name in (OLD, NEW, OTHER)}
        self.password = random_password()
        self.folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-affinity-"))
        self.live = stack.enter_context(contextlib.ExitStack())
        self.version = 0

    def start(self):
        self.live.close()
        guest = self.live.enter_context(gateway(BINARY, self.folder, self.control,
                                                bool(self.version), extra_env=self.env))
        self.admin = guest.session("local", self.password, "admin", bootstrap=not self.version)
        self.assertEqual(self.admin.call("/config")["revision"], self.version)
        self.conn = self.live.enter_context(contextlib.closing(
            http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)))

    def publish(self):
        if not self.version:
            self.start()
        result = self.admin.call("/publish", {"baseRevision": self.version, "config": self.config,
                                              "reason": "Affinity loopback verification"})
        self.version += 1
        self.assertEqual(result["revision"], self.version)

    def rollback(self, revision):
        result = self.admin.call("/rollback", {"baseRevision": self.version, "revision": revision,
                                               "reason": "Revert affinity test"})
        self.version += 1
        self.assertEqual(result["revision"], self.version)

    def request(self, ip=CLIENT, *, path="/", key=None, method="GET", status=200, **headers):
        fields = {"Host": HOST, **headers}
        if ip is not None:
            fields[XFF] = ip
        if key:
            fields["X-API-Key"] = self.env[key]
        self.conn.request(method, path, headers=fields)
        with self.conn.getresponse() as response:
            raw = response.read()
            self.assertEqual(response.status, status)
            if status == 200:
                return raw.decode()

    def sample(self, ip=CLIENT, peer=LOCAL):
        return {"listenerId": "web", "host": HOST, "path": "/", "peerIp": peer,
                "headers": {XFF: ip} if ip is not None else {}}

    def simulate(self, ip=CLIENT, peer=LOCAL):
        return self.admin.call("/simulate", {"config": self.config, **self.sample(ip, peer)})

    def assert_active(self, *labels):
        expected = sorted(f"{LOCAL}:{self.nodes[name].server_port}" for name in labels)
        deadline = time.monotonic() + 3
        while True:
            rows = self.admin.call("/metrics")["health"]
            active = sorted(h["endpoint"] for h in rows for _ in range(h["inFlight"]))
            if active == expected or time.monotonic() >= deadline:
                self.assertEqual(active, expected)
                return
            time.sleep(.025)

    def test_canary_boundaries_compare_rollback_and_restart(self):
        self.route.update(canaryServiceId="trial", canaryPercent=11, affinity={"source": "clientIp"})
        self.publish()
        vectors = {CLIENT: 52, "::ffff:" + CLIENT: 52, "192.0.2.3": 73, TRIAL: 0,
                   BOUNDARY: 11, "2001:db8::7": 50, f"{TRIAL}, {CLIENT}, 2001:db8:1::5": 52}
        for percent in (11, 12, 51, 52, 53, 100):
            self.route["canaryPercent"] = percent
            if percent != 11:
                self.publish()
            for ip, bucket in vectors.items():
                with self.subTest(percent=percent, ip=ip):
                    trial = bucket < percent
                    info = self.simulate(ip)
                    self.assertEqual(info["target"], "stable")
                    self.assertEqual([b["percent"] for b in info["branches"]], [100 - percent, percent])
                    self.assertEqual(info["affinity"], {"source": "clientIp", "sticky": False,
                                     "candidateServiceId": "trial" if trial else "stable"})
                    self.assertEqual(self.request(ip) == "C", trial)
            if percent == 11:
                self.assertCountEqual([self.request(), self.request()], ["A", "B"])
                candidate = dict(self.config, routes=[dict(self.route, canaryPercent=12)])
                comparison = self.admin.call("/simulate/compare", {
                    "baseRevision": self.version, "config": candidate,
                    "samples": [self.sample(BOUNDARY)]})["results"][0]
                self.assertEqual([comparison[v]["affinity"]["candidateServiceId"]
                                  for v in ("before", "after")], ["stable", "trial"])
        self.rollback(1)
        for restart in (False, True):
            if restart:
                self.start()
            self.assertIn(self.request(BOUNDARY), ("A", "B"))
            self.assertEqual(self.request(TRIAL), "C")

    def test_trust_and_service_denials_match_simulation(self):
        self.route.update(canaryServiceId="trial", canaryPercent=10)
        self.publish()
        for ip, status in ((None, 400), ("bad", 400), (",".join([CLIENT] * 17), 431)):
            report = self.simulate(ip)
            self.assertEqual(report["affinity"], IP)
            self.assertEqual(report["branches"][0]["status"], status)
            self.request(ip, status=status)
        self.assertEqual(self.simulate(TRIAL, peer="")["affinity"], IP)
        self.trial["denyIps"] = [TRIAL]
        self.publish()
        report = self.simulate(TRIAL)
        self.assertEqual(report["affinity"]["candidateServiceId"], "trial")
        self.assertEqual(report["branches"][1]["status"], 403)
        self.request(TRIAL, status=403)
        self.stable["denyIps"] = [TRIAL]
        self.trial["denyIps"] = []
        self.publish()
        self.assertEqual(self.simulate(TRIAL)["affinity"], IP)
        self.request(TRIAL, status=403)
        self.assertEqual(self.hits, [])
        self.listener["trustedProxies"] = []
        self.publish()
        direct = self.request(None)
        for ip in (TRIAL, CLIENT, "bad"):
            self.assertEqual(self.request(ip), direct)
            self.assertEqual(self.simulate(ip)["affinity"]["candidateServiceId"],
                             "trial" if direct == "C" else "stable")

    def test_weighted_nodes_reorder_expansion_removal_and_restart(self):
        def assignments():
            results = {}
            for i in range(1, 97):
                ip = f"192.0.2.{i}"
                key = digest(b"ip", b"orders", b"\x04" + ipaddress.ip_address(ip).packed)
                node = self.request(ip)
                self.assertIn(self.nodes[node].server_port, winners(key, self.stable), ip)
                results[ip] = node
            return results

        self.publish()
        initial = assignments()
        self.endpoints["B"]["weight"] = 3
        self.publish()
        weighted = assignments()
        self.assertTrue(all(weighted[ip] == "B" for ip in initial if initial[ip] == "B"))
        self.stable["endpoints"].reverse()
        self.endpoints["A"]["weight"] = 1
        self.publish()
        self.assertEqual(assignments(), weighted)
        self.stable["endpoints"].append(self.endpoints["C"])
        self.publish()
        expanded = assignments()
        self.assertTrue(all(expanded[ip] in ("C", weighted[ip]) for ip in weighted))
        self.start()
        self.assertEqual(assignments(), expanded)
        self.stable["endpoints"].pop()
        self.publish()
        self.assertEqual(assignments(), weighted)
        self.rollback(1)
        self.endpoints["B"]["weight"] = 1
        self.assertEqual(assignments(), initial)

    def test_sticky_requests_leave_the_legacy_round_robin_cursor_untouched(self):
        plain = dict(self.route, id="plain", pathPrefix="/plain")
        del plain["affinity"]
        self.config["routes"].append(plain)
        self.publish()
        self.assertNotIn("affinity", self.admin.call("/config")["config"]["routes"][1])
        self.assertNotIn("affinity", self.admin.call("/simulate", {
            **self.sample(), "config": self.config, "path": "/plain"}))
        selected = self.request()
        first = self.request(path="/plain")
        for i in range(1, 9):
            self.assertEqual(self.request(path=f"/?change={i}", Cookie=f"session={i}"), selected)
            self.assertEqual(self.request(path="/plain") == first, i % 2 == 0)

    def test_old_sse_survives_drain_and_backup_takes_over(self):
        self.stable["endpoints"].append(dict(self.endpoints["C"], backup=True))
        self.publish()
        preferred = self.request()
        other = "A" if preferred == "B" else "B"
        self.assertIn(preferred, ("A", "B"))
        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)) as c:
            c.request("GET", "/events", headers={"Host": HOST, XFF: CLIENT})
            with c.getresponse() as stream:
                self.assertEqual(stream.status, 200)
                self.assertEqual(stream.readline(), f"data: {preferred}\n".encode())
                self.endpoints[preferred]["drain"] = True
                self.publish()
                self.assertEqual(self.request(), other)
                self.endpoints[other]["drain"] = True
                self.publish()
                self.assertEqual(self.request(), "C")
                self.assert_active(preferred)
                self.nodes[preferred].release.set()
                self.assertEqual(stream.read(), b"\n" + TAIL)
        self.rollback(1)
        self.assertEqual(self.request(), preferred)
        self.assert_active()

    def test_passive_ejection_never_replays_started_responses_or_posts(self):
        self.stable["retries"] = 1
        self.publish()
        first = self.request()
        other = "A" if first == "B" else "B"
        self.nodes[first].disconnect = True
        self.request(method="POST", status=502)
        self.nodes[first].disconnect = False
        self.nodes[first].status = 503
        for _ in range(2):
            self.request(status=503)
        self.assertEqual(self.hits, [first] * 4)
        self.assertEqual(self.request(), other)
        down = [h for h in self.admin.call("/metrics")["health"] if not h["healthy"]]
        self.assertEqual([h["endpoint"] for h in down], [f"{LOCAL}:{self.nodes[first].server_port}"])

    def test_outstanding_retry_stays_on_the_original_revision_after_cutover(self):
        self.route.update(canaryServiceId="trial", canaryPercent=10, requestId=True)
        self.stable["retries"] = 1
        self.publish()
        first = self.request()
        other = "A" if first == "B" else "B"
        node = self.nodes[first]
        node.waiting = threading.Event()
        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)) as c:
            c.request("GET", "/pending", headers={"Host": HOST, XFF: CLIENT})
            try:
                self.assertTrue(node.waiting.wait(TIMEOUT))
                self.route["canaryPercent"] = 100
                self.stable["retries"] = 0
                self.publish()
                self.assertEqual(self.request(), "C")
                self.assert_active(first)
            finally:
                node.release.set()
            with c.getresponse() as response:
                self.assertEqual(response.status, 200)
                self.assertEqual(response.read(), other.encode())
                request_id = response.headers["X-Request-ID"]
        self.assertEqual(self.hits, [first, first, "C", other])
        self.assert_active()
        rows = self.admin.call("/metrics")["logs"]
        record = next(row for row in rows if row["requestId"] == request_id)
        self.assertEqual((record["revision"], record["service"], record["canary"]),
                         (1, "stable", False))
        self.assertEqual(record["upstream"], f"{LOCAL}:{self.nodes[other].server_port}")

    def test_consumer_survives_key_rotation_and_reordering_without_plugin(self):
        self.route.update(policyIds=["users"], affinity=CONSUMER)
        self.user["rpm"] = 3
        self.publish()
        self.assertEqual(self.simulate()["affinity"], CONSUMER)
        self.request(status=401)
        selected = self.request(key=OLD)
        key = digest(b"consumer", b"orders", b"users", b"orchid")
        self.assertIn(self.nodes[selected].server_port, winners(key, self.stable))
        self.user["keyEnvs"].append(NEW)
        self.policy["consumers"].reverse()
        self.publish()
        self.assertEqual(self.request(TRIAL, key=NEW), selected)
        self.user["keyEnvs"] = [NEW]
        self.publish()
        self.request(key=OLD, status=401)
        self.assertEqual(self.request(BOUNDARY, key=NEW), selected)
        self.request(key=NEW, status=429)
        iris = self.request(key=OTHER)
        key = digest(b"consumer", b"orders", b"users", b"iris")
        self.assertIn(self.nodes[iris].server_port, winners(key, self.stable))
        rows = self.admin.call("/metrics")["consumers"]
        self.assertEqual({r["consumer"]: r["requests"] for r in rows}, {"orchid": 3, "iris": 1})
        self.assertFalse(any(n.received_key for n in self.nodes.values()))

    @unittest.skipUnless(os.name == "posix", "plugin transport needs Unix sockets")
    def test_consumer_preflight_acl_and_one_authorization_for_retried_canary(self):
        root = self.stack.enter_context(tempfile.TemporaryDirectory(prefix="gp-af-", dir="/tmp"))
        self.env["GATEPINE_PLUGIN_DIR"] = root
        server = self.stack.enter_context(socketserver.UnixStreamServer(root + "/usage.sock", Plugin))
        server.action, server.calls, server.finished = "forbidden", [], threading.Event()
        thread = threading.Thread(target=server.serve_forever, args=(.05,), daemon=True)
        thread.start()
        self.stack.callback(thread.join)
        self.stack.callback(server.shutdown)
        self.route.update(policyIds=["users", "meter"], affinity=CONSUMER,
                          canaryServiceId="trial", canaryPercent=100)
        self.config["policies"].append({"id": "meter", "plugin": {
            "id": "usage", "timeoutMs": 2000, "report": True}})
        self.policy.update(corsOrigins=[PORTAL])
        self.user["rpm"] = 2
        self.stable["endpoints"] = [self.endpoints["A"]]
        self.trial.update(endpoints=[self.endpoints[k] for k in "BC"], retries=1)
        for service in (self.stable, self.trial):
            service["denyIps"] = [CLIENT]
            self.publish()
            self.request(key=OLD, status=403)
            del service["denyIps"]
        self.publish()
        self.assertEqual(self.simulate()["affinity"], CONSUMER)
        self.request(method="OPTIONS", status=204, **{"Origin": PORTAL,
                     "Access-Control-Request-Method": "GET", "Access-Control-Request-Headers": "X-API-Key"})
        self.request(status=401)
        self.assertFalse(server.calls)
        self.request(key=OLD, status=403)
        self.assertEqual(len(server.calls), 1)
        self.assertFalse(self.hits)
        server.action = "allow"
        # The first origin closes before sending headers. Only the second succeeds.
        selected = self.request(key=OLD, path="/retry")
        self.assertTrue(server.finished.wait(TIMEOUT))
        self.request(key=OLD, status=429)
        self.assertCountEqual(self.hits, ["B", "C"])
        self.assertEqual(self.hits[-1], selected)
        key = digest(b"consumer", b"orders", b"users", b"orchid")
        self.assertIn(self.nodes[self.hits[0]].server_port, winners(key, self.trial))
        self.assertEqual([row[:3] for row in server.calls],
                         [(kind, "users", "orchid") for kind in ("authorize", "authorize", "finish")])
        denied, allowed, finished = server.calls
        self.assertNotEqual(denied[3], allowed[3])
        self.assertEqual(allowed[3], finished[3])
        self.assertEqual(finished[4], 200)
        self.assertFalse(any(row[5] for row in server.calls))
        self.assertFalse(any(n.received_key for n in self.nodes.values()))

    def test_invalid_combinations_fail_before_publication_or_origin_contact(self):
        self.config["policies"].append({"id": "single", "apiKeyEnv": OTHER})
        self.publish()
        for change in ({"affinity": {"source": "clientIp"}},
                       {"affinity": CONSUMER},
                       {"affinity": CONSUMER, "policyIds": ["single"]},
                       {"affinity": CONSUMER, "policyIds": ["users"], "canaryServiceId": "trial",
                        "canaryPercent": 99},
                       {"affinity": {"source": "consumer"}, "policyIds": ["users"]},
                       {"action": "redirect", "serviceId": "", "redirect": "https://site.example.org/"}):
            with self.subTest(change=change):
                cfg = dict(self.config, routes=[dict(self.route, **change)])
                self.admin.call("/simulate", {**self.sample(), "config": cfg}, expected=(422,))
                for endpoint in ("/preview", "/publish"):
                    self.admin.call(endpoint, {"config": cfg, "baseRevision": self.version,
                                               "reason": "Invalid affinity"}, expected=(422,))
        for affinity in ({}, {"source": "header"}, dict(IP, header="Cookie"), dict(IP, sticky=1)):
            cfg = dict(self.config, routes=[dict(self.route, affinity=affinity)])
            self.admin.call("/simulate", {**self.sample(), "config": cfg}, expected=(422,))
        self.assertFalse(self.hits)
        self.assertEqual(self.admin.call("/config")["revision"], 1)
        self.assertIn(self.request(), ("A", "B"))


if __name__ == "__main__":
    unittest.main()
