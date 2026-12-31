#!/usr/bin/env python3
"""Exercise resolver changes and stale expiry in a disposable glibc container.

Run on the Docker host. Only this run's temporary mappings are written, mounted
read-only in the guest. See docs/04-modules/03-dns.md for the timing contract.
"""
import argparse
import contextlib
import hashlib
import http.client
import http.server
import itertools
import json
from pathlib import Path
import platform
import signal
import socket
import subprocess
import sys
import tempfile
import time

from smoke import (HOST, LOCAL, ROOT, TIMEOUT, HttpOrigin, check, fixture_ports,
                   gateway, random_password, running_server)


B = "127.0.0.2"
NSS = "hosts: files\n"
ROUTES = ("multi", "grace", "cold")
STATES = {
    "initial": ((LOCAL,), (LOCAL,), ()),
    "expand": ((LOCAL, B), (), (B,)),
    "remove": ((B,), (), (B,)),
    "recover": ((B,), (LOCAL,), (B,)),
}
SWITCH = "gatepine-dns-switch "
END = b"data: A-end\n\n"


def write_fixture(path, stage):
    # Keep the original inode visible through the read-only file bind.
    lines = [f"{LOCAL} localhost\n"]
    for route, addresses in zip(ROUTES, STATES[stage]):
        lines.extend(f"{ip} {route}.test\n" for ip in addresses)
    path.write_text("".join(lines))


def run_container(binary, image):
    check(binary.is_file(), "--binary must point to a built Linux GatePine executable")
    workspace = ROOT / "work"
    workspace.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="dns-continuity.", dir=workspace) as tmp:
        hosts, nss = Path(tmp) / "hosts", Path(tmp) / "nsswitch.conf"
        write_fixture(hosts, "initial")
        nss.write_text(NSS)
        hosts.chmod(0o644)
        nss.chmod(0o644)
        command = [
            "docker", "run", "--rm", "--init", "--interactive", "--pull=never",
            "--network=none", "--read-only", "--user=10001:10001", "--cap-drop=ALL",
            "--security-opt=no-new-privileges", "--memory=512m", "--cpus=1", "--pids-limit=128",
            "--tmpfs=/tmp:rw,nosuid,nodev,size=64m",
        ]
        for source, dest in ((hosts, "/etc/hosts"), (nss, "/etc/nsswitch.conf"),
                             (Path(__file__).resolve().parent, "/scripts"),
                             (binary.resolve(), "/gatepine")):
            command.extend(["--mount", f"type=bind,src={source},dst={dest},readonly"])
        command.extend([image, "python3", "-B", "-u", "/scripts/dns-continuity.py", "--guest"])
        stages = list(STATES)[1:]
        report = None
        with subprocess.Popen(command, text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
            for line in proc.stdout:
                if line.startswith(SWITCH):
                    stage = line[len(SWITCH):].strip()
                    check(stages and stages.pop(0) == stage, "unexpected mapping request")
                    write_fixture(hosts, stage)
                    print(stage, file=proc.stdin, flush=True)
                elif line.startswith("gatepine-dns-result "):
                    report = json.loads(line.split(" ", 1)[1])
                else:
                    print(line, end="", file=sys.stderr)
            check(proc.wait() == 0 and not stages and report and report["status"] == "passed",
                  "incomplete DNS verification")
        print(json.dumps(report))


def addresses(route):
    try:
        rows = socket.getaddrinfo(f"{route}.test", 80, type=socket.SOCK_STREAM)
        return {row[4][0] for row in rows}
    except socket.gaierror:
        return set()


def switch(stage):
    if stage != "initial":
        print(SWITCH + stage, flush=True)
        check(input() == stage, "missing host acknowledgement")
    deadline = time.monotonic() + 1
    while True:
        actual = tuple(addresses(route) for route in ROUTES)
        if actual == tuple(map(set, STATES[stage])):
            return
        check(time.monotonic() < deadline, f"{stage} not visible to system resolver")
        time.sleep(.02)


def event(n):
    return f"data: A-{n}\n\n".encode()


class Origin(HttpOrigin):
    ids = itertools.count()
    hits = 0

    def setup(self):
        super().setup()
        label = "A" if self.server.server_address[0] == LOCAL else "B"
        self.peer = f"{label}-{next(self.ids)}"

    def do_GET(self):
        # Requests are issued one at a time. The existing SSE only emits data.
        Origin.hits += 1
        self.send_response(200)
        if self.path == "/multi/events" and self.peer.startswith("A-"):
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            for number in range(360):
                part = event(number)
                self.wfile.write(b"%x\r\n" % len(part) + part + b"\r\n")
                if self.server.release.wait(.5):
                    self.wfile.write(b"%x\r\n" % len(END) + END + b"\r\n0\r\n\r\n")
                    return
            self.close_connection = True
            return
        data = f"{self.peer} {self.path}".encode()
        self.send_header("Content-Length", str(len(data)))
        if self.path == "/multi/close":
            self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(data)


def probe(conn, route, *, close=False, failure=False):
    path = f"/{route}/" + ("close" if close else "ping")
    before, sock = Origin.hits, conn.sock
    conn.request("GET", path, headers={"Host": HOST})
    with conn.getresponse() as reply:
        body = reply.read(1024)
        check(conn.sock is not None and (sock is None or sock is conn.sock),
              f"{path} lost the downstream connection")
        if failure:
            check(reply.status == 502 and before == Origin.hits,
                  f"{path} expected local rejection, got {reply.status}")
            return
        check(reply.status == 200, f"{path} returned {reply.status}")
        peer, echoed = body.decode().split()
        check(echoed == path and peer.startswith(("A-", "B-")), f"{path} response mismatch")
        return peer


def exercise(stack, admin, web, primary):
    def connect(port=web):
        return stack.enter_context(contextlib.closing(
            http.client.HTTPConnection(LOCAL, port, timeout=TIMEOUT)))

    def elapsed():
        return time.monotonic() - start

    def pair(route, **opts):
        peers = [probe(c, route, **opts) for c in clients]
        check(len(set(peers)) == 2, f"{route} needs two distinct worker connections")
        return peers

    def rejected(conn, route):
        probe(conn, route, failure=True)
        row = admin.call("/metrics")["logs"][0]
        check(row["route"] == route and row["status"] == 502 and row["reason"] == "upstream_error",
              f"{route} missing upstream_error log")
        return round(elapsed(), 3)

    start = time.monotonic()
    stream = connect()
    stream.request("GET", "/multi/events", headers={"Host": HOST})
    events = stack.enter_context(stream.getresponse())
    stack.callback(primary.release.set)
    check(events.status == 200 and events.read(len(event(0))) == event(0), "missing initial event")
    clients = [connect(), connect()]
    multi, grace = pair("multi"), pair("grace")
    check(all(p.startswith("A-") for p in multi + grace), "expected initial A connections")
    check(elapsed() <= 1, "initial scheduling delay too large for the timing check")
    cold_start = rejected(clients[0], "cold")
    switch("expand")
    check(elapsed() < 1.8, "fixture switched too late to verify the retry delay")
    rejected(clients[0], "cold")

    n = 0
    first_b = [None, None]

    def until(seconds, *, shrinking=False, check_grace=True):
        nonlocal n
        while elapsed() < seconds:
            n += 1
            check(events.read(len(event(n))) == event(n), f"SSE interrupted at {n}")
            for i, peer in enumerate(pair("multi")):
                if peer != multi[i]:
                    check(shrinking and first_b[i] is None and 60 <= elapsed() <= 66,
                          f"worker {i} unexpectedly changed its multi connection at {elapsed():.3f} s")
                    check(peer.startswith("B-"), f"worker {i} did not move to B")
                    first_b[i], multi[i] = round(elapsed(), 3), peer
            if check_grace:
                check(pair("grace") == grace, f"grace connection changed at {elapsed():.3f} s")

    until(cold_start + 2.3)
    check(probe(clients[0], "cold").startswith("B-"), "cold lookup did not recover")
    cold_recovery = round(elapsed(), 3)
    check(cold_recovery <= 5, "cold recovery outside the sampling window")
    before = admin.call("/metrics")["upstreamPools"]
    check(before["reactors"] == 2 and before["registered"] == 5, "expected five pools on two workers")

    # Expansion keeps the original two hot connections. Explicitly retire both
    # on the upstream side to observe one complete turn of the new address list.
    until(34)
    check(pair("multi", close=True) == multi, "expansion retired a valid connection")
    expanded = pair("multi")
    labels = [p[0] for p in expanded]
    check(set(labels) == {"A", "B"} and set(multi).isdisjoint(expanded), "bad two-address rotation")
    multi = expanded
    switch("remove")
    until(66, shrinking=True)
    check(all(first_b), "both workers must replace their transports after removal")
    until(118)
    last_grace = round(elapsed(), 3)
    check(last_grace < 120, "missed the final pre-expiry sample")
    until(122, check_grace=False)
    failures = [rejected(c, "grace") for c in clients]
    check(failures[-1] <= 126, "missed the post-expiry sampling window")
    check(probe(connect(primary.server_address[1]), "grace").startswith("A-"), "A no longer online")
    switch("recover")
    until(elapsed() + 2.3, check_grace=False)
    recovered = pair("grace")
    recovery = round(elapsed(), 3)
    check(recovery <= 131, "recovery outside the sampling window")
    check(all(p.startswith("A-") for p in recovered) and set(recovered).isdisjoint(grace),
          "expiry must retire old connections even after same-address recovery")
    for _ in range(6):
        check(pair("multi") == multi and pair("grace") == recovered, "recovered pool not stable")

    primary.release.set()
    tail = events.read(8192)
    while tail.startswith(event(n + 1)):
        n += 1
        tail = tail[len(event(n)):]
    check(tail == END, "missing complete A stream tail")
    after = admin.call("/metrics")["upstreamPools"]
    check(all(before[k] == after[k] for k in ("reactors", "registered", "created", "evicted")),
          "DNS refresh changed pool registry counters")
    return {"status": "passed", "workers": 2, "oldStreamEvents": n + 2, "multiAddresses": labels,
            "firstNewBSeconds": first_b, "lastGraceSuccessSeconds": last_grace,
            "graceRejectedSeconds": failures, "recoveredSeconds": recovery,
            "coldRecoverySeconds": cold_recovery, "stableChecksPerWorker": 6}


def guest():
    check(sys.platform.startswith("linux") and {n for _, n in socket.if_nameindex()} == {"lo"},
          "guest requires Linux network none")
    check(Path("/etc/nsswitch.conf").read_text() == NSS, "guest requires files-only resolution")
    signal.alarm(210)
    switch("initial")
    with contextlib.ExitStack() as stack:
        primary = running_server(stack, http.server.ThreadingHTTPServer, Origin)
        port = primary.server_address[1]
        running_server(stack, lambda _, h: http.server.ThreadingHTTPServer((B, port), h), Origin)
        ports = fixture_ports()
        data = stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-dns-"))
        app = stack.enter_context(gateway("/gatepine", data, ports["admin"], False,
                                          extra_env={"TOKIO_WORKER_THREADS": "2", "RUST_LOG": "error"}))
        admin = app.session("dnscheck", random_password(), "admin", bootstrap=True)
        config = {
            "listeners": [{"id": "web", "bind": LOCAL, "port": ports["web"], "protocol": "http"}],
            "services": [{"id": r, "protocol": "http", "endpoints": [{"host": f"{r}.test", "port": port}]}
                         for r in ROUTES],
            "routes": [{"id": r, "listenerId": "web", "host": HOST, "pathPrefix": f"/{r}",
                        "action": "proxy", "serviceId": r} for r in ROUTES],
        }
        admin.call("/publish", {"baseRevision": 0, "config": config, "reason": "DNS continuity"})
        report = exercise(stack, admin, ports["web"], primary)
        report["arch"] = platform.machine()
        digest = hashlib.sha256()
        with Path("/gatepine").open("rb") as binary:
            for block in iter(lambda: binary.read(1024 * 1024), b""):
                digest.update(block)
        report["binarySha256"] = digest.hexdigest()
    print("gatepine-dns-result " + json.dumps(report))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/gatepine")
    parser.add_argument("--image", default="python:3.12-slim-bookworm")
    parser.add_argument("--guest", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.guest:
        guest()
    else:
        run_container(args.binary, args.image)


if __name__ == "__main__":
    main()
