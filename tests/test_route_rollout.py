"""Exercise published routing and policy changes on real loopback connections."""
import contextlib
import copy
import http.client
import http.server
import json
import os
import sys
import tempfile
import unittest
import uuid
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (HOST, LOCAL, TIMEOUT, fetch, fixture_ports, gateway,
                           random_password, running_server)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")


class Origin(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def do_GET(self):
        self.server.hits.append(self.path)
        body = json.dumps({
            "service": self.server.name, "path": self.path,
            "incoming": self.headers.get_all("X-Discard", []),
            "kept": self.headers.get("X-Keep"),
            "ids": self.headers.get_all("X-Request-ID", []),
        }).encode()
        self.send_response(self.server.status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("X-Origin-Only", "one")
        self.send_header("x-origin-only", "two")
        self.send_header("X-Keep", "yes")
        self.send_header("X-Request-ID", "origin-supplied")
        self.end_headers()
        self.wfile.write(body)


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class RouteRollout(unittest.TestCase):
    def setUp(self):
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        self.origins = {}
        services = []
        for name in ("stable", "trial"):
            origin = running_server(stack, http.server.ThreadingHTTPServer, Origin)
            origin.name, origin.hits, origin.status = name, [], 200
            self.origins[name] = origin
            services.append({"id": name, "protocol": "http", "endpoints": [
                {"host": LOCAL, "port": origin.server_port}]})
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-rollout-"))
        ports = fixture_ports()
        self.port = ports["web"]
        guest = stack.enter_context(gateway(BINARY, folder, ports["admin"], False))
        self.admin = guest.session("local", random_password(), "admin", bootstrap=True)
        self.route = {"listenerId": "web", "id": "catalog", "host": HOST, "pathPrefix": "/api",
                      "action": "proxy", "serviceId": "stable", "policyIds": ["edge"]}
        self.policy = {"id": "edge", "note": "目录入口 · 响应整理"}
        self.config = {
            "listeners": [{"id": "web", "bind": LOCAL, "port": self.port, "protocol": "http"}],
            "services": services, "routes": [self.route], "policies": [self.policy],
        }
        self.version = 0
        self.publish()
        # Keep one downstream connection across revisions, route choices and header edits.
        self.conn = stack.enter_context(contextlib.closing(
            http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)))

    def publish(self):
        result = self.admin.call("/publish", {"baseRevision": self.version, "config": self.config,
                                              "reason": "Loopback route rollout"})
        self.assertEqual(result["revision"], self.version + 1)
        self.version = result["revision"]

    def simulate(self, path):
        return self.admin.call("/simulate", {"listenerId": "web", "host": HOST,
                                             "path": path, "config": self.config})

    def get(self, path="/api"):
        self.conn.putrequest("GET", path, skip_host=True)
        self.conn.putheader("Host", HOST)
        self.conn.putheader("X-Discard", "client-one")
        self.conn.putheader("x-discard", "client-two")
        self.conn.putheader("X-Keep", "client")
        self.conn.endheaders()
        response = self.conn.getresponse()
        body = response.read()
        self.assertEqual(response.status, 200)
        return response.headers, json.loads(body)

    def test_exact_path_both_matchers_and_normalized_forwarding(self):
        # Exercise the indexed path lookup (at least 32 routes) and the linear simulator.
        self.config["routes"].extend(dict(self.route, id=f"other-{i}", pathPrefix=f"/other-{i}")
                                     for i in range(32))
        self.config["routes"].append(dict(self.route, id="exact", exactPath=True,
                                          serviceId="trial", rewritePrefix="/v2"))
        self.publish()
        for path, route, service, forwarded in [
            ("/api", "exact", "trial", "/v2"),
            ("/a%70i?x=a%20b", "exact", "trial", "/v2?x=a%20b"),
            ("/api/", "catalog", "stable", "/api/"),
            ("/api/orders?x=1", "catalog", "stable", "/api/orders?x=1"),
        ]:
            with self.subTest(path=path):
                plan = self.simulate(path)
                self.assertEqual((plan["routeId"], plan["target"], plan["path"]),
                                 (route, service, forwarded.split("?")[0]))
                _, body = self.get(path)
                self.assertEqual((body["service"], body["path"]), (service, forwarded))
        self.assertEqual(self.simulate("/apix")["action"], "noMatch")
        fetch(self.port, "/apix", 404)
        fetch(self.port, "/api//orders", 400)
        self.config["routes"] = [self.config["routes"][-1]]
        self.publish()
        fetch(self.port, "/api/orders", 404)
        self.assertEqual(self.get("/api?x=1")[1]["path"], "/v2?x=1")

    def test_generated_id_survives_header_rewrites_and_changes_on_keep_alive(self):
        self.route.update(requestId=True)
        self.policy.update(responseHeaders={"X-Request-ID": "policy-supplied"})
        self.publish()
        seen = set()
        for _ in range(3):
            self.conn.request("GET", "/api", headers={"Host": HOST,
                              "X-Request-Id": "from-client", "Connection": "x-request-id"})
            response = self.conn.getresponse()
            self.assertEqual(response.status, 200)
            ids = response.headers.get_all("X-Request-ID")
            self.assertEqual(len(ids), 1)
            self.assertEqual(uuid.UUID(ids[0]).version, 4)
            self.assertEqual(json.loads(response.read())["ids"], ids)
            seen.add(ids[0])
        self.assertEqual(len(seen), 3)
        rows = self.admin.call("/metrics")["logs"]
        self.assertEqual({row["requestId"] for row in rows}, seen)
        self.assertTrue(all(row["reason"] == "upstream" and "canary" not in row for row in rows))
        self.route.update(requestId=False)
        self.publish()
        headers, body = self.get()
        self.assertEqual(headers["X-Request-Id"], "policy-supplied")
        self.assertEqual(body["ids"], [])
        self.assertNotIn("requestId", self.admin.call("/metrics")["logs"][0])

    def test_request_id_on_local_rejection_and_unmatched_request(self):
        self.route.update(requestId=True)
        self.config["services"][0]["denyIps"] = [LOCAL]
        self.publish()
        for path, status in (("/api", 403), ("/other", 404)):
            self.conn.request("GET", path, headers={"Host": HOST})
            res = self.conn.getresponse()
            self.assertEqual(res.status, status)
            res.read()
            row = self.admin.call("/metrics")["logs"][0]
            self.assertEqual(row["reason"], "forbidden" if status == 403 else "unmatched")
            self.assertEqual(row.get("requestId"), res.headers.get("X-Request-ID"))
            self.assertEqual("requestId" in row, status == 403)

    def test_full_cutover_simulation_and_rollback(self):
        self.assertEqual(self.get()[1]["service"], "stable")
        self.route.update(canaryServiceId="trial", canaryPercent=100, stripPrefix=True)
        self.publish()
        plan = self.simulate("/api/live?rev=2")
        self.assertEqual((plan["target"], plan["canaryServiceId"], plan["canaryPercent"]),
                         ("stable", "trial", 100))
        self.assertEqual(self.origins["trial"].hits, [])
        _, body = self.get("/api/live?rev=2")
        self.assertEqual((body["service"], body["path"]), ("trial", "/live?rev=2"))
        result = self.admin.call("/rollback", {"baseRevision": self.version, "revision": 1,
                                               "reason": "Revert staged service"})
        self.assertEqual(result["revision"], 3)
        _, body = self.get("/api/live")
        self.assertEqual((body["service"], body["path"]), ("stable", "/api/live"))
        self.assertEqual(self.origins["trial"].hits, ["/live?rev=2"])

    def test_mixed_requests_and_service_accounting(self):
        self.route.update(canaryServiceId="trial", canaryPercent=50)
        self.publish()
        # Check both origins without assuming any specific random sequence or exact split.
        counts = Counter(self.get()[1]["service"] for _ in range(80))
        self.assertEqual(set(counts), set(self.origins))
        metrics = self.admin.call("/metrics")
        self.assertTrue(all(row["canary"] == (row["service"] == "trial") for row in metrics["logs"]))
        self.assertEqual({s["id"]: s["requests"] for s in metrics["services"]}, dict(counts))
        self.assertEqual({k: len(v.hits) for k, v in self.origins.items()}, dict(counts))

    def test_both_service_acls_apply_and_unhealthy_trial_never_spills_to_primary(self):
        self.route.update(canaryServiceId="trial", canaryPercent=100)
        for service in self.config["services"]:
            service["denyIps"] = ["127.0.0.0/8"]
            self.publish()
            fetch(self.port, "/api", 403)
            del service["denyIps"]
        self.assertFalse(any(o.hits for o in self.origins.values()))
        self.origins["trial"].status = 503
        self.publish()
        # The first three failures remove the only trial node from rotation.
        for _ in range(4):
            fetch(self.port, "/api", 503)
        self.assertEqual(len(self.origins["trial"].hits), 3)
        self.assertEqual(self.origins["stable"].hits, [])

    def test_invalid_rollouts_do_not_change_published_revision(self):
        for patch in [
            {"canaryPercent": 10}, {"canaryServiceId": "trial"},
            {"canaryServiceId": "trial", "canaryPercent": 101},
            {"canaryServiceId": "stable", "canaryPercent": 1},
            {"canaryServiceId": "missing", "canaryPercent": 1},
            {"canaryServiceId": "trial", "canaryPercent": 5, "action": "redirect",
             "serviceId": "", "redirect": "/replacement"},
        ]:
            with self.subTest(patch=patch):
                cfg = copy.deepcopy(self.config)
                cfg["routes"][0].update(patch)
                self.admin.call("/preview", {"baseRevision": 1, "config": cfg}, expected=(422,))
        self.route.update(canaryServiceId="trial", canaryPercent=1)
        self.admin.call("/preview", {"baseRevision": 1, "config": self.config})
        self.config["services"][1]["protocol"] = "tcp"
        self.admin.call("/publish", {"baseRevision": 1, "config": self.config,
                                     "reason": "Reject incompatible trial"}, expected=(422,))
        self.assertEqual(self.admin.call("/config")["revision"], 1)
        self.assertEqual(self.get()[1]["service"], "stable")

    def test_stream_routes_reject_http_fields_before_binding(self):
        # The simulator validates a draft without trying to take over the live HTTP socket.
        self.config["listeners"][0]["protocol"] = "tcp"
        for service in self.config["services"]:
            service["protocol"] = "tcp"
        self.config["routes"] = [{"id": "raw", "listenerId": "web", "action": "proxy",
                                  "serviceId": "stable"}]
        self.assertEqual(self.simulate("/")["target"], "stable")
        for patch in [{"exactPath": True}, {"canaryServiceId": "trial", "canaryPercent": 50}]:
            with self.subTest(patch=patch):
                cfg = copy.deepcopy(self.config)
                cfg["routes"][0].update(patch)
                self.admin.call("/simulate", {"config": cfg, "listenerId": "web"}, expected=(422,))
        self.assertEqual(self.get()[1]["service"], "stable")

    def test_header_removal_handles_all_values_and_changes_without_reconnecting(self):
        original, before = self.get()
        downstream = self.conn.sock
        self.assertIsNotNone(downstream)
        self.assertEqual(before["incoming"], ["client-one", "client-two"])
        self.assertEqual(original.get_all("X-Origin-Only"), ["one", "two"])
        self.policy.update(removeRequestHeaders=["X-DISCARD"], removeResponseHeaders=["x-Origin-Only"])
        self.publish()
        saved = self.admin.call("/config")["config"]["policies"][0]
        self.assertEqual(saved["note"], self.policy["note"])
        headers, body = self.get()
        self.assertEqual(body["incoming"], [])
        self.assertIsNone(headers.get_all("X-Origin-Only"))
        self.assertEqual((body["kept"], headers["X-Keep"]), ("client", "yes"))
        self.policy.update(removeRequestHeaders=[], removeResponseHeaders=[])
        self.publish()
        headers, body = self.get()
        self.assertEqual(body["incoming"], before["incoming"])
        self.assertEqual(headers.get_all("X-Origin-Only"), original.get_all("X-Origin-Only"))
        self.assertIs(self.conn.sock, downstream)

    def test_policy_header_and_note_validation(self):
        for patch in [
            {"note": "two\nlines"}, {"note": "路" * 513},
            {"removeRequestHeaders": ["Host"]}, {"removeResponseHeaders": ["Content-Length"]},
            {"removeResponseHeaders": ["grpc-status"]}, {"removeRequestHeaders": ["X-A", "x-a"]},
            {"removeRequestHeaders": ["X-A"], "requestHeaders": {"x-a": "value"}},
            {"removeResponseHeaders": ["X-A"], "responseHeaders": {"x-a": "value"}},
            {"removeRequestHeaders": [f"X-Header-{i}" for i in range(33)]},
            {"removeResponseHeaders": ["x" * 129]},
        ]:
            with self.subTest(patch=patch):
                cfg = copy.deepcopy(self.config)
                cfg["policies"][0].update(patch)
                self.admin.call("/preview", {"baseRevision": 1, "config": cfg}, expected=(422,))
