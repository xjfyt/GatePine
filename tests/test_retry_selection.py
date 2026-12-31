"""Check retry targets and replay boundaries against isolated loopback origins."""
import contextlib
import http.client
import http.server
import os
import socket
import socketserver
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (HOST, LOCAL, TIMEOUT, HalfClose, fixture_ports, gateway,
                           random_password, running_server)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")


class Origin(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        self.server.hits.append((self.server.name, self.command, self.path))
        self.close_connection = True
        if self.server.name == "broken":
            if self.path == "/partial":
                self.send_response(200)
                self.send_header("Content-Length", "10")
                self.end_headers()
                self.wfile.write(b"start")
                self.server.release.wait(TIMEOUT)
            return
        self.send_response(200)
        self.send_header("Content-Length", "2")
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(b"ok")

    do_HEAD = do_OPTIONS = do_POST = do_GET


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class RetrySelection(unittest.TestCase):
    def setUp(self):
        self.stack = contextlib.ExitStack()
        self.addCleanup(self.stack.close)
        self.hits = []

    def publish(self, protocol, services, routes):
        ports = fixture_ports()
        self.port = ports["web"]
        folder = self.stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-retry-"))
        guest = self.stack.enter_context(gateway(BINARY, folder, ports["admin"], False))
        admin = guest.session("local", random_password(), "admin", bootstrap=True)
        config = {
            "listeners": [{"id": "entry", "bind": LOCAL, "port": self.port, "protocol": protocol}],
            "services": services, "routes": routes,
        }
        admin.call("/publish", {"baseRevision": 0, "config": config, "reason": "Retry selection"})

    def http_routes(self, names):
        endpoints = {}
        for name in ("broken", "healthy", "stable"):
            origin = running_server(self.stack, http.server.ThreadingHTTPServer, Origin)
            origin.name, origin.hits = name, self.hits
            if name == "broken":
                self.release = origin.release
            endpoints[name] = {"host": LOCAL, "port": origin.server_port,
                               "weight": 9 if name == "broken" else 1}
        services = [{"id": "stable", "protocol": "http", "endpoints": [endpoints["stable"]]}]
        routes = []
        # Each service starts with a fresh weighted cursor and passive health state.
        for name in names:
            services.append({"id": name, "protocol": "http", "retries": 0 if name == "once" else 1,
                             "endpoints": [endpoints["broken"], endpoints["healthy"]]})
            route = {"id": name, "listenerId": "entry", "host": HOST, "pathPrefix": "/" + name,
                     "action": "proxy", "serviceId": name}
            if name == "trial":
                route.update(serviceId="stable", canaryServiceId=name, canaryPercent=100)
            routes.append(route)
        self.publish("http", services, routes)

    def request(self, name, method="GET", body=None):
        self.hits.clear()
        conn = self.stack.enter_context(contextlib.closing(
            http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)))
        conn.request(method, "/" + name, body, {"Host": HOST})
        return conn.getresponse()

    def test_replay_switches_weighted_primary_within_selected_service(self):
        self.http_routes(["get", "head", "options", "trial"])
        for name, method in (("get", "GET"), ("head", "HEAD"), ("options", "OPTIONS"), ("trial", "GET")):
            with self.subTest(name=name):
                response = self.request(name, method)
                self.assertEqual(self.hits, [(node, method, "/" + name) for node in ("broken", "healthy")])
                self.assertEqual(response.status, 200)
                self.assertEqual(response.read(), b"" if method == "HEAD" else b"ok")

    def test_no_replay_for_post_request_body_or_zero_budget(self):
        self.http_routes(["write", "body", "once"])
        for name, method, body in (("write", "POST", None), ("body", "GET", b"data"), ("once", "GET", None)):
            with self.subTest(name=name):
                response = self.request(name, method, body)
                self.assertEqual(response.status, 502)
                response.read()
                self.assertEqual(self.hits, [("broken", method, "/" + name)])

    def test_no_replay_after_response_started(self):
        self.http_routes(["partial"])
        try:
            response = self.request("partial")
            self.assertEqual(response.status, 200)
            self.assertEqual(response.read(5), b"start")
        finally:
            self.release.set()
        with self.assertRaises((http.client.IncompleteRead, ConnectionResetError)):
            response.read()
        self.assertEqual(self.hits, [("broken", "GET", "/partial")])

    def test_tcp_dial_retries_the_other_primary(self):
        # Reserve the port through publication. A bound, unlistened socket can
        # silently drop SYNs on macOS, so release it just before the first dial.
        refused = self.stack.enter_context(socket.socket())
        refused.bind((LOCAL, 0))
        echo = running_server(self.stack, socketserver.ThreadingTCPServer, HalfClose)
        service = {"id": "echo", "protocol": "tcp", "retries": 1, "endpoints": [
            {"host": LOCAL, "port": refused.getsockname()[1], "weight": 9},
            {"host": LOCAL, "port": echo.server_address[1], "weight": 1}]}
        route = {"id": "tcp", "listenerId": "entry", "action": "proxy", "serviceId": "echo"}
        self.publish("tcp", [service], [route])
        refused.close()
        with socket.create_connection((LOCAL, self.port), timeout=TIMEOUT) as stream:
            stream.sendall(b"retry")
            stream.shutdown(socket.SHUT_WR)
            with stream.makefile("rb") as reply:
                self.assertEqual(reply.read(), b"retry/finished")
