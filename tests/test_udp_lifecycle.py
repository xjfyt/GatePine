"""Isolated UDP listener lifecycle, multi-address bindings and packet boundaries."""
import contextlib
import os
from pathlib import Path
import socket
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.smoke import LOCAL, TIMEOUT, fixture_ports, gateway, random_password  # noqa: E402

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
SECOND = "127.0.0.2"


def datagram(stack, host=LOCAL):
    sock = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
    sock.settimeout(TIMEOUT)
    sock.bind((host, 0))
    return sock


def config(port, binds, upstream, limit=4):
    return {
        "listeners": [
            {"id": f"l{i}", "protocol": "udp", "bind": bind, "port": port,
             "maxConnections": limit} for i, bind in enumerate(binds)
        ],
        "services": [
            {"id": "echo", "protocol": "udp", "allowIps": ["127.0.0.0/8"],
             "endpoints": [{"host": LOCAL, "port": upstream.getsockname()[1]}]}
        ],
        "routes": [
            {"id": f"r{i}", "action": "proxy", "listenerId": f"l{i}",
             "serviceId": "echo", "idleSeconds": 60} for i in range(len(binds))
        ],
    }


def change(cfg, revision):
    return {"config": cfg, "baseRevision": revision, "reason": "isolated UDP lifecycle"}


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for isolated UDP checks")
class UdpLifecycle(unittest.TestCase):
    def setUp(self):
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        self.stack = stack
        self.upstream = datagram(stack)
        self.client = datagram(stack)
        ports = fixture_ports()
        self.front = (LOCAL, ports["stream"])
        folder = stack.enter_context(tempfile.TemporaryDirectory())
        guest = stack.enter_context(gateway(BINARY, folder, ports["admin"], False))
        self.admin = guest.session("owner", random_password(), "admin", bootstrap=True)

    def wait_metrics(self, done):
        deadline = time.monotonic() + TIMEOUT
        while True:
            view = self.admin.call("/metrics")
            if done(view):
                return view
            if time.monotonic() >= deadline:
                self.fail("UDP session metrics did not settle")
            time.sleep(0.03)

    def send(self, client, destination, upstream, payload):
        self.assertEqual(client.sendto(payload, destination), len(payload))
        data, peer = upstream.recvfrom(65536)
        self.assertEqual(data, payload)
        return peer

    def reply(self, upstream, peer, client, payload):
        self.assertEqual(upstream.sendto(payload, peer), len(payload))
        data, source = client.recvfrom(65536)
        self.assertEqual(data, payload)
        return source

    def test_empty_packets_multiple_replies_rollout_and_listener_retirement(self):
        other = datagram(self.stack)
        second = datagram(self.stack)
        self.admin.call("/publish", change(config(self.front[1], [LOCAL], self.upstream), 0))
        peer = self.send(self.client, self.front, self.upstream, b"")
        for reply in (b"", b"reply", b"\x00\x01\x00"):
            self.assertEqual(self.reply(self.upstream, peer, self.client, reply), self.front)

        # Existing mappings retain their destination through an endpoint change.
        self.admin.call("/publish", change(config(self.front[1], [LOCAL], other), 1))
        self.assertEqual(self.send(self.client, self.front, self.upstream, b"old"), peer)
        next_peer = self.send(second, self.front, other, b"new")
        self.assertEqual(self.reply(other, next_peer, second, b"new-ok"), self.front)
        self.assertEqual(self.reply(self.upstream, peer, self.client, b"old-ok"), self.front)
        self.admin.call("/publish", change({}, 2))
        metrics = self.wait_metrics(lambda m: m["requests"] >= 2 and not m["connections"]["active"])
        self.assertEqual(metrics["active"], 0)
        self.assertEqual(metrics["requests"], 2)
        self.assertEqual(metrics["bytesIn"], 6)
        self.assertEqual(metrics["bytesOut"], 20)
        self.assertEqual([e["status"] for e in metrics["logs"]], [499, 499])
        # A newly bound listener must not recover the old mapping for the same peer.
        self.admin.call("/publish", change(config(self.front[1], [LOCAL], other), 3))
        rebound = self.send(self.client, self.front, other, b"after")
        self.assertEqual(self.reply(other, rebound, self.client, b"ok"), self.front)

    def test_session_limit_is_observable_and_existing_peer_still_works(self):
        self.admin.call("/publish", change(config(self.front[1], [LOCAL], self.upstream, 1), 0))
        peer = self.send(self.client, self.front, self.upstream, b"one")
        other = datagram(self.stack)
        other.sendto(b"two", self.front)
        view = self.wait_metrics(lambda m: m["requests"] >= 1)
        entry = view["logs"][0]
        self.assertEqual((entry["route"], entry["method"], entry["status"], entry["reason"]),
                         ("<udp-drop>", "UDP", 503, "udp_session_limit"))
        self.assertEqual(view["connections"]["active"], 1)
        self.assertEqual(self.send(self.client, self.front, self.upstream, b"still"), peer)
        self.assertEqual(self.reply(self.upstream, peer, self.client, b"ok"), self.front)

    def test_separate_bindings_preserve_source_address_and_independent_sessions(self):
        try:
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
                probe.bind((SECOND, self.front[1]))
        except OSError as exc:
            self.skipTest(f"second loopback unavailable ({exc})")
        other = (SECOND, self.front[1])
        cfg = config(self.front[1], [LOCAL, SECOND], self.upstream)
        self.admin.call("/publish", change(cfg, 0))
        peer_a = self.send(self.client, self.front, self.upstream, b"A")
        peer_b = self.send(self.client, other, self.upstream, b"B")
        self.assertNotEqual(peer_a, peer_b)
        for peer, dst in ((peer_b, other), (peer_a, self.front), (peer_b, other)):
            self.assertEqual(self.reply(self.upstream, peer, self.client, b"response"), dst)

    @unittest.skipUnless(
        sys.platform.startswith("linux") and os.getenv("GATEPINE_TEST_ISOLATED_UDP") == "1",
        "wildcard demonstration requires an explicitly isolated Linux network",
    )
    def test_wildcard_merges_destinations_and_warns_before_publication(self):
        self.assertEqual([name for _, name in socket.if_nameindex()], ["lo"])
        cfg = config(self.front[1], ["0.0.0.0"], self.upstream)
        warnings = self.admin.call("/preview", change(cfg, 0))["warnings"]
        self.assertTrue(any("UDP" in line and "通配" in line for line in warnings))
        self.admin.call("/publish", change(cfg, 0))
        peer = self.send(self.client, self.front, self.upstream, b"first")
        other = (SECOND, self.front[1])
        self.assertEqual(self.send(self.client, other, self.upstream, b"second"), peer)
        first = self.reply(self.upstream, peer, self.client, b"one")
        second = self.reply(self.upstream, peer, self.client, b"two")
        # This documents the limitation on an isolated Linux loopback interface.
        self.assertEqual(first, second)
        self.assertNotEqual((first, second), (self.front, other))


if __name__ == "__main__":
    unittest.main()
