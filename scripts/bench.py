#!/usr/bin/env python3
"""Bounded, local-only colocation benchmark for the GatePine binary (Python 3.9+)."""
import argparse
import asyncio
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
from concurrent.futures import FIRST_COMPLETED, Future, ThreadPoolExecutor, wait

if __package__:
    from .smoke import Admin, LOCAL, TIMEOUT, check, random_password, running_server
else:
    from smoke import Admin, LOCAL, TIMEOUT, check, random_password, running_server

SITES = 100
PATHS = 10
ROOT = Path(__file__).resolve().parents[1]
DEFAULTS = dict(duration=10, cycles=1, baseline_idle=1, drain=0, idle=1, sample_every=1)
HOUR = dict(duration=2700, baseline_idle=600, drain=300, idle=600, sample_every=10)
PROFILES = {
    "quick": dict(duration=2, cycles=9, baseline_idle=1, drain=.25, idle=.75, sample_every=.25),
    "24h": dict(**HOUR, cycles=24),
    "72h": dict(**HOUR, cycles=72),
}


def open_fds(pid):
    """Count the child process's descriptors without reading their targets."""
    with os.scandir(f"/proc/{pid}/fd") as entries:
        return sum(1 for _ in entries)


class Monitor:
    """No locks or exceptions inside signal handlers, including during child creation."""

    def __init__(self, args):
        self.args = args
        self.signal = 0
        self.started = self.last = time.monotonic()
        self.wall = time.time()
        self.samples = 0
        self.cycle = 0
        self.peak = self.max_gap = 0
        self.last_fds = self.peak_fds = self.baseline_fds = None

    def interrupt(self, sig, _):
        self.signal = sig

    def check(self):
        if self.signal:
            raise InterruptedError(signal.Signals(self.signal).name)

    def wait(self, deadline, stop=None):
        while True:
            self.check()
            left = deadline - time.monotonic()
            if left <= 0:
                return
            if stop is None:
                time.sleep(min(left, 1))
            elif stop.wait(min(left, 1)):
                return

    def sample(self, proc, phase):
        self.check()
        check(proc.poll() is None, f"gateway exited during {phase}")
        rss = memory(proc.pid)
        if self.args.sample_fds:
            self.last_fds = open_fds(proc.pid)
            self.peak_fds = max(self.last_fds, self.peak_fds or 0)
            if phase == "baseline":
                self.baseline_fds = self.last_fds
        now, wall = time.monotonic(), time.time()
        if self.samples:
            # Some hosts suspend the monotonic clock while asleep.
            self.max_gap = max(self.max_gap, now - self.last, wall - self.wall)
        self.last, self.wall = now, wall
        self.samples += 1
        self.peak = max(self.peak, rss)
        if self.args.profile:
            point = {"cycle": self.cycle, "phase": phase,
                     "elapsedSeconds": round(now - self.started, 3), "rssMiB": rss}
            if self.args.sample_fds:
                point["openFds"] = self.last_fds
            print(json.dumps(point), file=sys.stderr, flush=True)
            check(rss <= self.args.stop_rss_mib, f"sampled RSS {rss} MiB exceeds stop threshold")
        return rss

    def summary(self):
        data = {"samples": self.samples, "peakSampledRssMiB": self.peak,
                "longestGapSeconds": round(self.max_gap, 3),
                "elapsedSeconds": round(time.monotonic() - self.started, 3)}
        if self.args.sample_fds:
            data.update(baselineOpenFds=self.baseline_fds, peakSampledOpenFds=self.peak_fds,
                        lastOpenFds=self.last_fds)
        return data


def assess(args, cycles, monitor):
    """Compare disjoint post-warmup windows. Never promote a rehearsal to a long soak."""
    long_run = args.profile in ("24h", "72h")
    complete = len(cycles) == args.cycles
    result = {"status": "incomplete", "flags": []}
    if len(cycles) < 9:
        return result
    start = statistics.median(c["idleRssMiB"] for c in cycles[3:6])
    end = statistics.median(c["idleRssMiB"] for c in cycles[-3:])
    growth = round(end - start, 3)
    result.update(firstWindowMiB=start, lastWindowMiB=end, growthMiB=growth)
    flags = result["flags"]
    if growth > args.max_growth_mib:
        flags.append("idle_growth")
    if any(c["idleRssMiB"] > args.max_idle_mib for c in cycles[3:]):
        flags.append("idle_limit")
    if any(args.publish_every and not c["hotPublishes"] for c in cycles):
        flags.append("missing_publish")
    if long_run:
        # Median pairwise slope resists isolated outliers. At most 69 points.
        points = cycles[3:]
        slopes = [(b["idleRssMiB"] - a["idleRssMiB"]) * 3600 /
                  (b["elapsedSeconds"] - a["elapsedSeconds"])
                  for i, a in enumerate(points) for b in points[i + 1:]]
        result["medianSlopeMiBPerHour"] = round(statistics.median(slopes), 4)
        if monitor.max_gap > 60:
            flags.append("sampling_gap")
        if any(c["successPerSecond"] < .8 * args.rate for c in cycles):
            flags.append("low_traffic")
        expected = (math.ceil(args.duration / args.publish_every) - 1) if args.publish_every else 0
        if any(c["hotPublishes"] < .9 * expected for c in cycles):
            flags.append("low_publish_count")
    if complete:
        result["status"] = "review" if flags else ("within_limits" if long_run else "rehearsal")
    return result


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


class Origins:
    """Multiplex loopback GET responders without a thread per pooled connection."""

    def __init__(self):
        self.connections = 0

    async def echo(self, reader, writer):
        self.connections += 1
        port = writer.get_extra_info("sockname")[1]
        try:
            while True:
                headers = await reader.readuntil(b"\r\n\r\n")
                request = headers.partition(b"\r\n")[0].split()
                if len(request) != 3 or request[0] != b"GET":
                    return
                data = b"%d:%s" % (port, request[1])
                writer.write(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n%s" % (len(data), data))
                await writer.drain()
        except (ConnectionError, asyncio.IncompleteReadError, asyncio.LimitOverrunError):
            pass
        finally:
            writer.close()

    async def serve(self, count, ready):
        async with contextlib.AsyncExitStack() as stack:
            ports = []
            for _ in range(count):
                server = await asyncio.start_server(self.echo, LOCAL, 0, backlog=128)
                await stack.enter_async_context(server)
                ports.append(server.sockets[0].getsockname()[1])
            stop = asyncio.Event()
            ready.set_result((ports, asyncio.get_running_loop(), stop))
            await stop.wait()

    @contextlib.contextmanager
    def start(self, count):
        ready = Future()
        with ThreadPoolExecutor(max_workers=1) as pool:
            server = pool.submit(asyncio.run, self.serve(count, ready))
            # Surface startup failures even if the event loop itself cannot open.
            done, _ = wait((ready, server), return_when=FIRST_COMPLETED)
            if server in done:
                server.result()
            ports, loop, stop = ready.result()
            try:
                yield ports
            finally:
                loop.call_soon_threadsafe(stop.set)
                server.result()


def fixture(port, backends):
    config = {
        "listeners": [{"id": "web", "protocol": "http", "bind": LOCAL, "port": port}],
        "services": [], "routes": [], "certificates": [], "policies": [],
    }
    for site in range(SITES):
        service = f"s{site}"
        config["services"].append({
            "id": service, "protocol": "http",
            "endpoints": [{"host": LOCAL, "port": backends[site % len(backends)], "weight": 1}],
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
def gateway(binary, folder, monitor):
    env = {k: v for k, v in os.environ.items() if not k.startswith("GATEPINE_")}
    env["RUST_LOG"] = "error"
    if monitor.args.pool_keys is not None:
        env["GATEPINE_POOL_KEYS"] = str(monitor.args.pool_keys)
    if monitor.args.pool_idle is not None:
        env["GATEPINE_POOL_IDLE"] = str(monitor.args.pool_idle)
    with socket.socket() as reserve:
        reserve.bind((LOCAL, 0))
        port = reserve.getsockname()[1]
    command = [str(binary), "--data-dir", folder, "--admin", f"{LOCAL}:{port}"]
    # Ctrl+C is handled by the runner, which drains workers before it stops the gateway.
    proc = subprocess.Popen(command, cwd=folder, env=env, stdout=sys.stderr, start_new_session=True)
    try:
        guest = Admin(port)
        deadline = time.monotonic() + 20
        while True:
            monitor.check()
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
        key = admin.call("/tokens", {"name": "local-bench", "role": "operator",
                                     "scopes": ["metrics:read", "config:read", "config:write"]})["token"]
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
    def __init__(self, admin, port, backends, origins=None):
        self.admin, self.port = admin, port
        self.targets = backends
        self.origins = origins
        self.revision = 0
        self.changing = False
        self.published = 0

    def publish(self):
        # A request entering during the swap may still hold the old snapshot.
        self.changing = True
        targets = self.targets[::-1]
        result = self.admin.call("/publish", {
            "config": fixture(self.port, targets),
            "reason": "Local benchmark: reverse upstream order",
            "baseRevision": self.revision,
        })
        check(result["revision"] == self.revision + 1, "unexpected publication revision")
        self.targets = targets
        self.revision = result["revision"]
        self.changing = False
        # Probe one site per target after the CAS reports success.
        self.verify(range(len(targets)))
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
        index = site % len(old)
        if body == f"{old[index]}:{tail}".encode("ascii"):
            return old[index]
        # A publication can only reverse the order, even across multiple swaps.
        other = old[-1 - index]
        check((changing or self.changing or old is not self.targets)
              and body == f"{other}:{tail}".encode("ascii"),
              f"incorrect backend, path or query for site {site} /api{slot}")
        return other

    def verify(self, ids, monitor=None):
        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)) as conn:
            for n in ids:
                if monitor is not None:
                    monitor.check()
                self.request(conn, n)


def percentile(hist, q):
    """Nearest rank over merged counts, returning a bucket upper bound in ms."""
    rank = math.ceil(q * sum(hist.values()))
    for us, count in sorted(hist.items()):
        rank -= count
        if rank <= 0:
            return us / 1000
    raise ValueError("no measured requests")


def worker(work, index, ready, stop, args):
    hist = collections.Counter()
    observed = set()
    n = index
    period = args.concurrency / args.rate if args.rate else 0
    # A stride sharing factors with SITES leaves each paced client on a subset
    # of the destinations. In capacity mode rotate every single connection.
    step_sites = args.concurrency if period and not args.origins else 1
    with contextlib.closing(http.client.HTTPConnection(LOCAL, work.port, timeout=TIMEOUT)) as conn:
        ready.wait()
        if period:
            stop.wait(index / args.rate)
        while not stop.is_set():
            start = time.perf_counter_ns()
            try:
                origin = work.request(conn, n)
            except Exception:
                stop.set()
                raise
            ns = time.perf_counter_ns() - start
            # Keep sample storage independent of the number of completed requests.
            step = 10 if ns < 100_000_000 else 1_000
            hist[math.ceil(ns / (step * 1000)) * step] += 1
            if args.origins:
                observed.add(origin)
            n += step_sites
            # Pace by actual starts. Falling behind never queues catch-up bursts.
            if period:
                stop.wait(max(0, period - ns / 1e9))
    return hist, observed


def load(work, proc, args, monitor):
    stop = threading.Event()
    ready = threading.Barrier(args.concurrency + 1, timeout=20)
    before = work.published
    if work.origins:
        connections = work.origins.connections
    peak = monitor.sample(proc, "load")
    with ThreadPoolExecutor(max_workers=args.concurrency) as pool:
        try:
            jobs = [pool.submit(worker, work, i, ready, stop, args) for i in range(args.concurrency)]
            ready.wait()
            start = time.monotonic()
            end = start + args.duration
            publish_at = start + args.publish_every if args.publish_every else math.inf
            sample_at = start + args.sample_every
            while not stop.is_set():
                monitor.check()
                now = time.monotonic()
                if now >= end:
                    break
                check(proc.poll() is None, "gateway exited under load")
                if now >= publish_at:
                    work.publish()
                    publish_at = time.monotonic() + args.publish_every
                if now >= sample_at:
                    peak = max(peak, monitor.sample(proc, "load"))
                    sample_at = time.monotonic() + args.sample_every
                monitor.wait(min(end, publish_at, sample_at), stop)
        except BaseException:
            ready.abort()
            raise
        finally:
            stop.set()
        histogram = collections.Counter()
        hits = []
        for job in jobs:
            hist, observed = job.result()
            histogram.update(hist)
            hits.append(observed)
    elapsed = time.monotonic() - start
    count = sum(histogram.values())
    check(count > 0, "no measured requests")
    cycle = {
        "durationSeconds": round(elapsed, 4), "requests": count,
        "successPerSecond": round(count / elapsed, 2),
        "p50Ms": percentile(histogram, 0.50), "p95Ms": percentile(histogram, 0.95),
        "p99Ms": percentile(histogram, 0.99), "hotPublishes": work.published - before,
        "peakSampledRssMiB": max(peak, monitor.sample(proc, "load")),
    }
    if work.origins:
        cycle.update(originsHit=len(set().union(*hits)), minOriginsPerClient=min(map(len, hits)),
                     originConnectionsAdded=work.origins.connections - connections)
    return cycle


def idle(proc, seconds, interval, monitor, phase):
    deadline = time.monotonic() + seconds
    samples = [monitor.sample(proc, phase)]
    while time.monotonic() < deadline:
        monitor.wait(min(deadline, time.monotonic() + interval))
        samples.append(monitor.sample(proc, phase))
    return round(statistics.median(samples), 3)


def pool_stats(admin):
    """Sample the bounded registry only between phases, outside timed requests."""
    stats = admin.call("/metrics").get("upstreamPools")
    if stats is None:
        # An older comparison binary has no registry telemetry.
        return None
    fields = ("capacity", "registered", "reactors", "created", "evicted",
              "idleLimit", "reserveCapacity", "reserveInUse")
    check(isinstance(stats, dict) and all(type(stats.get(k)) is int and stats[k] >= 0 for k in fields),
          "invalid upstream pool statistics")
    check(stats["created"] - stats["evicted"] == stats["registered"]
          and stats["reactors"] <= stats["registered"] <= stats["capacity"]
          and stats["reserveInUse"] <= stats["reserveCapacity"], "unexpected upstream pool counts")
    return {key: stats[key] for key in fields}


def run(args, monitor, results):
    binary = args.binary.resolve(strict=True)
    with contextlib.ExitStack() as stack:
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-bench-"))
        origins = Origins() if args.origins else None
        if origins:
            upstreams = stack.enter_context(origins.start(args.origins))
        else:
            upstreams = [running_server(stack, EchoServer, Echo).server_address[1] for _ in range(2)]
        with socket.socket() as reserved:
            reserved.bind((LOCAL, 0))
            proc, admin, version = stack.enter_context(gateway(binary, folder, monitor))
            work = Workload(admin, reserved.getsockname()[1], upstreams, origins)
        monitor.check()
        work.publish()
        work.verify(range(SITES * PATHS), monitor)
        baseline = idle(proc, args.baseline_idle, args.sample_every, monitor, "baseline")
        extra = {}
        if origins:
            extra["baselineUpstreamPools"] = pool_stats(admin)
        for n in range(1, args.cycles + 1):
            monitor.cycle = n
            cycle = load(work, proc, args, monitor)
            if origins:
                cycle["upstreamPools"] = pool_stats(admin)
            if args.drain:
                idle(proc, args.drain, args.sample_every, monitor, "drain")
            cycle["idleRssMiB"] = idle(proc, args.idle, args.sample_every, monitor, "idle")
            if origins:
                cycle["idleUpstreamPools"] = pool_stats(admin)
            if args.sample_fds:
                cycle["idleEndOpenFds"] = monitor.last_fds
            cycle["revision"] = work.revision
            cycle["cycle"] = n
            cycle["elapsedSeconds"] = monitor.summary()["elapsedSeconds"]
            results.append(cycle)
            print(json.dumps(cycle), file=sys.stderr, flush=True)
        check(admin.call("/config")["revision"] == work.revision, "revision drift")
        metrics = admin.call("/metrics")
        check(metrics["errors"] == 0, "gateway recorded errors")
        expected = SITES * PATHS + len(upstreams) * work.revision + sum(c["requests"] for c in results)
        check(metrics["requests"] == expected, "gateway request count mismatch")
        workers = os.environ.get("TOKIO_WORKER_THREADS")
        return {
            "ok": True, "version": version, "platform": platform.system(),
            "arch": platform.machine(), "python": platform.python_version(),
            "sites": SITES, "routes": SITES * PATHS, "services": SITES,
            "origins": len(upstreams), "configuredWorkers": int(workers) if workers else None,
            "baselineRssMiB": baseline, "revision": work.revision,
            "rssDeltaMiB": round(results[-1]["idleRssMiB"] - baseline, 3),
            "gatewayRequests": metrics["requests"], "gatewayErrors": metrics["errors"],
            **extra,
        }


def parse(argv=None):
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/gatepine")
    p.add_argument("--duration", "--seconds", type=float, help="seconds per load cycle")
    p.add_argument("--cycles", type=int)
    p.add_argument("--sample-fds", action="store_true", help="also count open descriptors via Linux /proc")
    p.add_argument("--origins", type=int, help="capacity mode with 2..100 distinct loopback targets, "
                   "reporting observed coverage per client, not per gateway worker (default legacy pair)")
    p.add_argument("--pool-keys", type=int, help="explicit GATEPINE_POOL_KEYS limit (1..1024)")
    p.add_argument("--pool-idle", type=int, help="explicit GATEPINE_POOL_IDLE limit (1..256)")
    p.add_argument("--concurrency", type=int, help="workers (default 8, profiles 2)")
    p.add_argument("--rate", type=int, help="aggregate load RPS ceiling (default unlimited, profiles 100)")
    p.add_argument("--publish-every", type=float, help="seconds between swaps, 0 disables")
    p.add_argument("--sample-every", type=float, help="RSS sampling interval in seconds")
    p.add_argument("--baseline-idle", type=float, help="idle after initial route check")
    p.add_argument("--drain", type=float, help="wait after closing test clients")
    p.add_argument("--idle", type=float, help="idle window after drain, in seconds")
    group = p.add_argument_group("soak profiles", "Fixed phase timings, RSS samples emitted to stderr.")
    group.add_argument("--profile", choices=PROFILES, help="rehearsal (about 28 s) or multi-day run")
    group.add_argument("--stop-rss-mib", type=float, help="stop at first sample above this (default 256)")
    group.add_argument("--max-idle-mib", type=float, help="idle median limit after warmup (default 64)")
    group.add_argument("--max-growth-mib", type=float, help="idle window growth limit (default 8)")
    args = p.parse_args(argv)
    if args.sample_fds and sys.platform != "linux":
        p.error("--sample-fds requires Linux /proc")
    if args.origins is not None and not 2 <= args.origins <= SITES:
        p.error(f"--origins must be 2..{SITES}")
    if args.pool_keys is not None and not 1 <= args.pool_keys <= 1024:
        p.error("--pool-keys must be 1..1024")
    if args.pool_idle is not None and not 1 <= args.pool_idle <= 256:
        p.error("--pool-idle must be 1..256")
    for name, default in PROFILES.get(args.profile, DEFAULTS).items():
        if getattr(args, name) is None:
            setattr(args, name, default)
        elif args.profile:
            p.error(f"--{name.replace('_', '-')} cannot override fixed profile timings")
    for name, default in (("stop_rss_mib", 256), ("max_idle_mib", 64), ("max_growth_mib", 8)):
        if getattr(args, name) is None:
            if args.profile:
                setattr(args, name, default)
        elif not args.profile or not 0 < getattr(args, name) <= 1_048_576:
            p.error(f"--{name.replace('_', '-')} requires a profile and a positive MiB value <= 1048576")
    if args.rate is None:
        args.rate = 100 if args.profile else 0
    if not (1 if args.profile else 0) <= args.rate <= 100_000:
        p.error("rate must be 1..100000 (0 for unlimited outside soak profiles)")
    if args.concurrency is None:
        args.concurrency = 2 if args.profile else 8
    if args.publish_every is None:
        args.publish_every = 2 if not args.profile else (1 if args.profile == "quick" else 60)
    if args.profile and args.publish_every >= args.duration:
        p.error("--publish-every must be shorter than a load phase (0 disables)")
    if args.profile in ("24h", "72h") and 0 < args.publish_every < 30:
        p.error("multi-day profiles require at least 30 seconds between swaps (0 disables)")
    if not 1 <= args.concurrency <= 128 or not 1 <= args.cycles <= 1000:
        p.error("concurrency must be 1..128 and cycles must be 1..1000")
    for name in ("duration", "sample_every", "baseline_idle", "drain", "idle", "publish_every"):
        value = getattr(args, name)
        if not math.isfinite(value) or not 0 <= value <= 86400:
            p.error(f"invalid seconds for --{name.replace('_','-')}")
    if args.duration < 0.1 or args.sample_every < 0.1 or 0 < args.publish_every < 0.1:
        p.error("duration and nonzero intervals must be at least 0.1 seconds")
    return args


def cli():
    args = parse()
    monitor, results = Monitor(args), []
    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, monitor.interrupt)
    try:
        result = run(args, monitor, results)
        monitor.check()
    except Exception as error:
        result = {"ok": False, "error": str(error)}
    result["parameters"] = {k: v for k, v in vars(args).items() if k != "binary"}
    result["cycles"] = results
    result["sampling"] = monitor.summary()
    if args.profile:
        report = assess(args, results, monitor)
        if not result["ok"]:
            report["status"] = "incomplete"
        result["assessment"] = report
        result["ok"] &= report["status"] in ("within_limits", "rehearsal")
    print(json.dumps(result, ensure_ascii=False, indent=2))
    if monitor.signal:
        return 128 + monitor.signal
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(cli())
