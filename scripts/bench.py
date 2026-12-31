#!/usr/bin/env python3
"""Bounded, local-only colocation benchmark for the GatePine binary (Python 3.9+)."""
import argparse
import collections
import contextlib
import http.client
import http.server
import json
import math
import os
from pathlib import Path
import platform
import signal
import socket
import socketserver
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor

from smoke import Admin, LOCAL, TIMEOUT, check, random_password, running_server

SITES = 100
PATHS = 10
ROOT = Path(__file__).resolve().parents[1]


class EchoServer(socketserver.ThreadingTCPServer):
    daemon_threads = True
    request_queue_size = 128


class Echo(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def log_message(self, *_):
        pass

    def do_GET(self):
        # Include the actual backend and the received query string in every reply.
        data = f"{self.server.server_address[1]}:{self.path}".encode("ascii")
        self.send_response_only(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def fixture(port, backends):
    config = {
        "listeners": [{"id": "web", "protocol": "http", "bind": LOCAL, "port": port}],
        "services": [], "routes": [], "certificates": [], "policies": [],
    }
    for site in range(SITES):
        service = f"s{site}"
        config["services"].append({
            "id": service, "protocol": "http",
            "endpoints": [{"host": LOCAL, "port": backends[site % 2], "weight": 1}],
        })
        for slot in range(PATHS):
            config["routes"].append({
                "id": f"r{site}-{slot}", "host": f"site{site}.test", "listenerId": "web",
                "pathPrefix": f"/api{slot}", "stripPrefix": True,
                "action": "proxy", "serviceId": service,
            })
    return config


def memory(pid):
    """RSS of the gateway process only. Do not infer heap allocations from it."""
    if sys.platform.startswith("linux"):
        status = Path(f"/proc/{pid}/status").read_text()
        kb = next(int(row.split()[1]) for row in status.splitlines() if row.startswith("VmRSS:"))
    else:
        kb = int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(pid)], timeout=5))
    check(kb > 0, "invalid RSS")
    return round(kb / 1024, 3)


@contextlib.contextmanager
def gateway(binary, folder):
    env = {k: v for k, v in os.environ.items() if not k.startswith("GATEPINE_")}
    env["RUST_LOG"] = "error"
    with socket.socket() as reserve:
        reserve.bind((LOCAL, 0))
        port = reserve.getsockname()[1]
    command = [str(binary), "--data-dir", folder, "--admin", f"{LOCAL}:{port}"]
    proc = subprocess.Popen(command, cwd=folder, env=env, stdout=sys.stderr)
    try:
        guest = Admin(port)
        deadline = time.monotonic() + 20
        while True:
            check(proc.poll() is None, "gateway exited during startup")
            try:
                status = guest.call("/status")
                break
            except (OSError, http.client.HTTPException):
                if time.monotonic() >= deadline:
                    raise TimeoutError("gateway startup timed out")
                time.sleep(0.05)
        check(not status["initialized"], "expected a fresh gateway")
        admin = guest.session("benchmark", random_password(), "admin", bootstrap=True)
        # Ordinary browser sessions expire during a multi-day soak.
        key = admin.call("/tokens", {"name": "local-bench", "role": "operator"})["token"]
        yield proc, Admin(port, key), status["version"]
    finally:
        if proc.poll() is None:
            proc.send_signal(signal.SIGINT)
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
                raise TimeoutError("gateway shutdown timed out")


class Workload:
    def __init__(self, admin, port, backends):
        self.admin, self.port = admin, port
        self.targets = backends
        self.revision = 0
        self.changing = False
        self.published = 0

    def publish(self):
        # A request entering during the swap may still hold the old snapshot.
        self.changing = True
        targets = self.targets[::-1]
        result = self.admin.call("/publish", {
            "config": fixture(self.port, targets),
            "reason": "Local benchmark: switch upstream pair",
            "baseRevision": self.revision,
        })
        check(result["revision"] == self.revision + 1, "unexpected publication revision")
        self.targets = targets
        self.revision = result["revision"]
        self.changing = False
        # Probe both halves separately after the CAS reports success.
        self.verify((0, 1))
        self.published += 1

    def request(self, client, n):
        site, slot = n % SITES, (n // SITES) % PATHS
        tail = f"/ping?q={n}"
        old = self.targets
        changing = self.changing
        client.request("GET", f"/api{slot}{tail}", headers={"Host": f"site{site}.test"})
        response = client.getresponse()
        body = response.read()
        check(response.status == 200, f"gateway returned HTTP {response.status}")
        choices = old if changing or self.changing or old is not self.targets else (old[site % 2],)
        check(body in (f"{p}:{tail}".encode("ascii") for p in choices),
              f"incorrect backend, path or query for site {site} /api{slot}")

    def verify(self, ids):
        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)) as conn:
            for n in ids:
                self.request(conn, n)


def percentile(hist, q):
    """Nearest rank over merged counts, returning a bucket upper bound in ms."""
    rank = math.ceil(q * sum(hist.values()))
    for us, count in sorted(hist.items()):
        rank -= count
        if rank <= 0:
            return us / 1000
    raise ValueError("no measured requests")


def worker(work, index, ready, stop):
    hist = collections.Counter()
    n = index
    with contextlib.closing(http.client.HTTPConnection(LOCAL, work.port, timeout=TIMEOUT)) as conn:
        ready.wait()
        while not stop.is_set():
            start = time.perf_counter_ns()
            try:
                work.request(conn, n)
            except Exception:
                stop.set()
                raise
            ns = time.perf_counter_ns() - start
            # Keep sample storage independent of the number of completed requests.
            step = 10 if ns < 100_000_000 else 1_000
            hist[math.ceil(ns / (step * 1000)) * step] += 1
            n += 1
    return hist


def load(work, proc, args):
    stop = threading.Event()
    ready = threading.Barrier(args.concurrency + 1, timeout=20)
    before = work.published
    peak = memory(proc.pid)
    with ThreadPoolExecutor(max_workers=args.concurrency) as pool:
        jobs = [pool.submit(worker, work, i, ready, stop) for i in range(args.concurrency)]
        ready.wait()
        start = time.monotonic()
        end = start + args.duration
        publish_at = start + args.publish_every if args.publish_every else math.inf
        sample_at = start + args.sample_every
        try:
            while not stop.is_set():
                now = time.monotonic()
                if now >= end:
                    break
                check(proc.poll() is None, "gateway exited under load")
                if now >= publish_at:
                    work.publish()
                    publish_at = time.monotonic() + args.publish_every
                if now >= sample_at:
                    peak = max(peak, memory(proc.pid))
                    sample_at = time.monotonic() + args.sample_every
                stop.wait(max(0, min(end, publish_at, sample_at) - time.monotonic()))
        finally:
            stop.set()
        histogram = collections.Counter()
        for job in jobs:
            histogram.update(job.result())
    elapsed = time.monotonic() - start
    count = sum(histogram.values())
    check(count > 0, "no measured requests")
    return {
        "durationSeconds": round(elapsed, 4), "requests": count,
        "successPerSecond": round(count / elapsed, 2),
        "p50Ms": percentile(histogram, 0.50), "p95Ms": percentile(histogram, 0.95),
        "p99Ms": percentile(histogram, 0.99), "hotPublishes": work.published - before,
        "peakSampledRssMiB": max(peak, memory(proc.pid)),
    }


def idle(proc, seconds, interval):
    deadline = time.monotonic() + seconds
    samples = [memory(proc.pid)]
    while time.monotonic() < deadline:
        time.sleep(max(0, min(deadline - time.monotonic(), interval)))
        check(proc.poll() is None, "gateway exited during idle")
        samples.append(memory(proc.pid))
    return round(statistics.median(samples), 3)


def run(args):
    binary = args.binary.resolve(strict=True)
    with contextlib.ExitStack() as stack:
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-bench-"))
        upstreams = [running_server(stack, EchoServer, Echo).server_address[1] for _ in range(2)]
        with socket.socket() as reserved:
            reserved.bind((LOCAL, 0))
            proc, admin, version = stack.enter_context(gateway(binary, folder))
            work = Workload(admin, reserved.getsockname()[1], upstreams)
        work.publish()
        work.verify(range(SITES * PATHS))
        baseline = idle(proc, args.baseline_idle, args.sample_every)
        results = []
        for n in range(1, args.cycles + 1):
            cycle = load(work, proc, args)
            time.sleep(args.drain)
            cycle["idleRssMiB"] = idle(proc, args.idle, args.sample_every)
            cycle["cycle"] = n
            results.append(cycle)
            print(json.dumps(cycle), file=sys.stderr, flush=True)
        check(admin.call("/config")["revision"] == work.revision, "revision drift")
        metrics = admin.call("/metrics")
        check(metrics["errors"] == 0, "gateway recorded errors")
        return {
            "ok": True, "version": version, "platform": platform.system(),
            "arch": platform.machine(), "python": platform.python_version(),
            "sites": SITES, "routes": SITES * PATHS, "services": SITES,
            "parameters": {k: v for k, v in vars(args).items() if k != "binary"},
            "baselineRssMiB": baseline, "cycles": results, "revision": work.revision,
            "rssDeltaMiB": round(results[-1]["idleRssMiB"] - baseline, 3),
            "gatewayRequests": metrics["requests"], "gatewayErrors": metrics["errors"],
        }


def cli():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/gatepine")
    p.add_argument("--duration", "--seconds", type=float, default=10, help="seconds per load cycle")
    p.add_argument("--cycles", type=int, default=1)
    p.add_argument("--concurrency", type=int, default=8)
    p.add_argument("--publish-every", type=float, default=2, help="seconds between swaps, 0 disables")
    p.add_argument("--sample-every", type=float, default=1, help="RSS sampling interval in seconds")
    p.add_argument("--baseline-idle", type=float, default=1, help="idle after initial route check")
    p.add_argument("--drain", type=float, default=0, help="wait after closing test clients")
    p.add_argument("--idle", type=float, default=1, help="idle window after drain, in seconds")
    args = p.parse_args()
    if not 1 <= args.concurrency <= 128 or not 1 <= args.cycles <= 1000:
        p.error("concurrency must be 1..128 and cycles must be 1..1000")
    for name in ("duration", "sample_every", "baseline_idle", "drain", "idle", "publish_every"):
        value = getattr(args, name)
        if not math.isfinite(value) or not 0 <= value <= 86400:
            p.error(f"invalid seconds for --{name.replace('_','-')}")
    if args.duration < 0.1 or args.sample_every < 0.1 or 0 < args.publish_every < 0.1:
        p.error("duration and nonzero intervals must be at least 0.1 seconds")
    try:
        result = run(args)
    except Exception as error:
        print(json.dumps({"ok": False, "error": str(error)}, ensure_ascii=False))
        return 1
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(cli())
