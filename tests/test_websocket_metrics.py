"""Raw loopback upgrades with known on-the-wire lengths and no client auto-pings."""
import contextlib
import http.client
import os
from pathlib import Path
import socket
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import HOST, LOCAL, TIMEOUT, fixture_ports, gateway, random_password

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
UPGRADE = (f"GET /chat HTTP/1.1\r\nHost: {HOST}\r\n"
           "Connection: Upgrade\r\nUpgrade: websocket\r\n"
           "Sec-WebSocket-Version: 13\r\n"
           "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").encode()
SWITCH = (b"HTTP/1.1 101 Switching Protocols\r\n"
          b"Connection: Upgrade\r\nUpgrade: websocket\r\n"
          b"Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n")
# Masked "ok" from the browser and unmasked "hi" from the origin.
IN = bytes((0x81, 0x82, 1, 2, 3, 4, ord("o") ^ 1, ord("k") ^ 2))
OUT = b"\x81\x02hi"


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class WebSocketMetrics(unittest.TestCase):
    def setUp(self):
        self.stack = contextlib.ExitStack()
        self.addCleanup(self.stack.close)
        self.listener = self.stack.enter_context(socket.socket())
        self.listener.bind((LOCAL, 0))
        self.listener.listen()
        self.listener.settimeout(TIMEOUT)
        ports = fixture_ports()
        self.port = ports["web"]
        folder = self.stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-ws-"))
        guest = self.stack.enter_context(gateway(BINARY, folder, ports["admin"], False))
        self.admin = guest.session("local", random_password(), "admin", bootstrap=True)
        self.publish("a", 0)

    def publish(self, name, revision):
        endpoint = {"host": LOCAL, "port": self.listener.getsockname()[1]}
        config = {
            "listeners": [{"id": "edge", "protocol": "http", "bind": LOCAL, "port": self.port}],
            "services": [{"id": "svc-" + name, "protocol": "http", "endpoints": [endpoint]}],
            "routes": [{"id": "ws-" + name, "listenerId": "edge", "action": "proxy",
                        "host": HOST, "pathPrefix": "/", "serviceId": "svc-" + name}],
        }
        result = self.admin.call("/publish", {"baseRevision": revision, "config": config,
                                               "reason": "Loopback WebSocket metrics"})
        self.assertEqual(result["revision"], revision + 1)

    def channel(self, switch=True):
        browser = self.stack.enter_context(socket.create_connection((LOCAL, self.port), TIMEOUT))
        browser.sendall(UPGRADE)
        origin = self.stack.enter_context(self.listener.accept()[0])
        origin.settimeout(TIMEOUT)
        with origin.makefile("rb") as request:
            self.assertEqual(request.readline(), b"GET /chat HTTP/1.1\r\n")
            while request.readline() not in (b"", b"\r\n"):
                pass
        if switch:
            # A frame can arrive in the same read as the upgrade headers.
            origin.sendall(SWITCH + OUT)
        else:
            origin.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        with browser.makefile("rb") as response:
            self.assertIn(b" 101 " if switch else b" 200 ", response.readline())
            while response.readline() not in (b"", b"\r\n"):
                pass
            if switch:
                self.assertEqual(response.read(len(OUT)), OUT)
        return browser, origin

    def exchange(self, browser, origin):
        browser.sendall(IN)
        with origin.makefile("rb") as request:
            self.assertEqual(request.read(len(IN)), IN)
        origin.sendall(OUT)
        with browser.makefile("rb") as response:
            self.assertEqual(response.read(len(OUT)), OUT)

    def snapshot(self, requests, active, completed, incoming, outgoing):
        deadline = time.monotonic() + 3
        expected = (requests, active, completed, incoming * len(IN), outgoing * len(OUT))
        while True:
            data = self.admin.call("/metrics")
            ws = next(row for row in data["sessions"] if row["protocol"] == "WebSocket")
            observed = (data["requests"], ws["active"], ws["completed"],
                        data["bytesIn"], data["bytesOut"])
            if observed == expected or time.monotonic() >= deadline:
                self.assertEqual(observed, expected)
                break
            time.sleep(.025)
        self.assertEqual(len(data["logs"]), requests)
        self.assertEqual(data["http"]["samples"], requests)
        for field in ["bytesIn", "bytesOut", "requests"]:
            self.assertEqual(sum(row[field] for row in data["series"]), data[field])
        if completed:
            self.assertGreater(ws["avgMs"], 0)
            self.assertGreater(ws["p95Ms"], 0)
        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.admin.port,
                                                          timeout=TIMEOUT)) as conn:
            conn.request("GET", "/admin/v1/metrics/prometheus",
                         headers={"Authorization": "Bearer " + self.admin.token})
            response = conn.getresponse()
            self.assertEqual(response.status, 200)
            samples = set(response.read().decode().splitlines())
        labels = '{protocol="WebSocket"}'
        self.assertIn(f"gatepine_sessions_active{labels} {active}", samples)
        self.assertIn(f"gatepine_session_duration_seconds_count{labels} {completed}", samples)
        self.assertIn(f"gatepine_bytes_in_total {data['bytesIn']}", samples)
        self.assertIn(f"gatepine_bytes_out_total {data['bytesOut']}", samples)
        return data

    def check_objects(self, data, name, incoming, outgoing):
        for group, key, label in [("routes", "id", "ws-" + name),
                                  ("services", "id", "svc-" + name),
                                  ("apis", "route", "ws-" + name)]:
            row = next(item for item in data[group] if item[key] == label)
            self.assertEqual((row["requests"], row["bytesIn"], row["bytesOut"]),
                             (1, incoming * len(IN), outgoing * len(OUT)), group)
            if group == "apis":
                self.assertEqual(row["method"], "GET")

    def test_upgraded_traffic_is_live_and_charged_to_original_targets_once(self):
        first = self.channel()
        self.exchange(*first)
        self.check_objects(self.snapshot(1, 1, 0, 1, 2), "a", 0, 0)
        self.publish("b", 1)
        second = self.channel()
        self.exchange(*second)
        self.exchange(*first)
        self.snapshot(2, 2, 0, 3, 5)

        # Upstream EOF must also release a tunnel with a silent, open client.
        second[1].shutdown(socket.SHUT_WR)
        self.assertEqual(second[0].recv(1), b"")
        data = self.snapshot(2, 1, 1, 3, 5)
        self.check_objects(data, "a", 0, 0)
        self.check_objects(data, "b", 1, 2)

        # Browser EOF closes the other direction even if the origin never does.
        first[0].shutdown(socket.SHUT_WR)
        self.assertEqual(first[1].recv(1), b"")
        data = self.snapshot(2, 0, 2, 3, 5)
        self.check_objects(data, "a", 2, 3)
        self.check_objects(data, "b", 1, 2)
        self.assertEqual(sorted((r["revision"], r["status"]) for r in data["logs"]),
                         [(1, 101), (2, 101)])

    def test_declined_upgrade_does_not_create_a_session(self):
        self.channel(switch=False)
        data = self.snapshot(1, 0, 0, 0, 0)
        self.assertEqual(data["logs"][0]["status"], 200)
