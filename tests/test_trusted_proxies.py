"""Verify per-listener proxy trust and source handling on real loopback requests."""
import contextlib
import http.client
import http.server
import json
import os
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (HOST, LOCAL, TIMEOUT, fetch, fixture_ports, gateway, make_cert,
                           random_password, running_server)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
CLIENT = "203.0.113.6"
XFF = "X-Forwarded-For"


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def reply(self, status, body):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class Relay(Handler):
    def do_GET(self):
        # The outer relay reports a fixed fixture address. The inner one
        # appends the address of its real loopback peer.
        chain = self.server.client or f"{self.headers[XFF]}, {self.client_address[0]}"
        conn = http.client.HTTPConnection(LOCAL, self.server.target, timeout=TIMEOUT)
        with contextlib.closing(conn):
            conn.request("GET", self.path, headers={"Host": HOST, XFF: chain})
            resp = conn.getresponse()
            self.reply(resp.status, resp.read())


class Origin(Handler):
    def do_GET(self):
        self.server.calls.append(self.path)
        self.reply(200, json.dumps({
            "forwardedFor": self.headers.get_all(XFF),
            "real": self.headers.get_all("X-Real-IP"),
            "proto": self.headers.get_all("X-Forwarded-Proto"),
            "forwarded": self.headers.get("Forwarded"),
        }).encode())

    def do_POST(self):
        self.server.calls.append(self.path)
        self.rfile.read(int(self.headers["Content-Length"]))
        self.reply(200, json.dumps({
            "id": "chat_1", "object": "chat.completion", "model": "fixture",
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": "hello"}}],
        }).encode())


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class TrustedProxies(unittest.TestCase):
    def setUp(self):
        self.stack = stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        self.origin = running_server(stack, http.server.ThreadingHTTPServer, Origin)
        self.origin.calls = []
        ports = fixture_ports()
        self.port, self.secure = ports["web"], ports["secure"]
        self.key = random_password()
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-edge-"))
        guest = stack.enter_context(gateway(BINARY, folder, ports["admin"], False,
                                            extra_env={"GATEPINE_KEY_FIXTURE": self.key}))
        self.admin = guest.session("local", random_password(), "admin", bootstrap=True)
        self.listener = {"id": "web", "protocol": "http", "bind": LOCAL, "port": self.port}
        self.service = {"id": "srv", "protocol": "http", "endpoints": [
            {"host": LOCAL, "port": self.origin.server_port}]}
        self.route = {"id": "api", "listenerId": "web", "host": HOST, "pathPrefix": "/",
                      "action": "proxy", "serviceId": "srv", "policyIds": ["clients"]}
        self.policy = {"id": "clients"}
        self.config = {"listeners": [self.listener], "routes": [self.route],
                       "services": [self.service], "policies": [self.policy]}
        self.version = 0
        self.conn = stack.enter_context(contextlib.closing(
            http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)))

    def change(self, endpoint="publish", status=200):
        patch = {"baseRevision": self.version, "config": self.config, "reason": "Proxy trust test"}
        result = self.admin.call("/" + endpoint, patch, expected=(status,))
        if endpoint == "publish" and status == 200:
            self.version = result["revision"]
        return result

    def request(self, *lines, status=200):
        self.conn.putrequest("GET", "/", skip_host=True)
        self.conn.putheader("Host", HOST)
        self.conn.putheader("X-Real-IP", "198.51.100.9")
        self.conn.putheader("X-Forwarded-Proto", "https")
        self.conn.putheader("Forwarded", "for=198.51.100.10")
        for line in lines:
            self.conn.putheader(XFF, line)
        self.conn.endheaders()
        resp = self.conn.getresponse()
        data = resp.read()
        self.assertEqual(resp.status, status)
        if status == 200:
            body = json.loads(data)
            self.assertEqual(body["proto"], ["http"])
            self.assertIsNone(body["forwarded"])
            self.assertEqual(body["forwardedFor"], body["real"])
            self.assertEqual(len(body["real"]), 1)
            return body["real"][0]

    def test_preview_keepalive_republish_and_rollback(self):
        self.change()
        self.assertEqual(self.request(CLIENT), LOCAL)
        sock = self.conn.sock
        self.assertIsNotNone(sock)
        self.listener["trustedProxies"] = ["127.0.0.0/8", "2001:db8::/32"]
        report = self.change("preview")
        self.assertEqual(report["trustedProxyChanges"], ["web"])
        self.assertTrue(any("web" in item for item in report["warnings"]))
        self.assertEqual(self.request(CLIENT), LOCAL)
        self.change()
        self.assertEqual(self.request("192.0.2.45", CLIENT + ", 2001:db8::4"), CLIENT)
        self.assertEqual(self.request("::ffff:" + CLIENT), CLIENT)
        self.assertEqual(self.request("2001:db8::7, " + LOCAL), "2001:db8::7")
        self.assertFalse(self.change("preview")["trustedProxyChanges"])
        self.listener["trustedProxies"] = []
        self.assertEqual(self.change("preview")["trustedProxyChanges"], ["web"])
        self.admin.call("/rollback", {"baseRevision": self.version, "revision": 1,
                                       "reason": "Revert proxy trust"})
        self.assertEqual(self.request(CLIENT), LOCAL)
        self.assertIs(self.conn.sock, sock)

    def test_untrusted_socket_peer_ignores_all_origin_fields(self):
        self.listener["trustedProxies"] = ["192.0.2.0/24"]
        self.change()
        self.assertEqual(self.request(), LOCAL)
        self.assertEqual(self.request("bad", CLIENT), LOCAL)
        self.assertEqual(self.request("::1," * 16 + "192.0.2.45"), LOCAL)

    @unittest.skipUnless(shutil.which("openssl"), "requires openssl for HTTPS fixture")
    def test_tls_listener_does_not_change_trust_on_plain_listener(self):
        with tempfile.TemporaryDirectory(prefix="gatepine-proxy-tls-") as folder:
            _, tls, pem = make_cert(Path(folder), shutil.which("openssl"))
            cert = self.admin.call("/certificates/import", pem)
        self.config["certificates"] = [cert]
        self.config["listeners"].append({
            "id": "secure", "bind": LOCAL, "port": self.secure, "protocol": "https",
            "certificateIds": [cert["id"]], "trustedProxies": [LOCAL],
        })
        self.config["routes"].append(dict(self.route, id="tls-api", listenerId="secure"))
        self.assertEqual(self.change("preview")["trustedProxyChanges"], ["secure"])
        self.change()
        fetch(self.secure, "/", 400, tls=tls)
        _, data = fetch(self.secure, "/", tls=tls, headers={XFF: CLIENT, "X-Forwarded-Proto": "http"})
        self.assertEqual(json.loads(data), {"forwardedFor": [CLIENT], "real": [CLIENT],
                                           "proto": ["https"], "forwarded": None})
        self.assertEqual(self.request(CLIENT), LOCAL)

    def test_missing_malformed_and_oversized_chains_do_not_reach_origin(self):
        self.listener["trustedProxies"] = [LOCAL]
        self.change()
        for lines in [[], [""], [CLIENT + ":8080"], ["10.1.1.2", "bad"], ["bad", CLIENT]]:
            self.request(*lines, status=400)
        self.request(",".join([CLIENT] * 17), status=431)
        self.request(CLIENT + ("," + " " * 510 + LOCAL) * 2, status=431)
        self.assertEqual(self.origin.calls, [])
        self.assertEqual(self.request(CLIENT), CLIENT)

    def test_nested_relays_apply_policy_and_service_rules_to_same_source(self):
        self.listener["trustedProxies"] = [LOCAL]
        self.service["allowIps"] = ["203.0.113.0/24"]
        self.policy["allowIps"] = [CLIENT]
        self.change()
        target = self.port
        for client in (None, CLIENT):
            relay = running_server(self.stack, http.server.ThreadingHTTPServer, Relay)
            relay.target, relay.client = target, client
            target = relay.server_port
        _, raw = fetch(target, "/")
        self.assertEqual(json.loads(raw)["forwardedFor"], [CLIENT])
        relay.client = "203.0.113.7"
        fetch(target, "/", 403)
        relay.client = CLIENT
        self.service["denyIps"] = [CLIENT]
        self.change()
        fetch(target, "/", 403)
        self.assertEqual(self.origin.calls, ["/"])

    def test_invalid_preview_does_not_change_live_trust(self):
        self.change()
        for rules in [["::/0"], ["0.0.0.0/0"], ["10.1.0.0/33"], [LOCAL] * 65]:
            self.listener["trustedProxies"] = rules
            self.change("preview", 422)
        self.assertEqual(self.admin.call("/config")["revision"], 1)
        self.assertEqual(self.request(CLIENT), LOCAL)

    def test_model_listing_and_invocation_share_resolved_address(self):
        self.listener["trustedProxies"] = [LOCAL]
        self.service["allowIps"] = [CLIENT]
        self.policy["apiKeyEnv"] = "GATEPINE_KEY_FIXTURE"
        self.route.update(action="ai", pathPrefix="/ai")
        del self.route["serviceId"]
        self.config["aiTargets"] = [{"id": "chat", "routeId": "api", "alias": "demo",
                                     "provider": "openai", "model": "fixture", "serviceId": "srv"}]
        self.change()
        data = json.dumps({"model": "demo", "messages": [{"role": "user", "content": "hi"}]})
        for client, models, status in [(CLIENT, ["demo"], 200), ("192.0.2.1", [], 403)]:
            headers = {"Host": HOST, XFF: client, "Content-Type": "application/json",
                       "Authorization": "Bearer " + self.key}
            _, response = fetch(self.port, "/ai/v1/models", headers=headers)
            self.assertEqual([item["id"] for item in json.loads(response)["data"]], models)
            self.conn.request("POST", "/ai/v1/chat/completions", data, headers)
            result = self.conn.getresponse()
            result.read()
            self.assertEqual(result.status, status)
        self.assertEqual(len(self.origin.calls), 1)
