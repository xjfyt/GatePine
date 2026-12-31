"""Live TCP, TLS passthrough and UDP counters against private loopback sockets.

Set GATEPINE_TEST_LIVE_MINUTES=1 to include two minutes of wall-clock traffic.
"""

from collections import defaultdict
import contextlib
import os
from pathlib import Path
import socket
import ssl
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import HOST, LOCAL, TIMEOUT, fixture_ports, gateway, random_password  # noqa: E402

BINARY = os.environ.get("GATEPINE_TEST_BINARY")


def client_hello():
    """A real ClientHello with SNI. The upstream just observes the wire bytes."""
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    wire = ssl.MemoryBIO()
    client = context.wrap_bio(ssl.MemoryBIO(), wire, server_hostname=HOST)
    try:
        client.do_handshake()
    except ssl.SSLWantReadError:
        return wire.read()
    raise AssertionError("expected a server handshake")


def read_exact(sock, n):
    data = bytearray()
    while len(data) < n:
        part = sock.recv(n - len(data))
        if not part:
            raise EOFError("relay closed early")
        data.extend(part)
    return data


def session(view, kind):
    return next(row for row in view["sessions"] if row["protocol"] == kind)


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for isolated metrics checks")
class L4Metrics(unittest.TestCase):
    def setUp(self):
        self.stack = contextlib.ExitStack()
        self.addCleanup(self.stack.close)
        self.origin = self.socket()
        self.origin.bind((LOCAL, 0))
        self.origin.listen()
        self.udp = self.socket(socket.SOCK_DGRAM)
        self.udp.bind((LOCAL, 0))
        ports = fixture_ports()
        self.front = (LOCAL, ports["stream"])
        self.tunnel = (LOCAL, ports["tunnel"])
        folder = self.stack.enter_context(tempfile.TemporaryDirectory())
        guest = self.stack.enter_context(gateway(BINARY, folder, ports["admin"], False))
        self.admin = guest.session("owner", random_password(), "admin", bootstrap=True)
        self.config = {"listeners": [], "services": [], "routes": []}
        for kind in ("tcp", "tls", "udp"):
            upstream = self.udp if kind == "udp" else self.origin
            self.config["listeners"].append({
                "id": kind, "protocol": kind, "bind": LOCAL, "maxConnections": 1,
                "port": self.tunnel[1] if kind == "tls" else self.front[1],
            })
            self.config["services"].append({
                "id": kind, "protocol": "udp" if kind == "udp" else "tcp",
                "endpoints": [{"host": LOCAL, "port": upstream.getsockname()[1]}],
            })
            self.config["routes"].append({
                "id": kind, "listenerId": kind, "serviceId": kind,
                "action": "proxy", "idleSeconds": 180,
                **({"host": HOST} if kind == "tls" else {}),
            })
        self.publish(self.config, 0)

    def socket(self, kind=socket.SOCK_STREAM):
        sock = self.stack.enter_context(socket.socket(socket.AF_INET, kind))
        sock.settimeout(TIMEOUT)
        return sock

    def publish(self, config, revision):
        self.admin.call("/publish", {"config": config, "baseRevision": revision,
                                     "reason": "isolated live metrics"})

    def connect(self, prefix=b""):
        client = self.socket()
        client.connect(self.tunnel if prefix else self.front)
        if prefix:
            client.sendall(prefix)
        server = self.stack.enter_context(self.origin.accept()[0])
        server.settimeout(TIMEOUT)
        self.assertEqual(read_exact(server, len(prefix)), prefix)
        return client, server

    def wait(self, done):
        deadline = time.monotonic() + TIMEOUT
        while True:
            view = self.admin.call("/metrics")
            if done(view):
                return view
            if time.monotonic() >= deadline:
                self.fail(f"metrics did not settle: {view['sessions']}")
            time.sleep(0.025)

    def finished(self, kind):
        # Active gauges and completion totals can change during a scrape.
        return self.wait(lambda m: m["active"] == 0 and session(m, kind)["active"] == 0
                         and session(m, kind)["completed"] == 1)

    def check(self, view, incoming, outgoing, requests):
        self.assertEqual(view["http"]["samples"], 0)
        self.assertTrue(all(row["httpSamples"] == 0 for row in view["series"]))
        self.assertEqual(view["requests"], requests)
        for key, n in (("bytesIn", incoming), ("bytesOut", outgoing)):
            self.assertEqual(view[key], n)
            self.assertEqual(sum(row[key] for row in view["series"]), n)
        self.assertEqual(view["apis"], [])

    def test_half_close_after_rollout_keeps_original_service_and_revision(self):
        client, server = self.connect()
        client.sendall(b"first")
        self.assertEqual(read_exact(server, 5), b"first")
        self.config["routes"][0].update(id="next", serviceId="next")
        self.config["services"][0]["id"] = "next"
        self.publish(self.config, 1)
        # A rejected second connection must not create a new session sample.
        with contextlib.suppress(ConnectionResetError):
            self.socket().connect(self.front)
        client.sendall(b"-last")
        client.shutdown(socket.SHUT_WR)
        self.assertEqual(read_exact(server, 5), b"-last")
        self.assertEqual(server.recv(1), b"")
        server.sendall(b"after-fin")
        self.assertEqual(read_exact(client, 9), b"after-fin")
        live = self.wait(lambda m: m["requests"] >= 1 and m["bytesOut"] >= 9)
        self.check(live, 10, 9, 1)
        self.assertEqual(live["logs"][0]["route"], "<limit>")
        self.assertEqual(live["services"], [])
        self.assertEqual(session(live, "TCP")["active"], 1)
        self.assertEqual(session(live, "TCP")["completed"], 0)
        server.shutdown(socket.SHUT_WR)
        self.assertEqual(client.recv(1), b"")
        final = self.finished("TCP")
        self.check(final, 10, 9, 2)
        self.assertEqual(final["logs"][0]["status"], 200)
        self.assertEqual(final["logs"][0]["revision"], 1)
        self.assertEqual(final["logs"][0]["route"], "tcp")
        self.assertEqual(final["services"][0]["id"], "tcp")
        self.assertEqual(final["services"][0]["bytesIn"], 10)
        self.assertEqual(final["services"][0]["bytesOut"], 9)

    def test_tls_prefix_read_ahead_and_subsequent_traffic(self):
        prefix = client_hello() + b"read-ahead"
        client, server = self.connect(prefix)
        self.check(self.wait(lambda m: m["bytesIn"] >= len(prefix)), len(prefix), 0, 0)
        client.sendall(b"second")
        self.assertEqual(read_exact(server, 6), b"second")
        server.sendall(b"answer")
        self.assertEqual(read_exact(client, 6), b"answer")
        live = self.wait(lambda m: m["bytesOut"] >= 6)
        self.check(live, len(prefix) + 6, 6, 0)
        self.assertEqual(session(live, "TLS")["active"], 1)
        client.shutdown(socket.SHUT_WR)
        self.assertEqual(server.recv(1), b"")
        server.shutdown(socket.SHUT_WR)
        self.assertEqual(client.recv(1), b"")
        final = self.finished("TLS")
        self.check(final, len(prefix) + 6, 6, 1)
        self.assertEqual(final["logs"][0]["status"], 200)
        self.assertEqual(final["logs"][0]["revision"], 1)
        self.assertEqual(final["routes"][0]["bytesIn"], len(prefix) + 6)

    def test_incomplete_tls_hello_is_not_forwarded(self):
        client = self.socket()
        client.connect(self.tunnel)
        client.sendall(client_hello()[:8])
        client.shutdown(socket.SHUT_WR)
        final = self.finished("TLS")
        self.check(final, 0, 0, 1)
        self.assertEqual(final["logs"][0]["revision"], 0)
        self.assertEqual(final["logs"][0]["status"], 400)
        self.assertEqual(final["services"], [])

    def test_idle_timeout_keeps_progress_and_separates_session_duration(self):
        self.config["routes"][0]["idleSeconds"] = 1
        self.publish(self.config, 1)
        client, server = self.connect()
        client.sendall(b"ping")
        self.assertEqual(read_exact(server, 4), b"ping")
        final = self.finished("TCP")
        self.check(final, 4, 0, 1)
        self.assertEqual(final["logs"][0]["revision"], 2)
        self.assertEqual(final["logs"][0]["status"], 408)
        self.assertGreaterEqual(session(final, "TCP")["avgMs"], 950)
        self.assertEqual(final["http"]["avgMs"], 0)
        self.assertEqual(client.recv(1), b"")

    def test_udp_drop_does_not_increment_session_samples(self):
        client = self.socket(socket.SOCK_DGRAM)
        client.sendto(b"first", self.front)
        data, peer = self.udp.recvfrom(1024)
        self.assertEqual(data, b"first")
        self.socket(socket.SOCK_DGRAM).sendto(b"dropped", self.front)
        for payload in (b"one", b"", b"two"):
            self.udp.sendto(payload, peer)
            self.assertEqual(client.recvfrom(1024), (payload, self.front))
        live = self.wait(lambda m: m["requests"] >= 1 and m["bytesOut"] >= 6)
        self.check(live, 5, 6, 1)
        self.assertEqual(live["logs"][0]["route"], "<udp-drop>")
        self.assertEqual(session(live, "UDP")["active"], 1)
        self.assertEqual(session(live, "UDP")["completed"], 0)
        self.publish({}, 1)
        final = self.finished("UDP")
        self.check(final, 5, 6, 2)
        self.assertEqual(final["logs"][0]["revision"], 1)
        self.assertEqual(final["logs"][0]["status"], 499)
        self.assertEqual(final["services"][0]["bytesOut"], 6)

    def test_parallel_sessions_account_across_copy_buffer_boundaries(self):
        count = 8
        for listener in self.config["listeners"]:
            listener["maxConnections"] = count
        self.publish(self.config, 1)
        streams = [self.connect() for _ in range(count)]
        packets = [self.socket(socket.SOCK_DGRAM) for _ in range(count)]
        incoming = outgoing = 0
        for size in (8191, 8192, 8193):
            request, response = b"a" * size, b"b" * (size + 5)
            for client, server in streams:
                client.sendall(request)
                server.sendall(response)
            for client, server in streams:
                self.assertEqual(read_exact(server, len(request)), request)
                self.assertEqual(read_exact(client, len(response)), response)
            for client in packets:
                client.sendto(b"udp", self.front)
                data, peer = self.udp.recvfrom(16)
                self.assertEqual(data, b"udp")
                self.udp.sendto(b"ok", peer)
                self.assertEqual(client.recv(16), b"ok")
            incoming += count * (len(request) + 3)
            outgoing += count * (len(response) + 2)
            live = self.wait(lambda m: m["bytesIn"] >= incoming and m["bytesOut"] >= outgoing)
            self.check(live, incoming, outgoing, 0)
            self.assertEqual(live["active"], 2 * count)
        for client, server in streams:
            client.close()
            server.close()
        self.publish({}, 2)
        final = self.wait(lambda m: m["active"] == 0 and all(
            session(m, kind)["completed"] == count for kind in ("TCP", "UDP")))
        self.check(final, incoming, outgoing, 2 * count)
        for group in ("routes", "services"):
            self.assertEqual(sum(row["bytesIn"] for row in final[group]), incoming)
            self.assertEqual(sum(row["bytesOut"] for row in final[group]), outgoing)

    @unittest.skipUnless(os.environ.get("GATEPINE_TEST_LIVE_MINUTES") == "1",
                         "set GATEPINE_TEST_LIVE_MINUTES=1 for the two-minute test")
    def test_real_minute_buckets_stay_exact_through_close(self):
        client, server = self.connect()
        udp = self.socket(socket.SOCK_DGRAM)
        totals = defaultdict(lambda: [0, 0])
        end = time.monotonic() + 120
        while time.monotonic() < end:
            start = time.time()
            # Keep both directions away from clock edges so the expected
            # bucket does not depend on kernel scheduling of a single write.
            if 3 < start % 60 < 57:
                client.sendall(b"tcp")
                self.assertEqual(read_exact(server, 3), b"tcp")
                server.sendall(b"reply")
                self.assertEqual(read_exact(client, 5), b"reply")
                udp.sendto(b"datagram", self.front)
                data, peer = self.udp.recvfrom(1024)
                self.assertEqual(data, b"datagram")
                self.udp.sendto(b"ok", peer)
                self.assertEqual(udp.recvfrom(1024), (b"ok", self.front))
                self.assertEqual(int(start // 60), int(time.time() // 60))
                minute = time.strftime("%Y-%m-%dT%H:%M:00.000Z", time.gmtime(start))
                totals[minute][0] += 11
                totals[minute][1] += 7
            time.sleep(2)
        self.assertGreaterEqual(len(totals), 2)

        def verify(view, count):
            samples = {row["time"]: [row["bytesIn"], row["bytesOut"]]
                       for row in view["series"] if row["bytesIn"] or row["bytesOut"]}
            self.assertEqual(samples, totals)
            incoming, outgoing = zip(*totals.values())
            self.check(view, sum(incoming), sum(outgoing), count)

        verify(self.admin.call("/metrics"), 0)
        client.close()
        server.close()
        self.publish({}, 1)
        verify(self.wait(lambda m: m["active"] == 0 and m["requests"] == 2), 2)


if __name__ == "__main__":
    unittest.main()
