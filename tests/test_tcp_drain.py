"""Bounded SIGTERM drain of established TCP and TLS passthrough connections."""

from concurrent.futures import ThreadPoolExecutor
import contextlib
import http.client
import os
from pathlib import Path
import select
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import Admin, HOST, LOCAL, TIMEOUT, fixture_ports, make_cert, random_password  # noqa: E402

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
OPENSSL = shutil.which("openssl")
OPTION = "--tcp-drain-seconds"
ENV = "GATEPINE_TCP_DRAIN_SECONDS"


def receive(stream, size):
    data = bytearray()
    while len(data) < size:
        chunk = stream.recv(size - len(data))
        if not chunk:
            raise EOFError("unexpected EOF during transfer")
        data.extend(chunk)
    return bytes(data)


@unittest.skipUnless(BINARY and os.name == "posix", "set GATEPINE_TEST_BINARY on POSIX for SIGTERM")
class TcpDrain(unittest.TestCase):
    def setUp(self):
        self.stack = contextlib.ExitStack()
        self.addCleanup(self.stack.close)
        self.enter = self.stack.enter_context
        self.folder = Path(self.enter(tempfile.TemporaryDirectory(prefix="gatepine-drain-")))
        self.origin = self.enter(socket.socket())
        self.origin.bind((LOCAL, 0))
        self.origin.listen()
        self.origin.settimeout(TIMEOUT)
        ports = fixture_ports()
        self.admin_port, self.front = ports["admin"], ports["tunnel"]

    def command(self, cli=None, env=None):
        command = [str(Path(BINARY).resolve()), "--data-dir", str(self.folder),
                   "--admin", f"{LOCAL}:{self.admin_port}"]
        child = {k: v for k, v in os.environ.items() if not k.startswith("GATEPINE_")}
        child.update(TOKIO_WORKER_THREADS="2", RUST_LOG="error")
        if cli is not None:
            command.append(f"{OPTION}={cli}")
        if env is not None:
            child[ENV] = str(env)
        return dict(args=command, env=child, cwd=self.folder, stdout=subprocess.DEVNULL)

    def clean_child(self):
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait(timeout=TIMEOUT)

    def start(self, *, cli=None, env=None, protocol="tcp", idle=60):
        # Own the process directly to exercise both CLI precedence and SIGTERM.
        self.proc = subprocess.Popen(**self.command(cli, env))
        self.stack.callback(self.clean_child)
        guest = Admin(self.admin_port)
        until = time.monotonic() + 20
        while True:
            self.assertIsNone(self.proc.poll(), "gateway exited before /status")
            try:
                self.assertFalse(guest.call("/status")["initialized"])
                break
            except (OSError, http.client.HTTPException):
                if time.monotonic() >= until:
                    self.fail("gateway did not start")
                time.sleep(0.025)
        self.admin = guest.session("owner", random_password(), "admin", bootstrap=True)
        self.config = {
            "listeners": [{"id": "front", "protocol": protocol, "bind": LOCAL, "port": self.front}],
            "services": [{"id": "origin", "protocol": "tcp",
                          "endpoints": [{"host": LOCAL, "port": self.origin.getsockname()[1]}]}],
            "routes": [{"id": "pass", "listenerId": "front", "action": "proxy", "serviceId": "origin",
                        "idleSeconds": idle, **({"host": HOST} if protocol == "tls" else {})}],
        }
        self.publish(0, self.config)

    def publish(self, base, config):
        applied = self.admin.call("/publish", {"config": config, "baseRevision": base,
                                               "reason": "Isolated TCP drain check"})
        self.assertEqual(applied["revision"], base + 1)

    def connect(self):
        return self.enter(socket.create_connection((LOCAL, self.front), TIMEOUT))

    def accept(self):
        peer = self.enter(self.origin.accept()[0])
        peer.settimeout(TIMEOUT)
        return peer

    def established(self):
        pair = self.connect(), self.accept()
        self.exchange(*pair)
        return pair

    def exchange(self, client, peer, data=b"before\x00\xff"):
        client.sendall(data)
        self.assertEqual(receive(peer, len(data)), data)
        peer.sendall(data[::-1])
        self.assertEqual(receive(client, len(data)), data[::-1])

    def refused(self, port):
        # An accepted socket can race with delivery of SIGTERM. Wait for a
        # real refusal, not just a client-side close or a fixed time offset.
        until = time.monotonic() + 2
        while True:
            try:
                with socket.create_connection((LOCAL, port), 0.5):
                    pass
            except ConnectionRefusedError:
                return
            except ConnectionResetError:
                # Linux can reset the last half-open connection while the
                # accept queue closes. Keep probing for an actual refusal.
                pass
            if time.monotonic() >= until:
                self.fail(f"port {port} still accepts connections")
            time.sleep(0.02)

    def stop(self):
        start = time.monotonic()
        self.proc.send_signal(signal.SIGTERM)
        self.refused(self.admin_port)
        self.refused(self.front)
        return start

    def closed(self, *peers):
        for peer in peers:
            peer.settimeout(2)
            try:
                self.assertEqual(peer.recv(1), b"")
            except (ConnectionResetError, ConnectionAbortedError):
                pass

    def exited(self, start, limit):
        remaining = start + limit - time.monotonic()
        self.assertGreater(remaining, 0, "shutdown took longer than expected")
        self.assertEqual(self.proc.wait(timeout=remaining), 0)
        return time.monotonic() - start

    def test_invalid_cli_and_environment_are_rejected_at_startup(self):
        for options in ({"cli": -1}, {"cli": "1.5"}, {"cli": 11}, {"env": 11}, {"env": "invalid"}):
            with self.subTest(options=options):
                result = subprocess.run(**self.command(**options), timeout=5, stderr=subprocess.PIPE)
                self.assertEqual(result.returncode, 2)
                self.assertIn(OPTION.encode(), result.stderr)

    def test_default_stops_only_on_global_shutdown_not_listener_retirement(self):
        self.start()
        pair = self.established()
        self.config["routes"][0]["note"] = "updated"
        self.publish(1, self.config)
        self.exchange(*pair, b"published")
        self.publish(2, {"listeners": [], "services": [], "routes": []})
        self.refused(self.front)
        self.assertEqual(self.admin.call("/config")["revision"], 3)
        self.exchange(*pair, b"retired")
        self.exited(self.stop(), 3)
        self.closed(*pair)

    def test_cli_zero_overrides_environment(self):
        self.start(cli=0, env=10)
        pair = self.established()
        self.exited(self.stop(), 3)
        self.closed(*pair)

    def test_both_workers_finish_half_closed_requests_and_exit_early(self):
        self.start(cli=10, env=0)
        pairs = [self.established(), self.established()]
        start = self.stop()
        for index, (client, peer) in enumerate(pairs):
            self.assertIsNone(self.proc.poll())
            request = bytes([index]) + bytes(range(256)) * 65
            client.sendall(request)
            client.shutdown(socket.SHUT_WR)
            self.assertEqual(receive(peer, len(request)), request)
            self.assertEqual(peer.recv(1), b"")
            peer.sendall(request[::-1])
            peer.shutdown(socket.SHUT_WR)
            self.assertEqual(receive(client, len(request)), request[::-1])
            self.assertEqual(client.recv(1), b"")
        self.exited(start, 5)

    def test_activity_on_both_workers_does_not_extend_the_environment_window(self):
        self.start(env=2)
        pairs = [self.established(), self.established()]
        start = self.stop()
        last_ack = 0
        while self.proc.poll() is None and time.monotonic() - start < 4:
            try:
                for index, pair in enumerate(pairs):
                    self.exchange(*pair, bytes([index, 255]))
            except (EOFError, ConnectionError):
                break
            last_ack = time.monotonic() - start
            try:
                self.proc.wait(timeout=0.05)
            except subprocess.TimeoutExpired:
                continue
        self.assertGreater(last_ack, 1.25, "the two active relays closed too early")
        self.assertGreater(self.exited(start, 4), 1.7)
        for pair in pairs:
            self.closed(*pair)

    def test_shorter_route_idle_timeout_still_applies(self):
        self.start(env=10, idle=1)
        pair = self.established()
        start = self.stop()
        self.exchange(*pair, b"reset idle")
        last = time.monotonic()
        self.exited(start, 4)
        self.assertGreater(time.monotonic() - last, 0.6)
        self.closed(*pair)

    @unittest.skipUnless(OPENSSL, "install openssl for the TLS passthrough check")
    def test_tls_relay_can_finish_but_pending_client_hello_does_not_drain(self):
        server, context, _ = make_cert(self.folder, OPENSSL)
        self.start(cli=10, protocol="tls")
        worker = self.enter(ThreadPoolExecutor(max_workers=1))
        client = self.enter(context.wrap_socket(self.connect(), server_hostname=HOST,
                                                do_handshake_on_connect=False))
        ready = worker.submit(client.do_handshake)
        peer = self.enter(server.wrap_socket(self.accept(), server_side=True))
        ready.result(timeout=TIMEOUT)
        self.exchange(client, peer)

        pending = self.connect()
        pending.sendall(b"\x16\x03")
        until = time.monotonic() + TIMEOUT
        while True:
            sessions = self.admin.call("/metrics")["sessions"]
            if next(item["active"] for item in sessions if item["protocol"] == "TLS") == 2:
                break
            if time.monotonic() >= until:
                self.fail("TLS listener did not accept both connections")
            time.sleep(0.025)

        start = self.stop()
        self.closed(pending)
        self.assertLess(time.monotonic() - start, 4, "pending SNI hit its normal 5s timeout")
        self.assertFalse(select.select([self.origin], [], [], 0)[0])
        self.exchange(client, peer, b"after SIGTERM")
        closing = worker.submit(client.unwrap)
        with peer.unwrap(), closing.result(timeout=TIMEOUT):
            pass
        self.exited(start, 6)


if __name__ == "__main__":
    unittest.main()
