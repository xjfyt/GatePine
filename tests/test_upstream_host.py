# /// script
# requires-python = ">=3.9"
# dependencies = ["h2==4.3.0"]
# ///
"""Check origin authority, forwarded host, probes and TLS on loopback sockets."""
import contextlib
import http.client
import http.server
import os
from pathlib import Path
import queue
import shutil
import socket
import socketserver
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (HOST, LOCAL, TIMEOUT, HttpOrigin, fetch, fixture_ports,
                           gateway, make_cert, random_password, running_server)

if __package__:
    from . import test_websocket_metrics as ws
else:
    import test_websocket_metrics as ws

try:
    from h2.config import H2Configuration
    from h2.connection import H2Connection
    from h2.events import ConnectionTerminated, RequestReceived, ResponseReceived, StreamEnded
except ModuleNotFoundError as error:
    if error.name != "h2":
        raise
    H2Connection = None

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
OPENSSL = shutil.which("openssl")
CLIENT = "Shop.Example.Test.:8443"
NAME = {"mode": "requestName"}
PROBE = "ready.example.test:7443"


def fixed(host):
    return {"mode": "fixed", "value": host}


def record(handler, path, headers, authority):
    def values(key):
        return [v for k, v in headers if k.lower() == key]

    entry = (handler.server.server_port, values(authority), values("x-forwarded-host"),
             getattr(handler.request, "sni", None))
    if path == "/ready":
        handler.server.probes.put(entry)
    else:
        handler.server.hits.append(entry)


class Origin(HttpOrigin):
    def do_GET(self):
        record(self, self.path, self.headers.items(), "host")
        if self.server.drop:
            self.close_connection = True
            return
        if self.path == "/chat":
            self.close_connection = True
            self.request.settimeout(TIMEOUT)
            self.wfile.write(ws.SWITCH)
            if self.rfile.read(len(ws.IN)) == ws.IN:
                self.wfile.write(ws.OUT)
            return
        self.send_response(200)
        self.send_header("Content-Length", "0")
        self.end_headers()


class H2Origin(socketserver.BaseRequestHandler):
    def handle(self):
        h2 = H2Connection(H2Configuration(client_side=False, header_encoding="ascii"))
        h2.initiate_connection()
        self.request.settimeout(TIMEOUT)
        try:
            self.request.sendall(h2.data_to_send())
            while data := self.request.recv(16384):
                for event in h2.receive_data(data):
                    if isinstance(event, ConnectionTerminated):
                        return
                    if isinstance(event, RequestReceived):
                        record(self, dict(event.headers)[":path"], event.headers, ":authority")
                        h2.send_headers(event.stream_id, [(":status", "200")], end_stream=True)
                self.request.sendall(h2.data_to_send())
        except (TimeoutError, ConnectionError):
            return


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class UpstreamHost(unittest.TestCase):
    def start(self, wire="http"):
        self.stack = stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        folder = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="gp-host-")))
        env = {"TOKIO_WORKER_THREADS": "1", "GATEPINE_POOL_KEYS": "3",
               "GATEPINE_KEY_APP": random_password()}
        tls = None
        if wire in ("https", "h2"):
            tls, _, _ = make_cert(folder, OPENSSL)
            tls.set_alpn_protocols(["h2" if wire == "h2" else "http/1.1"])
            tls.set_servername_callback(lambda sock, name, ctx: setattr(sock, "sni", name))
            env["GATEPINE_UPSTREAM_CA"] = str(folder / "root.ca")
        handler = H2Origin if wire in ("h2c", "h2") else Origin
        self.origin = running_server(stack, http.server.ThreadingHTTPServer, handler, tls)
        self.origin.hits, self.origin.probes, self.origin.drop = [], queue.Queue(), False
        self.endpoint = {"host": LOCAL, "port": self.origin.server_port}
        self.service = {"id": "app", "protocol": "https" if tls else wire, "endpoints": [self.endpoint]}
        if tls:
            self.service["serverName"] = HOST
        ports = fixture_ports()
        self.port, self.version = ports["web"], 0
        self.config = {
            "listeners": [{"id": "web", "protocol": "http", "bind": LOCAL, "port": self.port}],
            "services": [self.service],
            "routes": [{"id": "app", "listenerId": "web", "host": "*", "pathPrefix": "/",
                        "action": "proxy", "serviceId": "app"}],
        }
        guest = stack.enter_context(gateway(BINARY, folder, ports["admin"], False, extra_env=env))
        self.admin = guest.session("local", random_password(), "admin", bootstrap=True)

    def publish(self, **settings):
        config = dict(self.config, services=[dict(self.service, **settings)])
        change = {"config": config, "baseRevision": self.version, "reason": "Loopback origin host"}
        self.assertEqual(self.admin.call("/publish", change)["revision"], self.version + 1)
        self.version += 1
        current = self.admin.call("/config")["config"]["services"][0]
        if "hostHeader" in settings:
            self.assertEqual(current["hostHeader"], settings["hostHeader"])
        else:
            self.assertNotIn("hostHeader", current)

    def check_hit(self, expected, client=CLIENT):
        self.assertEqual(self.origin.hits, [(self.origin.server_port, [expected], [client],
                                             self.service.get("serverName"))])
        self.origin.hits.clear()

    def test_keep_alive_reloads_modes_without_crossing_host_or_pool_boundaries(self):
        self.start()
        conn = self.stack.enter_context(contextlib.closing(http.client.HTTPConnection(
            LOCAL, self.port, timeout=TIMEOUT)))

        def request(expected, client=CLIENT):
            conn.request("GET", "/", headers={"Host": client, "X-Forwarded-Host": "other.test"})
            with conn.getresponse() as response:
                self.assertEqual((response.status, response.read()), (200, b""))
            self.check_hit(expected, client)

        self.publish()
        request(f"{LOCAL}:{self.origin.server_port}")
        first = conn.sock
        self.assertIsNotNone(first)
        self.publish(preserveHost=True)
        request(CLIENT)
        self.publish(hostHeader=NAME, llm=True)
        request("shop.example.test")
        request("[2001:db8::1]", "[2001:DB8::1]:8443")
        request("another.test", "Another.Test:8080")
        self.publish(hostHeader=fixed("Origin.Example.test:80"))
        request("Origin.Example.test:80")
        # Same authority bytes, different wire representation for the legacy mode.
        self.publish(preserveHost=True)
        request("Origin.Example.test", "Origin.Example.test:80")
        self.admin.call("/rollback", {"baseRevision": self.version, "revision": 3,
                                      "reason": "Restore request-name authority"})
        request("shop.example.test")
        self.assertIs(conn.sock, first)
        pools = self.admin.call("/metrics")["upstreamPools"]
        self.assertLessEqual(pools["registered"], 3)
        self.assertGreater(pools["evicted"], 0)

    def test_retry_applies_fixed_host_on_both_attempts(self):
        self.start()
        broken = running_server(self.stack, http.server.ThreadingHTTPServer, Origin)
        broken.hits, broken.drop = self.origin.hits, True
        self.publish(endpoints=[{"host": LOCAL, "port": broken.server_port, "weight": 9},
                                dict(self.endpoint, weight=1)],
                     retries=1, hostHeader=fixed("[2001:db8::3]:8443"))
        fetch(self.port, "/", headers={"Host": CLIENT})
        self.assertEqual(self.origin.hits, [(p, ["[2001:db8::3]:8443"], [CLIENT], None)
                                            for p in (broken.server_port, self.origin.server_port)])

    @unittest.skipUnless(OPENSSL, "install openssl to create a local CA")
    def test_sni_probe_and_forwarded_host_are_independent(self):
        self.start("https")
        self.publish(hostHeader=fixed("Origin.Example.test:443"), healthHost=PROBE, healthPath="/ready")
        fetch(self.port, "/", headers={"Host": CLIENT})
        self.check_hit("Origin.Example.test:443")
        self.assertEqual(self.origin.probes.get(timeout=15),
                         (self.origin.server_port, [PROBE], [], HOST))

    @unittest.skipUnless(H2Connection, "install h2 for HTTP/2 ingress and h2c origin")
    def test_authority_only_downstream_changes_on_one_h2_connection(self):
        self.start("h2c")
        self.publish(hostHeader=NAME)
        sock = self.stack.enter_context(socket.create_connection((LOCAL, self.port), TIMEOUT))
        h2 = H2Connection(H2Configuration(client_side=True, header_encoding="ascii"))
        h2.initiate_connection()
        for stream, client, expected in ((1, CLIENT, "shop.example.test"),
                                         (3, "Other.Test:1234", "other.test"),
                                         (5, CLIENT, "literal.test:80")):
            if stream == 5:
                self.publish(hostHeader=fixed(expected))
            h2.send_headers(stream, [(":method", "GET"), (":scheme", "http"),
                                     (":authority", client), (":path", "/")], end_stream=True)
            sock.sendall(h2.data_to_send())
            status, ended = None, False
            while not ended:
                packet = sock.recv(16384)
                self.assertTrue(packet)
                for event in h2.receive_data(packet):
                    if isinstance(event, ResponseReceived):
                        status = dict(event.headers)[":status"]
                    if isinstance(event, StreamEnded):
                        self.assertEqual((event.stream_id, status), (stream, "200"))
                        ended = True
                sock.sendall(h2.data_to_send())
            self.check_hit(expected, client)

    @unittest.skipUnless(H2Connection and OPENSSL, "install h2 and openssl for TLS HTTP/2")
    def test_tls_http2_uses_literal_authority_and_certificate_name(self):
        self.start("h2")
        self.publish(hostHeader=fixed("origin.example.test:443"))
        fetch(self.port, "/", headers={"Host": CLIENT})
        self.check_hit("origin.example.test:443")

    def test_websocket_upgrade_and_first_frame(self):
        self.start()
        for mode, expected in ((NAME, "shop.example.test"), (fixed("ws.test:80"), "ws.test:80")):
            self.publish(hostHeader=mode)
            with socket.create_connection((LOCAL, self.port), TIMEOUT) as client, \
                    client.makefile("rb") as response:
                client.sendall(ws.UPGRADE.replace(HOST.encode(), CLIENT.encode()))
                self.assertIn(b" 101 ", response.readline())
                http.client.parse_headers(response)
                self.check_hit(expected)
                client.sendall(ws.IN)
                self.assertEqual(response.read(len(ws.OUT)), ws.OUT)

    def test_rejects_conflicts_before_contacting_an_origin(self):
        self.start()
        self.publish()
        sample = {"listenerId": "web", "host": HOST, "path": "/", "method": "GET"}
        for value in (None, {}, {"mode": "requestName", "value": "extra"},
                      {"mode": "fixed"}, {"mode": "unknown"}, fixed("$host"),
                      fixed("https://other.test"), fixed("name:0")):
            with self.subTest(hostHeader=value):
                cfg = dict(self.config, services=[dict(self.service, hostHeader=value)])
                self.admin.call("/simulate", dict(sample, config=cfg), expected=(422,))
        ai = dict(self.config, policies=[{"id": "client", "apiKeyEnv": "GATEPINE_KEY_APP"}],
                  routes=[{"id": "ai", "listenerId": "web", "host": HOST, "action": "ai",
                           "pathPrefix": "/ai", "policyIds": ["client"]}],
                  aiTargets=[{"id": "chat", "routeId": "ai", "provider": "openai",
                              "serviceId": "app", "model": "local", "alias": "chat"}])
        for cfg, fields in ((self.config, {"preserveHost": True}), (ai, {}),
                            (self.config, {"aggregatePaths": ["/data"]}),
                            ({"routes": []}, {"protocol": "tcp"}),
                            ({"routes": []}, {"protocol": "udp"})):
            with self.subTest(fields=fields):
                service = dict(self.service, **fields)
                valid = dict(cfg, services=[service])
                body = {"baseRevision": self.version, "reason": "Loopback host validation"}
                self.admin.call("/preview", dict(body, config=valid))
                for mode in (NAME, fixed("origin.test")):
                    candidate = dict(valid, services=[dict(service, hostHeader=mode)])
                    for endpoint in ("/preview", "/publish"):
                        self.admin.call(endpoint, dict(body, config=candidate), expected=(422,))
        self.assertEqual(self.admin.call("/config")["revision"], self.version)
        self.assertFalse(self.origin.hits)


if __name__ == "__main__":
    unittest.main()
