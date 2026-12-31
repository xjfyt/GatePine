#!/usr/bin/env python3
"""Verify a live system-resolver change inside a disposable network-none container.

Start with origin.test mapped to 127.0.0.1. When switch-to-b appears in the
supplied directory, the operator changes the container's disposable mapping
to 127.0.0.2. This script never edits host mappings. See docs/04-modules/03-dns.md.
"""
import argparse
import contextlib
import http.client
import http.server
import json
from pathlib import Path
import socket
import sys
import tempfile
import time

from smoke import (HOST, LOCAL, ROOT, TIMEOUT, HttpOrigin, check, fixture_ports,
                   gateway, random_password, running_server)


NAME = "origin.test"
SECOND = "127.0.0.2"
TAIL = b"data: A-done\n\n"


def event(n):
    return f"data: A-{n:04d}\n\n".encode()


class Origin(HttpOrigin):
    def do_GET(self):
        label = "A" if self.server.server_address[0] == LOCAL else "B"
        if self.path == "/events" and label == "A":
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            for n in range(120):
                frame = event(n)
                self.wfile.write(b"%x\r\n" % len(frame) + frame + b"\r\n")
                if self.server.release.wait(.5):
                    self.wfile.write(b"%x\r\n" % len(TAIL) + TAIL + b"\r\n0\r\n\r\n")
                    return
            self.close_connection = True
            return
        # The remote port proves repeated requests used the same upstream socket.
        body = f"{label} {self.client_address[1]} {self.path}".encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def addresses():
    try:
        return {row[4][0] for row in socket.getaddrinfo(NAME, 80, type=socket.SOCK_STREAM)}
    except socket.gaierror:
        return set()


def probe(conn, n):
    path = f"/ping/{n}"
    conn.request("GET", path, headers={"Host": HOST})
    with conn.getresponse() as response:
        check(response.status == 200, f"probe {n} returned {response.status}")
        label, port, echoed = response.read(128).decode().split()
        check(echoed == path and label in ("A", "B"), f"wrong origin response at probe {n}")
        return label, int(port)


def exercise(stack, admin, primary, web, marker):
    def connect(port):
        return stack.enter_context(contextlib.closing(
            http.client.HTTPConnection(LOCAL, port, timeout=TIMEOUT)))

    start = time.monotonic()
    stream = connect(web)
    stream.request("GET", "/events", headers={"Host": HOST})
    events = stack.enter_context(stream.getresponse())
    stack.callback(primary.release.set)
    check(events.status == 200 and events.read(len(event(0))) == event(0), "missing initial A event")
    clients = [connect(web), connect(web)]
    old = [probe(c, -1) for c in clients]
    check(all(label == "A" for label, _ in old), "expected both clients on A")
    check(len(set(old)) == 2 and [probe(c, 0) for c in clients] == old,
          "expected two distinct reusable A connections before the switch")
    before = admin.call("/metrics")["upstreamPools"]
    check(before["reactors"] == 2, "two active workers required")
    marker.touch(exist_ok=False)
    print(f"Ready for {NAME} -> {SECOND}", file=sys.stderr, flush=True)

    seen = [None, None]
    new = [None, None]
    observed = None
    n = 0
    consecutive = 0
    while consecutive < 6:
        n += 1
        check(events.read(len(event(n))) == event(n), f"old A stream interrupted at event {n}")
        if observed is None and addresses() == {SECOND}:
            observed = time.monotonic() - start
        check((observed if observed is not None else time.monotonic() - start) <= 20,
              "system resolver never switched to B within 20 s")
        for i, conn in enumerate(clients):
            peer = probe(conn, n)
            if peer[0] == "A":
                check(new[i] is None, f"worker {i} reverted to A")
                check(peer == old[i], f"worker {i} did not keep its A connection hot")
                check(time.monotonic() - start <= 35, f"worker {i} stayed on A beyond 35 s")
            elif new[i] is None:
                seen[i] = time.monotonic() - start
                check(observed is not None and seen[i] <= 35, f"unexpected B switch at {seen[i]:.3f} s")
                new[i] = peer
            else:
                check(peer == new[i], f"worker {i} did not reuse its B connection")
        consecutive = consecutive + 1 if all(new) else 0

    check(probe(connect(primary.server_address[1]), n)[0] == "A", "old origin is no longer reachable")
    primary.release.set()
    tail = events.read()
    while tail.startswith(event(n + 1)):
        n += 1
        tail = tail[len(event(n)):]
    check(tail == TAIL, "expected a complete SSE tail from A")
    after = admin.call("/metrics")["upstreamPools"]
    check(all(before[k] == after[k] for k in ("reactors", "registered", "created", "evicted")),
          "DNS switch unexpectedly changed pool registry counters")
    check(addresses() == {SECOND}, "system resolver no longer points to B")
    return {"status": "passed", "workers": 2, "oldStreamEvents": n + 2,
            "resolverObservedSeconds": round(observed, 3),
            "firstBSeconds": [round(elapsed, 3) for elapsed in seen],
            "stableBChecksPerWorker": consecutive, "oldOriginStillOnline": True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/gatepine")
    parser.add_argument("--switch-dir", type=Path, required=True, help="fresh, empty marker directory")
    args = parser.parse_args()
    if not sys.platform.startswith("linux") or {name for _, name in socket.if_nameindex()} != {"lo"}:
        parser.error("run in an isolated Linux container with --network none")
    if not args.switch_dir.is_dir() or any(args.switch_dir.iterdir()):
        parser.error("--switch-dir must be an empty directory")
    if not args.binary.is_file():
        parser.error("--binary must point to a built Linux GatePine executable")
    check(addresses() == {LOCAL}, f"initial system resolution must be {NAME} -> {LOCAL}")
    with contextlib.ExitStack() as stack:
        primary = running_server(stack, http.server.ThreadingHTTPServer, Origin)
        port = primary.server_address[1]
        running_server(stack, lambda _, handler: http.server.ThreadingHTTPServer((SECOND, port), handler), Origin)
        ports = fixture_ports()
        data = stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-dns-"))
        guest = stack.enter_context(gateway(args.binary, data, ports["admin"], False,
                                            extra_env={"TOKIO_WORKER_THREADS": "2", "RUST_LOG": "error"}))
        admin = guest.session("dnscheck", random_password(), "admin", bootstrap=True)
        config = {
            "listeners": [{"id": "web", "bind": LOCAL, "port": ports["web"], "protocol": "http"}],
            "services": [{"id": "backend", "protocol": "http",
                          "endpoints": [{"host": NAME, "port": port}]}],
            "routes": [{"id": "site", "listenerId": "web", "host": HOST,
                        "pathPrefix": "/", "action": "proxy", "serviceId": "backend"}],
        }
        admin.call("/publish", {"baseRevision": 0, "config": config, "reason": "Isolated DNS switch"})
        report = exercise(stack, admin, primary, ports["web"], args.switch_dir / "switch-to-b")
    print(json.dumps(report))


if __name__ == "__main__":
    main()
