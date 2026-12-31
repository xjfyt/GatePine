"""Loopback checks for node maintenance, live counts and attempt deadlines."""
import contextlib
import http.client
import http.server
import os
from pathlib import Path
import socket
import socketserver
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (CHUNK, HOST, LOCAL, TAIL, TIMEOUT, HttpOrigin,
                           fixture_ports, gateway, random_password, running_server)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")


class Origin(HttpOrigin):
    def do_GET(self):
        self.server.hits.append((self.server.label, self.command, self.path))
        self.close_connection = True
        if self.path == "/stall" or (self.path == "/delay" and self.server.label == b"A"):
            # No headers until after the gateway has made its retry decision.
            self.server.release.wait(TIMEOUT)
            return
        if self.path == "/events":
            return super().do_GET()
        self.send_response(200)
        self.send_header("Content-Length", "1")
        self.end_headers()
        self.wfile.write(self.server.label)

    do_POST = do_GET


class TcpOrigin(socketserver.BaseRequestHandler):
    def handle(self):
        self.request.settimeout(TIMEOUT)
        while self.request.recv(1):
            self.request.sendall(self.server.label)


class UdpOrigin(socketserver.BaseRequestHandler):
    def handle(self):
        self.request[1].sendto(self.server.label, self.client_address)


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class NodeLifecycle(unittest.TestCase):
    def start(self, protocol="http", **options):
        self.stack = contextlib.ExitStack()
        self.addCleanup(self.stack.close)
        self.hits = []
        server, handler = {
            "http": (http.server.ThreadingHTTPServer, Origin),
            "tcp": (socketserver.ThreadingTCPServer, TcpOrigin),
            "udp": (socketserver.UDPServer, UdpOrigin),
        }[protocol]
        self.nodes = [running_server(self.stack, server, handler) for _ in range(2)]
        self.endpoints = []
        for node, label, weight in zip(self.nodes, [b"A", b"B"], [9, 1]):
            node.label, node.hits = label, self.hits
            self.endpoints.append({"host": LOCAL, "port": node.server_address[1], "weight": weight})
        ports = fixture_ports()
        self.port = ports["stream"]
        folder = self.stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-drain-"))
        guest = self.stack.enter_context(gateway(BINARY, folder, ports["admin"], False))
        self.admin = guest.session("local", random_password(), "admin", bootstrap=True)
        route = {"id": "edge", "listenerId": "edge", "action": "proxy", "serviceId": "apps"}
        if protocol == "http":
            route.update(host=HOST, pathPrefix="/")
        self.config = {
            "listeners": [{"id": "edge", "protocol": protocol, "bind": LOCAL, "port": self.port}],
            "services": [{"id": "apps", "protocol": protocol, "endpoints": self.endpoints, **options}],
            "routes": [route],
        }
        self.revision = 0
        self.publish()

    def publish(self):
        result = self.admin.call("/publish", {"baseRevision": self.revision, "config": self.config,
                                               "reason": "Isolated maintenance check"})
        self.revision += 1
        self.assertEqual(result["revision"], self.revision)

    def counts(self, first, second):
        deadline = time.monotonic() + 3
        while True:
            rows = self.admin.call("/metrics")["health"]
            self.assertEqual([row["drain"] for row in rows],
                             [ep.get("drain", False) for ep in self.endpoints])
            if [row["inFlight"] for row in rows] == [first, second]:
                return
            if time.monotonic() >= deadline:
                self.fail(f"expected {first}, {second} active attempts, got {rows}")
            time.sleep(.025)

    def http(self, path, status, method="GET"):
        conn = self.stack.enter_context(contextlib.closing(
            http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)))
        conn.request(method, path, headers={"Host": HOST})
        response = self.stack.enter_context(conn.getresponse())
        self.assertEqual(response.status, status)
        return response

    def test_drain_keeps_stream_blocks_all_then_restores(self):
        self.start()
        stream = self.http("/events", 200)
        self.assertEqual(stream.read(len(CHUNK)), CHUNK)
        self.counts(1, 0)
        self.endpoints[0]["drain"] = True
        self.publish()
        self.assertEqual(self.http("/new", 200).read(), b"B")
        self.counts(1, 0)
        self.endpoints[1]["drain"] = True
        self.publish()
        self.http("/busy", 503).read()
        self.assertEqual(self.hits, [(b"A", "GET", "/events"), (b"B", "GET", "/new")])
        self.nodes[0].release.set()
        self.assertEqual(stream.read(), TAIL)
        self.counts(0, 0)
        del self.endpoints[0]["drain"]
        self.publish()
        self.assertEqual(self.http("/resumed", 200).read(), b"A")

    def test_per_attempt_timeout_switches_node_before_total_deadline(self):
        self.start(timeoutMs=3000, attemptTimeoutMs=350, retries=1, maxInFlight=1)
        self.assertEqual(self.http("/delay", 200).read(), b"B")
        self.assertEqual(self.hits, [(b"A", "GET", "/delay"), (b"B", "GET", "/delay")])
        self.counts(0, 0)

    def test_attempt_clock_does_not_restart_total_budget(self):
        self.start(timeoutMs=1400, attemptTimeoutMs=850, retries=5)
        self.http("/stall", 504).read()
        self.assertEqual(self.hits, [(b"A", "GET", "/stall"), (b"B", "GET", "/stall")])
        self.counts(0, 0)

    def test_timed_out_post_is_not_replayed(self):
        self.start(timeoutMs=3000, attemptTimeoutMs=350, retries=2)
        self.http("/delay", 504, method="POST").read()
        self.assertEqual(self.hits, [(b"A", "POST", "/delay")])
        self.counts(0, 0)

    def test_attempt_deadline_does_not_cut_a_started_body_short(self):
        self.start(timeoutMs=1000, attemptTimeoutMs=300, retries=1, maxInFlight=1)
        stream = self.http("/events", 200)
        self.assertEqual(stream.read(len(CHUNK)), CHUNK)
        time.sleep(.4)
        self.counts(1, 0)
        self.nodes[0].release.set()
        self.assertEqual(stream.read(), TAIL)
        self.counts(0, 0)
        self.assertEqual(self.hits, [(b"A", "GET", "/events")])

    def test_per_attempt_timeout_cannot_exceed_effective_total(self):
        self.start()
        for total, attempt in [(0, 30001), (500, 501)]:
            self.config["services"][0].update(timeoutMs=total, attemptTimeoutMs=attempt)
            self.admin.call("/publish", {"baseRevision": self.revision, "config": self.config,
                                         "reason": "Invalid budget"}, expected=(422,))
        self.assertEqual(self.admin.call("/config")["revision"], self.revision)

    def check_stream(self, protocol, kind):
        self.start(protocol)

        def connect():
            sock = self.stack.enter_context(socket.socket(socket.AF_INET, kind))
            sock.settimeout(TIMEOUT)
            sock.connect((LOCAL, self.port))
            return sock

        def ping(sock, label):
            sock.sendall(b"?")
            self.assertEqual(sock.recv(1), label)

        first = connect()
        ping(first, b"A")
        self.counts(1, 0)
        self.endpoints[0]["drain"] = True
        self.publish()
        second = connect()
        ping(second, b"B")
        ping(first, b"A")
        self.counts(1, 1)
        first.close()
        second.close()
        if protocol == "tcp":
            self.counts(0, 0)

    def test_tcp_session_retains_original_destination(self):
        self.check_stream("tcp", socket.SOCK_STREAM)

    def test_udp_session_retains_original_destination(self):
        self.check_stream("udp", socket.SOCK_DGRAM)
