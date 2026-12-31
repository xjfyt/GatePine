"""Integration coverage for explicitly configured service metadata and telemetry."""
import contextlib
import http.server
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (HOST, LOCAL, fetch, fixture_ports, gateway, random_password,
                           running_server)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
PORTAL = "https://portal.example.org"
DONE = b'data: {"usage":{"prompt_tokens":10,"completion_tokens":7}}\n\ndata: [DONE]\n\n'
JSON_DATA = b'{"usage":{"prompt_tokens":11,"completion_tokens":4}}'


class Origin(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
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
