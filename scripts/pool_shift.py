#!/usr/bin/env python3
"""Exercise HTTP/1 pool turnover on isolated loopback targets (Python 3.9+)."""
import argparse
import asyncio
import contextlib
from collections import Counter
from concurrent.futures import ThreadPoolExecutor, wait
import hashlib
import http.client
import json
import os
from pathlib import Path
import platform
import signal
import socket
import sys
import tempfile
import threading
import time

if __package__:
    from . import bench
    from .smoke import LOCAL, TIMEOUT, check
else:
    import bench
    from smoke import LOCAL, TIMEOUT, check

SECOND = 1_000_000_000
LATE = SECOND // 10


def parse(argv=None):
    p = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    p.add_argument("--binary", type=Path, default=bench.ROOT / "target/release/gatepine")
    p.add_argument("--workers", type=int, default=2, help="gateway workers (1..16)")
    p.add_argument("--origins", type=int, help="even number of destinations (2..100, default 64)")
    p.add_argument("--rate", type=int, help="total planned arrivals per second (100..2000, default 600)")
    p.add_argument("--burst", type=int, help="instead hold N simultaneous requests at one origin")
    p.add_argument("--pool-keys", type=int)
    p.add_argument("--pool-idle", type=int)
    p.add_argument("--stop-rss-mib", type=int, default=256)
    p.add_argument("--quick", action="store_true", help="rehearsal only, skip idle expiry checks")
    args = p.parse_args(argv)
    if args.burst is not None:
        if args.origins is not None or args.rate is not None:
            p.error("--burst cannot be combined with --rate or --origins")
        args.origins = 1
        if not args.workers <= args.burst <= 576 or (args.pool_keys or 1024) < args.workers:
            p.error("--burst needs workers..576 requests and at least one pool key per worker")
    else:
        args.origins = 64 if args.origins is None else args.origins
        args.rate = 600 if args.rate is None else args.rate
        if not 2 <= args.origins <= bench.SITES or args.origins % 2:
            p.error("--origins must be an even number in 2..100")
        if not 100 <= args.rate <= 2000:
            p.error("--rate must be 100..2000")
    for name, limit in (("workers", 16), ("pool_keys", 1024), ("pool_idle", 256),
                        ("stop_rss_mib", 1048576)):
        value = getattr(args, name)
        if value is not None and not 1 <= value <= limit:
            p.error(f"--{name.replace('_', '-')} must be 1..{limit}")
    args.window = 1 if args.quick else 40
    args.profile = "pool-shift"
    args.sample_fds = sys.platform.startswith("linux")
    return args


class Group(bench.Origins):
    """One event loop per destination set. Count sockets independently of pool keys."""

    def __init__(self, burst=None):
        super().__init__()
        self.lock = threading.Lock()
        self.burst = burst
        self.ready = None
        self.accepted = self.closed = self.peak = self.last_close = 0

    async def echo(self, reader, writer):
        with self.lock:
            self.accepted += 1
            opened = self.accepted - self.closed
            self.peak = max(self.peak, opened)
        try:
            if self.burst:
                if self.ready is None:
                    self.ready = asyncio.Event()
                if opened == self.burst:
                    self.ready.set()
                await asyncio.wait_for(self.ready.wait(), TIMEOUT)
            await super().echo(reader, writer)
        except asyncio.TimeoutError:
            return
        finally:
            # Cancellation can arrive before the base echo handler owns this connection.
            writer.close()
            with self.lock:
                self.closed += 1
                self.last_close = time.perf_counter_ns()

    def counts(self):
        with self.lock:
            return {"accepted": self.accepted, "closed": self.closed,
                    "open": self.accepted - self.closed, "peakOpen": self.peak}

    def closed_after(self, since):
        with self.lock:
            if self.accepted and self.closed == self.accepted:
                return round(max(self.last_close - since, 0) / SECOND, 4)
            return None


def distribution(samples):
    return {f"p{q}": bench.percentile(samples, q / 100) if samples else None for q in (50, 95, 99)}


def observe(samples, ns):
    # Ceil to microseconds. Use millisecond buckets for long outliers.
    unit = 1 if ns < LATE else 1000
    samples[(ns + 1000 * unit - 1) // (1000 * unit) * unit] += 1


def site_for(group, width, client, turn):
    return (width if group == "B" else 0) + (client + turn) % width


def transfer(work, conn, client, group, start, serial, planned, stop, args):
    observed = set()
    hist = [Counter(), Counter(), Counter()]
    original = conn.sock
    for slot in range(client, planned, args.workers):
        site = site_for(group, args.origins // 2, client, slot // args.workers)
        due = start + slot * SECOND // args.rate
        if stop.wait(max(0, (due - time.perf_counter_ns()) / SECOND)):
            break
        dispatched = time.perf_counter_ns()
        if dispatched - due > LATE:
            continue
        req = (serial + slot) * bench.SITES + site
        port = work.request(conn, req)
        done = time.perf_counter_ns()
        check(conn.sock is original, "downstream connection changed during rotation")
        check(port == work.targets[site], "wrong destination")
        observed.add(port)
        for counter, elapsed in zip(hist, (done - due, dispatched - due, done - dispatched)):
            observe(counter, elapsed)
    return hist, observed


def combine(results, planned):
    totals = [Counter(), Counter(), Counter()]
    hits = []
    for hist, observed in results:
        hits.append(observed)
        for dst, src in zip(totals, hist):
            dst.update(src)
    n = sum(totals[0].values())
    return {"planned": planned, "completed": n, "missed": planned - n,
            "originsHit": len(set().union(*hits)), "minOriginsPerClient": min(map(len, hits)),
            "endToEndMs": distribution(totals[0]), "dispatchLagMs": distribution(totals[1]),
            "requestMs": distribution(totals[2])}


def limits(args, pools):
    check(pools is not None, "binary does not expose upstreamPools")
    check(pools["capacity"] == (args.pool_keys or 256)
          and pools["idleLimit"] == (args.pool_idle or 32)
          and pools["reserveCapacity"] == (0 if args.pool_idle else 256),
          "configured pool limits not applied")
    check(pools["reactors"] <= args.workers and
          pools["registered"] <= args.workers * args.origins, "unexpected reactor or pool count")


def burst_expected(args):
    base = min(args.burst, args.workers * (args.pool_idle or 32))
    borrowed = 0 if args.pool_idle else min(256, args.workers * 32, args.burst - base)
    return base + borrowed, borrowed


async def burst_client(port, expected, index):
    reader, writer = await asyncio.open_connection(LOCAL, port)
    try:
        tail = f"/ping?q={index}"
        writer.write((f"GET /api0{tail} HTTP/1.1\r\nHost: site0.test\r\n"
                      "Connection: close\r\n\r\n").encode("ascii"))
        await writer.drain()
        head = await reader.readuntil(b"\r\n\r\n")
        body = await reader.read()
        check(head.startswith(b"HTTP/1.1 200 ") and body == f"{expected}:{tail}".encode("ascii"),
              "incorrect burst reply")
    finally:
        writer.close()
        await writer.wait_closed()


async def burst_load(work, proc, monitor):
    pending = {asyncio.create_task(burst_client(work.port, work.targets[0], i))
               for i in range(monitor.args.burst)}
    deadline = time.monotonic() + TIMEOUT + 3
    try:
        while pending:
            monitor.sample(proc, "burst")
            check(time.monotonic() < deadline, "timed out waiting for burst responses")
            done, pending = await asyncio.wait(pending, timeout=.5, return_when=asyncio.FIRST_EXCEPTION)
            if done:
                await asyncio.gather(*done)
    finally:
        for task in pending:
            task.cancel()
        await asyncio.gather(*pending, return_exceptions=True)


class Trial:
    def __init__(self, monitor, report, work, proc, origins):
        self.monitor, self.report = monitor, report
        self.args, self.proc = monitor.args, proc
        self.work, self.origins = work, origins
        self.serial = 0

    def snapshot(self, name):
        pools = bench.pool_stats(self.work.admin)
        limits(self.args, pools)
        rss = self.monitor.sample(self.proc, name)
        return {"rssMiB": rss, "openFds": self.monitor.last_fds, "pools": pools,
                "origins": {k: g.counts() for k, g in self.origins.items()}}

    def phase(self, pool, clients, group, first, before):
        args = self.args
        planned = args.origins // 2 * args.workers if first else args.window * args.rate
        name = group + ("-first" if first else "-steady")
        stop = threading.Event()
        start = time.perf_counter_ns() + 30_000_000
        jobs = [pool.submit(transfer, self.work, conn, i, group, start, self.serial,
                            planned, stop, args) for i, conn in enumerate(clients)]
        try:
            pending = set(jobs)
            while pending:
                self.monitor.check()
                done, pending = wait(pending, timeout=1)
                for job in done:
                    job.result()
                if pending:
                    self.monitor.sample(self.proc, name)
        finally:
            stop.set()
        summary = combine([job.result() for job in jobs], planned)
        self.serial += planned
        elapsed = (time.perf_counter_ns() - start) / SECOND
        after = self.snapshot(name)
        delta = {key: row["accepted"] - before["origins"][key]["accepted"]
                 for key, row in after["origins"].items()}
        added = delta[group]
        summary.update(group=group, phase="first" if first else "steady",
                       durationSeconds=round(elapsed, 4), connectionsAdded=added,
                       reusedRequests=summary["completed"] - added,
                       keysCreated=after["pools"]["created"] - before["pools"]["created"],
                       keysEvicted=after["pools"]["evicted"] - before["pools"]["evicted"],
                       after=after)
        self.report["phases"].append(summary)
        check(all(n == 0 for key, n in delta.items() if key != group), "new cold-group connection")
        check(0 <= added <= summary["completed"], "unexpected origin connection count")
        if summary["missed"]:
            self.report["flags"].append(f"{name}: missed arrivals")
        if first and summary["minOriginsPerClient"] != args.origins // 2:
            self.report["flags"].append(f"{name}: incomplete target coverage")
        if (summary["dispatchLagMs"]["p99"] or 0) > 1:
            self.report["warnings"].append(f"{name}: client scheduling p99 over 1 ms")
        return start, after

    def shift(self, before):
        with contextlib.ExitStack() as stack:
            clients = []
            for _ in range(self.args.workers):
                conn = stack.enter_context(contextlib.closing(
                    http.client.HTTPConnection(LOCAL, self.work.port, timeout=TIMEOUT)))
                conn.connect()
                clients.append(conn)
            pool = stack.enter_context(ThreadPoolExecutor(max_workers=len(clients)))
            previous = None
            for n, group in enumerate("ABA", 1):
                self.monitor.cycle = n
                start, before = self.phase(pool, clients, group, True, before)
                _, before = self.phase(pool, clients, group, False, before)
                if previous:
                    lag = self.origins[previous].closed_after(start)
                    self.report["phases"][-1]["previousGroupClosedSeconds"] = lag
                    if lag is None and not self.args.quick:
                        self.report["flags"].append(f"{previous} still open after shift to {group}")
                previous = group

    def burst(self):
        asyncio.run(burst_load(self.work, self.proc, self.monitor))
        expected, borrowed = burst_expected(self.args)
        deadline = time.monotonic() + 2
        while self.origins["A"].counts()["open"] > expected and time.monotonic() < deadline:
            self.monitor.wait(time.monotonic() + .02)
        after = self.snapshot("released")
        counts = after["origins"]["A"]
        self.report["burst"] = {"after": after, "expectedIdle": expected, "expectedBorrowed": borrowed}
        check(counts["accepted"] == counts["peakOpen"] == self.args.burst,
              "did not observe full burst at origin")
        check(after["pools"]["registered"] == after["pools"]["reactors"] == self.args.workers,
              "burst did not touch all expected pools")
        check(counts["open"] == expected and after["pools"]["reserveInUse"] == borrowed,
              "unexpected idle or reserve occupancy")

    def run(self):
        self.work.admin.call("/publish", {
            "config": bench.fixture(self.work.port, self.work.targets),
            "reason": "Isolated pool turnover", "baseRevision": 0,
        })
        before = self.report["baseline"] = self.snapshot("baseline")
        check(before["pools"]["created"] == 0, "nonempty pool baseline")
        if self.args.burst:
            self.burst()
        else:
            self.shift(before)
        bench.idle(self.proc, self.args.window, 1, self.monitor, "idle")
        idle = self.report["idle"] = self.snapshot("idle")
        metrics = self.work.admin.call("/metrics")
        self.report["gatewayRequests"] = metrics["requests"]
        self.report["gatewayErrors"] = metrics["errors"]
        count = self.args.burst or sum(p["completed"] for p in self.report["phases"])
        check(metrics["revision"] == 1 and metrics["requests"] == count and metrics["errors"] == 0,
              "incorrect gateway version or request totals")
        check(metrics["active"] == 0 and metrics["connections"]["active"] == 0, "clients still active")
        if not self.args.quick:
            if any(row["open"] for row in idle["origins"].values()) or idle["pools"]["reserveInUse"]:
                self.report["flags"].append("origin connections or borrowed slots still in use")
            if self.args.sample_fds and idle["openFds"] > before["openFds"] + 2:
                self.report["flags"].append("idle descriptor count above baseline + 2")


def run(args, monitor, report):
    binary = args.binary.resolve(strict=True)
    digest = hashlib.sha256()
    with binary.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    report["binarySha256"] = digest.hexdigest()
    with contextlib.ExitStack() as stack:
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gp-shift-"))
        groups = {"A": Group(args.burst)}
        if not args.burst:
            groups["B"] = Group()
        ports = []
        for group in groups.values():
            ports.extend(stack.enter_context(group.start(args.origins // len(groups))))
        check(len(set(ports)) == args.origins, "duplicate loopback port")
        with socket.socket() as reserve:
            reserve.bind((LOCAL, 0))
            previous = os.environ.get("TOKIO_WORKER_THREADS")
            try:
                os.environ["TOKIO_WORKER_THREADS"] = str(args.workers)
                proc, admin, version = stack.enter_context(bench.gateway(binary, folder, monitor))
            finally:
                if previous is None:
                    os.environ.pop("TOKIO_WORKER_THREADS", None)
                else:
                    os.environ["TOKIO_WORKER_THREADS"] = previous
            work = bench.Workload(admin, reserve.getsockname()[1], ports)
        report["version"] = version
        Trial(monitor, report, work, proc, groups).run()


def cli():
    args = parse()
    monitor = bench.Monitor(args)
    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, monitor.interrupt)
    result = {"ok": False, "assessment": "failed", "platform": platform.system(),
              "arch": platform.machine(), "python": platform.python_version(),
              "parameters": {k: v for k, v in vars(args).items() if k != "binary"},
              "phases": [], "flags": [], "warnings": []}
    try:
        run(args, monitor, result)
        monitor.check()
        if not result["flags"]:
            result.update(ok=True, assessment="rehearsal" if args.quick else "completed")
    except Exception as error:
        result["error"] = str(error)
    result["sampling"] = monitor.summary()
    print(json.dumps(result, ensure_ascii=False, indent=2))
    if monitor.signal:
        return 128 + monitor.signal
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(cli())
