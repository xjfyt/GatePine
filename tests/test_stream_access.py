"""Loopback byte streams and datagrams under changes to the service IP lists."""
import contextlib
import json
import os
from pathlib import Path
import select
import socket
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.smoke import (  # noqa: E402
    LOCAL, TIMEOUT, fixture_ports, gateway, random_password,
)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")


@contextlib.contextmanager
def instance(protocol):
    kind = socket.SOCK_DGRAM if protocol == "udp" else socket.SOCK_STREAM
    with socket.socket(socket.AF_INET, kind) as upstream, tempfile.TemporaryDirectory() as tmp:
        upstream.bind((LOCAL, 0))
        upstream.settimeout(TIMEOUT)
        if protocol == "tcp":
            upstream.listen()
        ports = fixture_ports()
        front = (LOCAL, ports["stream"])
        with gateway(BINARY, tmp, ports["admin"], False) as guest:
            admin = guest.session("owner", random_password(), "admin", bootstrap=True)
            config = {
                "listeners": [{"id": "entry", "protocol": protocol, "bind": LOCAL, "port": front[1]}],
                "services": [{
                    "id": "internal", "protocol": protocol, "allowIps": ["127.0.0.0/8"],
                    "note": "内网测试服务",
                    "endpoints": [{"host": LOCAL, "port": upstream.getsockname()[1]}],
                }],
                "routes": [{
                    "id": "forward", "action": "proxy", "listenerId": "entry",
                    "serviceId": "internal", "note": "仅回环访问",
                    "idleSeconds": 1 if protocol == "udp" else 60,
                }],
            }
            admin.call("/publish", {"config": config, "baseRevision": 0, "reason": "Local subnet"})
            yield admin, front, upstream


def block_new_peers(admin, rule):
    state = admin.call("/config")
    config = state["config"]
    config["services"][0]["denyIps"] = [rule]
    return admin.call("/publish", {
        "config": config, "baseRevision": state["revision"], "reason": "Exclude local peer",
    })


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY to run isolated stream checks")
class StreamAccess(unittest.TestCase):
    def check_totals(self, admin, protocol, incoming, outgoing):
        # A UDP session accounts for all its datagrams together when it expires.
        deadline = time.monotonic() + TIMEOUT
        while True:
            report = admin.call("/metrics")
            if report["requests"] >= 2:
                break
            if time.monotonic() >= deadline:
                self.fail("stream sessions did not settle")
            time.sleep(0.05)
        self.assertEqual(report["apis"], [])
        self.assertEqual(len(report["services"]), 1)
        service = report["services"][0]
        self.assertEqual(service["id"], "internal")
        self.assertEqual(service["requests"], 2)
        self.assertEqual(service["errors"], 1)
        self.assertEqual(service["bytesIn"], incoming)
        self.assertEqual(service["bytesOut"], outgoing)
        self.assertEqual(
            sorted((item["method"], item["route"], item["status"]) for item in report["logs"]),
            [(protocol, "forward", 200), (protocol, "forward", 403)],
        )

    def test_server_first_binary_tcp_survives_publication(self):
        greeting = b"GatePine-Stream/1.0\r\n"
        payload = bytes(range(256)) * 65
        with instance("tcp") as (admin, front, upstream):
            with socket.create_connection(front, TIMEOUT) as client:
                # A server-first protocol must not wait for the client to send data.
                with upstream.accept()[0] as backend, client.makefile("rb") as reader:
                    backend.settimeout(TIMEOUT)
                    backend.sendall(greeting)
                    self.assertEqual(reader.read(len(greeting)), greeting)
                    updated = block_new_peers(admin, LOCAL)
                    self.assertEqual(updated["config"]["services"][0]["note"], "内网测试服务")
                    self.assertEqual(updated["config"]["routes"][0]["note"], "仅回环访问")
                    with socket.create_connection(front, TIMEOUT) as rejected:
                        try:
                            self.assertEqual(rejected.recv(1), b"")
                        except ConnectionResetError:
                            pass
                    client.sendall(payload)
                    client.shutdown(socket.SHUT_WR)
                    with backend.makefile("rb") as request:
                        self.assertEqual(request.read(), payload)
                    backend.sendall(payload[::-1])
                    backend.shutdown(socket.SHUT_WR)
                    self.assertEqual(reader.read(), payload[::-1])
            self.check_totals(admin, "TCP", len(payload), len(greeting) + len(payload))
            self.assertFalse(select.select([upstream], [], [], 0)[0])

    def test_udp_telemetry_datagrams_and_denied_new_peer(self):
        with instance("udp") as (admin, front, upstream), contextlib.ExitStack() as stack:
            # Keep the original client open so another socket gets a new source port.
            def client():
                sock = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
                sock.settimeout(TIMEOUT)
                sock.connect(front)
                return sock

            sender = client()
            incoming = outgoing = 0
            for seq in (1, 2):
                packet = json.dumps({"seq": seq, "temperature": 21.5 + seq}).encode()
                sender.send(packet)
                actual, peer = upstream.recvfrom(1024)
                self.assertEqual(actual, packet)
                ack = json.dumps({"ack": json.loads(actual)["seq"]}).encode()
                upstream.sendto(ack, peer)
                self.assertEqual(json.loads(sender.recv(1024)), {"ack": seq})
                incoming += len(packet)
                outgoing += len(ack)

            block_new_peers(admin, "127.0.0.0/24")
            rejected = client()
            rejected.send(b'{"seq": 3, "temperature": 24.5}')
            self.check_totals(admin, "UDP", incoming, outgoing)
            self.assertFalse(select.select([upstream, rejected], [], [], 0)[0])


if __name__ == "__main__":
    unittest.main()
