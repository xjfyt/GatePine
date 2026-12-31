"""Integration coverage for explicitly configured service metadata and telemetry."""
import contextlib
import http.client
import http.server
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (HOST, LOCAL, TIMEOUT, fetch, fixture_ports, gateway,
                           random_password, running_server)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
PORTAL = "https://portal.example.org"
DONE = b'data: {"usage":{"prompt_tokens":10,"completion_tokens":7}}\n\ndata: [DONE]\n\n'
JSON_DATA = b'{"usage":{"prompt_tokens":11,"completion_tokens":4}}'


class Origin(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.server.hits.append(self.path)
        mime, data = "text/plain", self.path.encode()
        if self.path == "/internal/chat":
            mime, data = "application/json", JSON_DATA
        elif self.path == "/internal/stream":
            mime, data = "text/event-stream", DONE
        self.send_response(200)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class WebFeatures(unittest.TestCase):
    def setUp(self):
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        upstream = running_server(stack, http.server.ThreadingHTTPServer, Origin)
        self.hits = upstream.hits = []
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-http-"))
        ports = fixture_ports()
        self.port = ports["web"]
        guest = stack.enter_context(gateway(BINARY, folder, ports["admin"], False))
        self.admin = guest.session("local", random_password(), "admin", bootstrap=True)
        self.service = {
            "id": "catalog", "protocol": "http", "note": "仓库 · 出库接口",
            "endpoints": [{"host": LOCAL, "port": upstream.server_port}],
            "allowIps": ["127.0.0.0/8"], "denyIps": ["192.0.2.0/24"],
        }
        self.route = {
            "id": "inventory", "note": "内部库存查询", "listenerId": "web", "host": HOST,
            "pathPrefix": "/api", "methods": ["GET"], "action": "proxy", "serviceId": "catalog",
            "rewritePrefix": "/internal", "policyIds": ["browser"],
        }
        self.policy = {"id": "browser", "corsOrigins": ["https://first.example.org", PORTAL],
                       "corsCredentials": True, "corsMaxAge": 900, "corsHeaders": ["x-client"]}
        self.config = {
            "listeners": [{"id": "web", "bind": LOCAL, "port": self.port, "protocol": "http"}],
            "services": [self.service], "policies": [self.policy],
            "routes": [self.route, {"id": "legacy", "action": "redirect", "redirectCode": 308,
                                    "listenerId": "web", "host": HOST, "pathPrefix": "/old",
                                    "redirect": "https://portal.example.org/new"}],
        }
        self.version = 0
        self.publish()

    def publish(self):
        result = self.admin.call("/publish", {"baseRevision": self.version, "config": self.config, "reason": "Local HTTP integration"})
        self.version = result["revision"]

    def publish_slash(self, keep=True, **fields):
        redirect = {"id": "slash", "listenerId": "web", "host": HOST, "action": "redirect",
                    "pathPrefix": "/api", "exactPath": True, "redirect": "/api/",
                    "redirectCode": 301, "redirectKeepQuery": keep, "requestId": True,
                    "policyIds": ["browser"], **fields}
        self.config["routes"].append(redirect)
        self.publish()
        return redirect

    def test_description_rewrite_redirect_and_cross_origin(self):
        cfg = self.admin.call("/config")["config"]
        self.assertEqual(cfg["services"][0]["note"], self.service["note"])
        self.assertEqual(cfg["routes"][0]["note"], self.route["note"])
        resp, data = fetch(self.port, "/api/orders?region=west", headers={"Origin": PORTAL})
        self.assertEqual(data, b"/internal/orders?region=west")
        self.assertEqual(resp["Access-Control-Allow-Origin"], PORTAL)
        self.assertEqual(resp["Access-Control-Allow-Credentials"], "true")
        preflight = {"Origin": PORTAL, "Access-Control-Request-Method": "GET",
                     "Access-Control-Request-Headers": "X-Client"}
        headers, _ = fetch(self.port, "/api/orders", 204, "OPTIONS", headers=preflight)
        self.assertEqual(headers["Access-Control-Max-Age"], "900")
        self.assertEqual(headers["Access-Control-Allow-Origin"], PORTAL)
        headers, _ = fetch(self.port, "/old", 308)
        self.assertEqual(headers["Location"], "https://portal.example.org/new")
        for path, key, value in [("/api/orders", "path", "/internal/orders"),
                                 ("/old", "redirectCode", 308)]:
            result = self.admin.call("/simulate", {"config": cfg, "listenerId": "web",
                                                   "host": HOST, "path": path, "method": "GET"})
            self.assertEqual(result[key], value)

    def test_redirect_query_toggle_survives_compare_publish_and_rollback_on_one_connection(self):
        redirect = self.publish_slash(keep=False, query={"text": "松 //"})
        previous = self.version
        self.assertNotIn("redirectKeepQuery", self.admin.call("/config")["config"]["routes"][-1])
        raw = "tag=a&tag=&flag&name=private-marker&text=%e6%9D%be+%2f%2F&next=/x?y=z"
        exact = {"listenerId": "web", "host": HOST, "path": "/%61pi?" + raw}
        child = {**exact, "path": "/api/items?" + raw}
        redirect["redirectKeepQuery"] = True
        draft = {"baseRevision": previous, "config": self.config}
        preview = self.admin.call("/preview", draft)
        self.assertEqual(preview["changes"], ["更新路由 · slash"])
        self.assertTrue(preview["config"]["routes"][-1]["redirectKeepQuery"])
        pair, other = self.admin.call("/simulate/compare", {**draft, "samples": [exact, child]})["results"]
        self.assertTrue(pair["changed"])
        self.assertFalse(other["changed"])
        self.assertNotIn("redirectKeepQuery", other["after"])
        self.assertNotIn("redirectKeepQuery", pair["before"])
        self.assertTrue(pair["after"]["redirectKeepQuery"])
        self.assertEqual(pair["after"]["target"], "/api/")
        self.assertNotIn("private-marker", json.dumps([pair, other]))

        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)) as conn:
            def request(location):
                conn.request("GET", exact["path"], headers={"Host": HOST})
                response = conn.getresponse()
                self.assertEqual(response.status, 301)
                self.assertEqual(response.headers.get_all("Location"), [location])
                self.assertEqual(response.read(), b"")

            request("/api/")
            sock = conn.sock
            self.assertIsNotNone(sock)
            self.publish()
            request("/api/?" + raw)
            self.assertIs(conn.sock, sock)
            self.assertEqual(self.hits, [])
            self.assertEqual(fetch(self.port, "/api/items?ok=1")[1], b"/internal/items?ok=1")
            self.assertEqual(fetch(self.port, "/api/")[1], b"/internal/")
            rollback = self.admin.call("/rollback", {"baseRevision": self.version, "revision": previous,
                                                      "reason": "Restore fixed redirect"})
            self.assertNotIn("redirectKeepQuery", rollback["config"]["routes"][-1])
            request("/api/")
            self.assertIs(conn.sock, sock)
        self.assertEqual(self.hits, ["/internal/items?ok=1", "/internal/"])
        self.assertNotIn("private-marker", json.dumps(self.admin.call("/metrics")))

    def test_redirect_query_limits_match_simulation_and_do_not_fall_through(self):
        self.publish_slash()
        limit = "q=" + "a" * (16384 - len("/api/?q="))
        for suffix, status in [("", 301), ("?", 301), ("?flag", 301),
                               ("?q=private-marker&tag=a&tag=b", 301), ("?" + limit, 301),
                               ("?" + limit + "b", 414), ("?q=%x1", 400), ("?q=%", 400),
                               ("?private-marker=[]", 400), ("?q=\\", 400)]:
            with self.subTest(status=status, suffix=suffix[:20], length=len(suffix)):
                path = "/api" + suffix
                sample = {"listenerId": "web", "host": HOST, "path": path, "config": self.config}
                plan = self.admin.call("/simulate", sample)
                branch, = plan["branches"]
                self.assertEqual(branch["status"], status)
                self.assertEqual(branch["outcome"], "redirect" if status == 301 else "deny")
                self.assertEqual(plan["target"], "/api/")
                self.assertNotIn("private-marker", json.dumps(plan))
                headers, body = fetch(self.port, path, status, headers={"Origin": PORTAL})
                self.assertEqual(headers["Access-Control-Allow-Origin"], PORTAL)
                self.assertEqual(body, b"")
                if status == 301:
                    self.assertEqual(headers.get_all("Location"), ["/api/" + (suffix if len(suffix) > 1 else "")])
                else:
                    self.assertNotIn("Location", headers)
                metrics = self.admin.call("/metrics")
                row = next(r for r in metrics["logs"] if r.get("requestId") == headers["X-Request-ID"])
                self.assertEqual(row["reason"], "redirect" if status == 301 else "invalid_request")
                self.assertEqual(row["status"], status)
                self.assertNotIn("private-marker", json.dumps(metrics))
        # Policy short-circuits still take precedence over constructing the redirect.
        preflight = {"Origin": PORTAL, "Access-Control-Request-Method": "GET"}
        headers, _ = fetch(self.port, "/api?x=%", 204, "OPTIONS", headers=preflight)
        self.assertNotIn("Location", headers)
        self.policy.update(denyIps=[LOCAL])
        self.publish()
        self.assertNotIn("Location", fetch(self.port, "/api?x=%", 403)[0])
        self.assertEqual(self.hits, [])

    def test_invalid_redirect_query_candidates_leave_the_current_binding_unchanged(self):
        redirect = self.publish_slash()
        active = self.version
        draft = {"baseRevision": active, "config": self.config, "reason": "Reject invalid redirect"}
        for target in (f"https://{HOST}/api/", "//example.org/", "/api/?fixed=1", "/api/#part"):
            redirect.update(redirect=target)
            self.admin.call("/preview", draft, expected=(422,))
        redirect.update(redirect="/api/")
        self.policy.update(responseHeaders={"lOCation": "https://example.org/"})
        self.admin.call("/publish", draft, expected=(422,))
        self.assertEqual(self.admin.call("/config")["revision"], active)
        self.assertEqual(fetch(self.port, "/api?x=1", 301, "HEAD")[0]["Location"], "/api/?x=1")
        self.assertEqual(fetch(self.port, "/old?x=%", 308)[0]["Location"], PORTAL + "/new")
        self.assertEqual(self.hits, [])

    def test_peer_rules_and_service_accounting_survive_reassignment(self):
        fetch(self.port, "/api/ok")
        self.service["denyIps"] = [LOCAL]
        self.publish()
        fetch(self.port, "/api/blocked", 403)
        self.service["denyIps"] = []
        self.policy["denyIps"] = ["127.0.0.0/8"]
        self.publish()
        fetch(self.port, "/api/blocked", 403)
        self.policy["denyIps"] = []
        self.service["id"] = self.route["serviceId"] = "catalog2"
        self.publish()
        fetch(self.port, "/api/ok")
        metrics = self.admin.call("/metrics")
        previous = next(s for s in metrics["services"] if s["id"] == "catalog")
        self.assertEqual((previous["requests"], previous["errors"]), (3, 2))
        self.assertGreater(previous["bytesOut"], 0)
        endpoint = next(a for a in metrics["apis"] if a["route"] == "inventory" and a["method"] == "GET")
        self.assertEqual((endpoint["requests"], endpoint["errors"]), (4, 2))
        self.assertNotIn("/api/blocked", json.dumps(metrics))

    def test_opt_in_llm_passthrough_and_usage(self):
        self.assertEqual(fetch(self.port, "/api/chat")[1], JSON_DATA)
        self.assertIsNone(self.admin.call("/metrics").get("llm"))
        self.service["llm"] = True
        self.publish()
        self.assertIsNone(self.admin.call("/metrics").get("llm"))
        self.assertEqual(fetch(self.port, "/api/chat")[1], JSON_DATA)
        self.assertEqual(fetch(self.port, "/api/stream")[1], DONE)
        fetch(self.port, "/api/no-usage")
        report = self.admin.call("/metrics")["llm"]
        self.assertEqual((report["requests"], report["streams"], report["usageSamples"]), (3, 1, 2))
        self.assertEqual((report["inputTokens"], report["outputTokens"]), (21, 11))
        self.assertGreaterEqual(report["firstByteMs"], 0)
        self.assertEqual(report["services"][0]["id"], "catalog")
        self.assertNotIn("prompt_tokens", json.dumps(report))
