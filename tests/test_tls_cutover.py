"""Real end-to-end TLS sessions across a single-host SNI cutover and rollback."""

from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import contextlib
import os
from pathlib import Path
import select
import shutil
import socket
import ssl
import sys
import tempfile
import time
from typing import NamedTuple
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts import smoke  # noqa: E402

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
OPENSSL = shutil.which("openssl")
LOCAL, TIMEOUT = smoke.LOCAL, smoke.TIMEOUT
PORTAL, DOCS = smoke.HOST, "docs.example.test"


class Origin(NamedTuple):
    host: str
    listener: socket.socket
    server: ssl.SSLContext
    client: ssl.SSLContext
    leaf: bytes

    @property
    def port(self):
        return self.listener.getsockname()[1]


def origin(stack, directory, host):
    directory.mkdir()
    # Only change the fixture's DNS name while issuing its temporary cert.
    with patch.object(smoke, "HOST", host):
        server, client, pem = smoke.make_cert(directory, OPENSSL)
    server.set_servername_callback(lambda stream, name, _: setattr(stream, "observed_sni", name))
    listener = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_STREAM))
    listener.settimeout(TIMEOUT)
    listener.bind((LOCAL, 0))
    listener.listen()
    return Origin(host, listener, server, client, ssl.PEM_cert_to_DER_cert(pem["certPem"]))


def receive(stream, size):
    data = bytearray()
    while len(data) < size:
        block = stream.recv(size - len(data))
        if not block:
            raise EOFError("TLS stream closed before the complete payload")
        data.extend(block)
    return bytes(data)


@unittest.skipUnless(BINARY and OPENSSL, "set GATEPINE_TEST_BINARY and install openssl")
class TlsCutover(unittest.TestCase):
    def setUp(self):
        self.stack = contextlib.ExitStack()
        self.addCleanup(self.stack.close)
        root = Path(self.stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-sni-")))
        self.nodes = {key: origin(self.stack, root / key, host)
                      for key, host in (("a", PORTAL), ("b", PORTAL), ("c", DOCS))}
        self.assertEqual(len({node.leaf for node in self.nodes.values()}), 3)
        ports = smoke.fixture_ports()
        self.front = (LOCAL, ports["tunnel"])
        data = root / "gateway"
        data.mkdir()
        guest = self.stack.enter_context(smoke.gateway(
            BINARY, data, ports["admin"], False, extra_env={"TOKIO_WORKER_THREADS": "2"}))
        self.admin = guest.session("owner", smoke.random_password(), "admin", bootstrap=True)
        self.peer = self.stack.enter_context(ThreadPoolExecutor(max_workers=1))
        self.live = []
        self.expected = []

    def publish(self, base, target):
        config = {
            "listeners": [{"id": "tunnel", "bind": LOCAL, "port": self.front[1], "protocol": "tls"}],
            "services": [{"id": key, "protocol": "tcp", "endpoints": [{"host": LOCAL, "port": node.port}]}
                         for key, node in self.nodes.items()],
            "routes": [{"id": route, "listenerId": "tunnel", "host": host,
                        "action": "proxy", "serviceId": service}
                       for route, host, service in (("portal", PORTAL, target), ("docs", DOCS, "c"))],
        }
        result = self.admin.call("/publish", {"config": config, "baseRevision": base,
                                              "reason": "Isolated SNI cutover"})
        self.assertEqual(result["revision"], base + 1)
        return result["config"]

    def open_session(self, revision, key):
        node = self.nodes[key]
        raw = self.stack.enter_context(socket.create_connection(self.front, timeout=TIMEOUT))
        client = self.stack.enter_context(node.client.wrap_socket(
            raw, server_hostname=node.host, do_handshake_on_connect=False))
        # Both endpoints live in this test. Drive the client concurrently with
        # accept/handshake on the origin so no long-running server is needed.
        handshake = self.peer.submit(client.do_handshake)
        ready, _, _ = select.select([n.listener for n in self.nodes.values()], [], [], TIMEOUT)
        self.assertEqual(ready, [node.listener], f"wrong TCP destination for {node.host} at v{revision}")
        incoming = self.stack.enter_context(node.listener.accept()[0])
        incoming.settimeout(TIMEOUT)
        upstream = self.stack.enter_context(node.server.wrap_socket(incoming, server_side=True))
        handshake.result(timeout=TIMEOUT)
        self.assertEqual(upstream.observed_sni, node.host)
        self.assertEqual(client.getpeercert(binary_form=True), node.leaf)
        self.live.append((key, client, upstream))
        route = "portal" if node.host == PORTAL else "docs"
        self.expected.append((revision, route, key, f"{LOCAL}:{node.port}", "TLS", 200))

    def exchange(self, revision):
        for index, (key, client, upstream) in enumerate(self.live):
            marker = bytes([revision, index, 0, 255]) + key.encode("ascii")
            client.sendall(b"client" + marker)
            self.assertEqual(receive(upstream, 6 + len(marker)), b"client" + marker)
            upstream.sendall(b"origin" + marker)
            self.assertEqual(receive(client, 6 + len(marker)), b"origin" + marker)
        self.settled(revision)

    def settled(self, revision):
        count = len(self.live)
        done = len(self.expected) - count
        by_node = Counter(key for key, _, _ in self.live)
        expected = {key: by_node[key] for key in self.nodes}
        deadline = time.monotonic() + TIMEOUT
        while True:
            view = self.admin.call("/metrics")
            self.assertTrue(view["ready"])
            self.assertEqual(view["revision"], revision)
            tls = next(row for row in view["sessions"] if row["protocol"] == "TLS")
            active = (view["active"], view["connections"]["active"], tls["active"])
            flights = {row["service"]: row["inFlight"] for row in view["health"]}
            if (active == (count,) * 3 and flights == expected and tls["completed"] == done
                    and view["requests"] == len(view["logs"]) == done):
                return view
            if time.monotonic() >= deadline:
                self.fail(f"v{revision}: wanted {count} live and {done} done, got {active}, {flights}, {tls}")
            time.sleep(0.025)

    def test_two_domains_share_port_and_keep_their_original_tls_sessions(self):
        first = self.publish(0, "a")
        self.open_session(1, "a")
        self.open_session(1, "c")
        self.exchange(1)

        self.publish(1, "b")
        # Reverse the order so each hostname visits both round-robin workers.
        self.open_session(2, "c")
        self.open_session(2, "b")
        self.exchange(2)

        restored = self.admin.call("/rollback", {"baseRevision": 2, "revision": 1,
                                                  "reason": "Restore original SNI destination"})
        self.assertEqual(restored["revision"], 3)
        self.assertEqual(restored["config"], first)
        self.open_session(3, "a")
        self.open_session(3, "c")
        self.exchange(3)

        # Exchange close_notify at both ends to avoid an abrupt TCP reset.
        for _, client, upstream in self.live:
            closing = self.peer.submit(client.unwrap)
            with upstream.unwrap(), closing.result(timeout=TIMEOUT):
                pass
        self.live.clear()
        final = self.settled(3)
        self.assertEqual(final["http"]["samples"], 0)
        self.assertCountEqual([(row["revision"], row["route"], row["service"], row["upstream"],
                                row["method"], row["status"]) for row in final["logs"]], self.expected)


if __name__ == "__main__":
    unittest.main()
