"""Count real origin TCP connections across complete and interrupted HTTP/1.1 bodies.

Use GATEPINE_TEST_BINARY with unittest or --baseline OLD --candidate NEW from
the project root. Only a private loopback instance and generated data are used.
"""
import argparse
import contextlib
import hashlib
import http.client
import http.server
import json
import os
from pathlib import Path
import socket
import sys
import tempfile
import threading
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.smoke import (HOST, LOCAL, TIMEOUT, check, fixture_ports, gateway,
                           random_password, running_server)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
SPLIT = ("chunk", "trailer", "events", "cut", "invalid", "invalid-trailer", "close")
ABORT = ("cancel", "timeout")
BROKEN = ("cut", "invalid", "invalid-trailer", "timeout")
FIRST = b"data: first\n\n"
LAST = b"data: last\n\n"


def chunk(payload):
    return b"%x\r\n" % len(payload) + payload + b"\r\n"


class Origin(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def setup(self):
        super().setup()
        self.connection.settimeout(TIMEOUT)
        self.connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        with self.server.lock:
            self.server.accepted += 1
            self.serial = self.server.accepted

    def log_message(self, *_):
        pass

    def do_POST(self):
        if self.rfile.read(int(self.headers["Content-Length"])) != b'{"stream":true}':
            self.send_error(400)
            return
        self.do_GET()

    def do_GET(self):
        name = self.path[1:]
        with self.server.lock:
            self.server.hits.append(name)
            resume = self.server.resume
            closed = self.server.closed
        self.send_response(200)
        self.send_header("X-Origin-Serial", str(self.serial))
        if name == "fixed":
            self.send_header("Content-Length", "2")
            self.end_headers()
            self.wfile.write(b"ok")
            return
        if name in ("close", "delimited"):
            self.send_header("Connection", "close")
            self.close_connection = True
        if name == "delimited":
            self.end_headers()
            self.wfile.write(b"ended")
            return
        if name in ("trailer", "trailer-only", "invalid-trailer"):
            self.send_header("Trailer", "X-End")
        if name in ("events", "cancel", "timeout"):
            self.send_header("Content-Type", "text/event-stream")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        if name == "trailer-only":
            self.wfile.write(b"0\r\nX-End: yes\r\n\r\n")
            return
        self.wfile.write(chunk(FIRST))
        self.wfile.flush()
        if name in ABORT:
            # Send no further frames. A closed consumer or idle deadline
            # must release the origin socket even when the upstream is quiet.
            self.close_connection = True
            try:
                if self.connection.recv(1) == b"":
                    closed.set()
            except ConnectionResetError:
                closed.set()
            return
        if name not in SPLIT or not resume.wait(TIMEOUT):
            self.close_connection = True
            return
        if name == "cut":
            self.close_connection = True
            self.wfile.write(b"5\r\nxy")
        elif name == "invalid":
            self.wfile.write(b"Z\r\n")
        elif name == "invalid-trailer":
            self.wfile.write(b"0\r\nbroken\r\n\r\n")
        else:
            trailer = b"X-End: yes\r\n" if name == "trailer" else b""
            self.wfile.write(chunk(LAST) + b"0\r\n" + trailer + b"\r\n")


def configure(port, target):
    return {
        "listeners": [{"id": "web", "bind": LOCAL, "port": port, "protocol": "http"}],
        "routes": [{"id": "chunks", "listenerId": "web", "host": HOST,
                    "pathPrefix": "/", "action": "proxy", "serviceId": "origin",
                    "requestId": True}],
        "services": [{"id": "origin", "protocol": "http", "maxInFlight": 2,
                      "responseIdleMs": 1250, "retries": 0,
                      "endpoints": [{"host": LOCAL, "port": target}]}],
    }


def settled(admin, request_id):
    deadline = time.monotonic() + 4
    while True:
        view = admin.call("/metrics")
        row = next((e for e in view["logs"] if e.get("requestId") == request_id), None)
        if row and view["health"][0]["inFlight"] == 0 and view["serviceLimits"][0]["inFlight"] == 0:
            return row["status"], row.get("reason", "")
        if time.monotonic() >= deadline:
            raise AssertionError("missing access record or leaked in-flight activity")
        time.sleep(.02)


def request(port, origin, admin, name, post=False):
    with origin.lock:
        before = len(origin.hits)
        resume = origin.resume = threading.Event()
        closed = origin.closed = threading.Event()
    conn = http.client.HTTPConnection(LOCAL, port, timeout=TIMEOUT)
    try:
        payload = b'{"stream":true}' if post else None
        conn.request("POST" if post else "GET", "/" + name, body=payload,
                     headers={"Host": HOST, "TE": "trailers"})
        with conn.getresponse() as reply:
            check(reply.status == 200, f"{name} initial status {reply.status}")
            serial = int(reply.getheader("X-Origin-Serial"))
            request_id = reply.getheader("X-Request-Id")
            check(request_id, f"{name} missing request ID")
            if name == "fixed":
                check(reply.read() == b"ok", "control response mismatch")
            elif name == "delimited":
                check(reply.read() == b"ended", "close-delimited response mismatch")
            elif name == "trailer-only":
                check(reply.read() == b"", "empty response mismatch")
            else:
                check(reply.read(len(FIRST)) == FIRST, f"{name} first frame")
                resume.set()
                if name == "cancel":
                    if conn.sock:
                        conn.sock.shutdown(socket.SHUT_RDWR)
                elif name in BROKEN:
                    try:
                        reply.read()
                    except (http.client.IncompleteRead, ConnectionResetError):
                        pass
                    else:
                        raise AssertionError(f"{name} silently completed a broken response")
                else:
                    check(reply.read() == LAST, f"{name} final frame")
    finally:
        conn.close()
        resume.set()
    if name in ABORT:
        check(closed.wait(4), f"{name} left a quiet upstream open")
    status, reason = settled(admin, request_id)
    with origin.lock:
        check(origin.hits[before:] == [name], f"{name} unexpected replay")
    return serial, status, reason


def digest(path):
    sha = hashlib.sha256()
    with Path(path).open("rb") as f:
        for block in iter(lambda: f.read(65536), b""):
            sha.update(block)
    return sha.hexdigest()


def measure(binary, repeats):
    with contextlib.ExitStack() as stack:
        origin = running_server(stack, http.server.ThreadingHTTPServer, Origin)
        origin.lock, origin.accepted, origin.hits = threading.Lock(), 0, []
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gp-chunks-"))
        ports = fixture_ports()
        guest = stack.enter_context(gateway(binary, folder, ports["admin"], False, extra_env={
            "TOKIO_WORKER_THREADS": "1", "GATEPINE_POOL_IDLE": "1", "RUST_LOG": "off"}))
        admin = guest.session("local", random_password(), "admin", bootstrap=True)
        admin.call("/publish", {"baseRevision": 0, "reason": "HTTP/1 chunk lifecycle",
                                "config": configure(ports["web"], origin.server_port)})

        def run(name):
            return request(ports["web"], origin, admin, name)

        def probe():
            peer, status, _ = run("fixed")
            check(status == 200, "control request did not finish normally")
            return peer

        peers = []
        first = probe()
        for _ in range(repeats):
            peer, status, _ = run("chunk")
            check(status == 200, "chunked response was not logged as complete")
            peers.append(peer)
        peers.append(probe())
        cases = {}
        for name in ("fixed", "chunk", "trailer", "events", "trailer-only", "cancel", "cut",
                     "invalid", "invalid-trailer", "timeout", "close", "delimited"):
            current, status, reason = run(name)
            cases[name] = {"reused": current == probe(), "status": status, "reason": reason}
        # Nonempty POST takes the duplex driver path. Confirm the same
        # classification without assuming which task recycles the socket first.
        uploads = {}
        for name in ("events", "trailer", "trailer-only", "cancel", "cut"):
            current, status, reason = request(ports["web"], origin, admin, name, post=True)
            uploads[name] = {"reused": current == probe(), "status": status, "reason": reason}
        metrics = admin.call("/metrics")
        with origin.lock:
            check(metrics["requests"] == len(origin.hits), "request total differs from origin")
            requests, accepted = len(origin.hits), origin.accepted
        return {"binarySha256": digest(binary), "workers": 1, "idleLimit": 1, "requests": requests,
                "originConnections": accepted, "repeats": repeats,
                "chunkSequenceConnections": len(set([first] + peers)), "cases": cases, "uploads": uploads}


def verify(row, candidate):
    for name, case in row["cases"].items():
        if name in ("chunk", "trailer", "events", "fixed"):
            if candidate or name == "fixed":
                check(case["reused"] and (case["status"], case["reason"]) == (200, "upstream"),
                      f"{name} expected clean reuse")
        elif name == "trailer-only":
            # With no DATA the reply may already be buffered at header time.
            if candidate:
                check((case["status"], case["reason"]) == (200, "upstream"),
                      "terminal-only response was classified as cancelled")
        else:
            check(not case["reused"], f"{name} incorrectly reused a socket")
            if name == "cancel":
                expected = (499, "cancelled")
            elif name == "timeout":
                expected = (504, "idle_timeout")
            elif name in BROKEN:
                expected = (502, "stream_error")
            else:
                expected = (200, "upstream")
            check((case["status"], case["reason"]) == expected, f"{name} access classification")
    if candidate:
        for name, case in row["uploads"].items():
            expected = {"cut": (502, "stream_error"), "cancel": (499, "cancelled")}.get(
                name, (200, "upstream"))
            check((case["status"], case["reason"]) == expected, f"{name} POST classification")
            if name in ("cut", "cancel"):
                check(not case["reused"], f"{name} reused interrupted POST")
        check(row["chunkSequenceConnections"] == 1, "completed chunks unnecessarily opened a new connection")


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class ChunkLifecycle(unittest.TestCase):
    def test_streaming_completion_and_failures(self):
        verify(measure(BINARY, 6), True)


def compare():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--repeats", default=16, type=int)
    args = parser.parse_args()
    if not 1 <= args.repeats <= 256:
        parser.error("repeats must be in 1..256")
    old = measure(args.baseline, args.repeats)
    new = measure(args.candidate, args.repeats)
    print(json.dumps({"baseline": old, "candidate": new}, indent=2), flush=True)
    verify(old, False)
    verify(new, True)


if __name__ == "__main__":
    if "--baseline" in sys.argv:
        compare()
    else:
        unittest.main()
