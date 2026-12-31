"""Compare offline diagnostics with isolated, explicitly configured loopback traffic."""
import contextlib
import http.server
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (Admin, HOST, LOCAL, fetch, fixture_ports, gateway,
                           random_password, running_server)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
PORTAL = "https://portal.example.org"
SOURCE = "198.51.100.42, 192.0.2.4"
COMPARE = "/simulate/compare"


class Origin(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        self.server.hits.append(self.path)
        self.send_response(200)
        self.send_header("Content-Length", "0")
        self.end_headers()


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class Simulation(unittest.TestCase):
    def setUp(self):
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        self.origin = running_server(stack, http.server.ThreadingHTTPServer, Origin)
        self.origin.hits = []
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-sim-"))
        ports = fixture_ports()
        self.port = ports["web"]
        self.guest = stack.enter_context(gateway(BINARY, folder, ports["admin"], False))
        self.admin = self.guest.session("local", random_password(), "admin", bootstrap=True)
        self.route = {"id": "orders", "listenerId": "web", "host": HOST,
                      "pathPrefix": "/api", "stripPrefix": True, "methods": ["GET"],
                      "serviceId": "orders", "action": "proxy", "policyIds": ["browser"]}
        self.service = {"id": "orders", "protocol": "http", "allowIps": ["198.51.100.0/24"],
                        "endpoints": [{"host": LOCAL, "port": self.origin.server_port}]}
        self.policy = {"id": "browser", "corsOrigins": [PORTAL], "corsHeaders": ["x-client"],
                       "denyIps": ["198.51.100.9"]}
        self.config = {
            "listeners": [{"id": "web", "port": self.port, "protocol": "http", "bind": LOCAL,
                           "trustedProxies": [LOCAL, "192.0.2.4"]}],
            "routes": [self.route], "services": [self.service], "policies": [self.policy],
        }
        self.sample = {"listenerId": "web", "host": HOST, "path": "/api/items", "peerIp": LOCAL,
                       "headers": {"X-Forwarded-For": SOURCE}}
        self.payload = {"baseRevision": 1, "config": self.config, "samples": [self.sample]}
        self.admin.call("/publish", {"baseRevision": 0, "config": self.config,
                                     "reason": "Loopback comparison"})

    def simulate(self, **kwargs):
        return self.admin.call("/simulate", {**self.sample, **kwargs, "config": self.config})

    def test_same_early_exit_as_live_policy_pipeline(self):
        allowed = {"Origin": PORTAL, "Access-Control-Request-Method": "GET",
                   "Access-Control-Request-Headers": "X-Client"}
        for forwarded, cors, outcome, status in [
            (SOURCE, {}, "pass", 200),
            (SOURCE, allowed, "preflight", 204),
            (SOURCE, {**allowed, "Origin": "https://other.example.org"}, "deny", 403),
            (SOURCE, {**allowed, "Access-Control-Request-Headers": "X-Unlisted"}, "deny", 403),
            ("198.51.100.9", allowed, "deny", 403),
            ("203.0.113.7", allowed, "deny", 403),
            ("not-an-ip", {}, "deny", 400),
            (None, {}, "deny", 400),
            (",".join([LOCAL] * 17), {}, "deny", 431),
        ]:
            with self.subTest(forwarded=forwarded, cors=cors):
                headers = {**cors, **({"X-Forwarded-For": forwarded} if forwarded else {})}
                method = "OPTIONS" if cors else "GET"
                result = self.simulate(headers=headers, method=method)
                self.assertEqual(result["policyIds"], ["browser"])
                self.assertEqual(result["peerSource"], "invalid" if status in (400, 431) else "forwarded")
                branch = result["branches"][0]
                self.assertEqual(branch["outcome"], outcome)
                self.assertEqual(branch.get("status"), status if status != 200 else None)
                fetch(self.port, "/api/items", status, method, headers=headers)
        self.assertEqual(self.origin.hits, ["/items"])
        self.assertEqual(self.simulate(peerIp="")["branches"][0]["outcome"], "unknown")
        result = self.simulate(peerIp="::ffff:198.51.100.7", headers={"X-Forwarded-For": "invalid"})
        self.assertEqual((result["peerSource"], result["branches"][0]["outcome"]), ("direct", "pass"))

    def test_compare_no_side_effects_and_full_cutover(self):
        self.route.update(canaryServiceId="trial", canaryPercent=100)
        self.config["services"].append(dict(self.service, id="trial", denyIps=["198.51.100.42"]))
        self.policy.update(apiKeyEnv="GATEPINE_KEY_EXAMPLE", ratePerSecond=1)
        self.payload["samples"] += [
            dict(self.sample, path="/missing"),
            dict(self.sample, path="/api/items?private=never-echo",
                 headers={**self.sample["headers"], "X-Probe": "private-marker"}),
        ]
        result = self.admin.call(COMPARE, self.payload)
        self.assertEqual(result["baseRevision"], 1)
        self.assertEqual([r["changed"] for r in result["results"]], [True, False, True])
        self.assertEqual(result["results"][1]["after"]["branches"][0]["status"], 404)
        first = result["results"][0]
        self.assertEqual(first["before"]["path"], "/items")
        primary, trial = first["after"]["branches"]
        self.assertEqual((primary["percent"], primary["outcome"]), (0, "pass"))
        self.assertEqual((trial["percent"], trial["status"]), (100, 403))
        self.assertGreaterEqual(len(primary["onlineChecks"]), 3)
        self.assertEqual(trial["onlineChecks"], [])
        for value in ("private-marker", "never-echo", "198.51.100.42", "GATEPINE_KEY_EXAMPLE"):
            self.assertNotIn(value, json.dumps(result))
        self.service.update(denyIps=["198.51.100.42"])
        primary, trial = self.simulate()["branches"]
        self.assertEqual((primary["status"], trial["status"]), (403, 403))
        self.assertEqual(self.origin.hits, [])
        self.assertEqual(self.admin.call("/metrics")["requests"], 0)
        self.assertEqual(self.admin.call("/config")["revision"], 1)

    def test_compare_access_revision_and_input_bounds(self):
        self.guest.call(COMPARE, {}, expected=(401,))
        for scope in ("metrics:read", "config:read"):
            key = self.admin.call("/tokens", {"name": "probe-" + scope.split(":")[0],
                                               "kind": "skill", "role": "viewer", "scopes": [scope]})
            reader = Admin(self.admin.port, key["token"])
            reader.call(COMPARE, self.payload, expected=(200,) if scope == "config:read" else (403,))
        self.admin.call(COMPARE, dict(self.payload, baseRevision=0), expected=(409,))
        for samples in ([], [self.sample] * 33, [{"listenerId": "missing"}]):
            self.admin.call(COMPARE, dict(self.payload, samples=samples), expected=(422,))
        for extra in ({"peerIp": "127.0.0.1:8080"}, {"operationId": "never-echo"}, {"path": "/../"}):
            invalid = [self.sample, {**self.sample, **extra}]
            error = self.admin.call(COMPARE, dict(self.payload, samples=invalid), expected=(422,))
            self.assertIn("第 2 个样例", error["error"])
            self.assertNotIn("never-echo", error["error"])
        boundary = dict(self.sample, query={"q": ""})
        boundary["query"]["q"] = "a" * (32768 - len(json.dumps(boundary, separators=(",", ":"))))
        maximum = self.admin.call(COMPARE, dict(self.payload, samples=[self.sample] * 31 + [boundary]))
        self.assertEqual(len(maximum["results"]), 32)
        boundary["query"]["q"] += "b"
        self.admin.call(COMPARE, dict(self.payload, samples=[boundary]), expected=(422,))
        removed = self.admin.call(COMPARE, dict(self.payload, config={}))["results"][0]
        self.assertTrue(removed["changed"])
        self.assertEqual(removed["after"]["action"], "noMatch")
        self.assertNotIn("status", removed["after"]["branches"][0])

    def test_reference_changes_and_dynamic_limits(self):
        self.route.update(note="备注")
        self.service.update(note="上游")
        self.policy.update(note="策略备注")
        self.assertFalse(self.admin.call(COMPARE, self.payload)["results"][0]["changed"])
        self.service["endpoints"][0]["host"] = "example.invalid"
        comparison = self.admin.call(COMPARE, self.payload)["results"][0]
        self.assertEqual(comparison["before"], comparison["after"])
        self.assertTrue(comparison["changed"])
        self.assertTrue(comparison["changes"])
        self.policy.update(maxBodyBytes=100, apiKeyEnv="GATEPINE_KEY_EXAMPLE")
        headers = {**self.sample["headers"], "Origin": PORTAL, "Access-Control-Request-Method": "GET"}
        branch = self.simulate(method="OPTIONS", headers=headers)["branches"][0]
        self.assertEqual(branch["status"], 204)
        self.assertFalse(any("密钥" in v for v in branch["onlineChecks"]))
        headers["Content-Length"] = "101"
        over = self.simulate(method="OPTIONS", headers=headers)["branches"][0]
        self.assertEqual(over["status"], 413)
        self.assertEqual(self.origin.hits, [])


if __name__ == "__main__":
    unittest.main()
