#!/usr/bin/env python3
"""Fixed batches against isolated loopback GatePine instances. Python 3.9+."""
import argparse
import asyncio
from collections import Counter
import contextlib
import http.client
import json
import os
from pathlib import Path
import platform
import signal
import sys
import tempfile
import threading
import time
from unittest.mock import patch

if __package__:
    from . import bench, stream_bench
    from .smoke import HOST, LOCAL, TIMEOUT, check, fixture_ports, random_password
else:
    import bench
    import stream_bench
    from smoke import HOST, LOCAL, TIMEOUT, check, fixture_ports, random_password

MODES = ("disabled", "configured", "aggregate", "mixed")
LIMIT = 16
NAMES = ("catalog", "notice", "stock", "badge")
DATA = {name: [name.ljust(64 * 1024 - 4, ".")] for name in NAMES}
PAYLOAD = {name: json.dumps(value).encode("ascii") for name, value in DATA.items()}
PLAIN = b'{"ok":true}'
COMPLETE = {"complete": True, "data": DATA, "errors": {}}
BUSY = {"complete": False, "data": {}, "errors": {"_gateway": "busy"}}


def parse(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--binary", type=Path, default=bench.ROOT / "target/release/gatepine")
    parser.add_argument("--mode", choices=("all", *MODES), default="all")
    parser.add_argument("--workers", type=int, default=2, help="gateway I/O workers")
    parser.add_argument("--cycles", type=int, default=2, help="rounds in one process per mode")
    parser.add_argument("--batches", type=int, default=2, help="16-request batches per round")
    parser.add_argument("--idle", type=int, default=1, help="seconds after each drain")
    parser.add_argument("--stop-rss-mib", type=int, default=256)
    parser.add_argument("--stop-open-fds", type=int, help="Linux child descriptor ceiling")
    args = parser.parse_args(argv)
    for key, low, high in (("workers", 1, 16), ("cycles", 1, 100), ("batches", 1, 1000),
                           ("idle", 0, 120), ("stop_rss_mib", 1, 1_048_576),
                           ("stop_open_fds", 1, 1_048_576)):
        value = getattr(args, key)
        if value is not None and not low <= value <= high:
            parser.error(f"--{key.replace('_', '-')} must be {low}..{high}")
    if args.stop_open_fds and not sys.platform.startswith("linux"):
        parser.error("--stop-open-fds requires Linux /proc")
    return args


def config(mode, port, origin):
    route = {"host": HOST, "listenerId": "web", "methods": ["GET"],
             "exactPath": True, "policyIds": ["local"]}
    service = {"protocol": "http", "maxInFlight": LIMIT,
               "endpoints": [{"host": LOCAL, "port": origin}]}
    cfg = {"listeners": [{"id": "web", "protocol": "http", "bind": LOCAL, "port": port}],
           "policies": [{"id": "local", "apiKeyEnv": stream_bench.KEY}],
           "routes": [dict(route, id="plain", pathPrefix="/plain", action="proxy", serviceId="plain")],
           "services": [dict(service, id="plain")]}
    if mode != "disabled":
        sources = [{"name": name, "serviceId": name, "path": "/" + name} for name in NAMES]
        cfg["routes"].append(dict(route, id="home", pathPrefix="/home", action="aggregate",
                                  aggregate={"timeoutMs": 5000, "sources": sources}))
        cfg["services"].extend(dict(service, id=name, aggregatePaths=["/" + name]) for name in NAMES)
    return cfg


class Batch:
    """One event loop owns the origin sockets. The driver only signals release."""

    def __init__(self):
        self.calls = Counter()
        self.held = 0
        self.ready = threading.Event()
        self.gate = None

    async def hold(self):
        if self.gate is None:
            self.loop = asyncio.get_running_loop()
            self.gate = asyncio.Event()
        self.held += 1
        if self.held == LIMIT * len(NAMES):
            self.ready.set()
        await asyncio.wait_for(self.gate.wait(), TIMEOUT)

    def release(self):
        if self.gate is not None:
            self.loop.call_soon_threadsafe(self.gate.set)


class Origin(bench.Origins):
    async def echo(self, reader, writer):
        try:
            while True:
                first, fields = await stream_bench.headers(reader)
                method, path, _ = first.split()
                name = path[1:].decode("ascii")
                if (method != b"GET" or b"x-api-key" in fields
                        or (name not in PAYLOAD and name != "plain")):
                    return
                batch = self.batch
                batch.calls[name] += 1
                body = PLAIN if name == "plain" else PAYLOAD[name]
                writer.write(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                             b"Content-Length: %d\r\n\r\n" % len(body))
                if name != "plain":
                    writer.write(body[:-1])
                    await writer.drain()
                    await batch.hold()
                    body = body[-1:]
                writer.write(body)
                await writer.drain()
        except (ConnectionError, asyncio.IncompleteReadError, asyncio.TimeoutError):
            pass
        finally:
            writer.close()


def completed(client, expected=200):
    with client.getresponse() as response:
        check(response.status == expected, f"HTTP {response.status}, expected {expected}")
        return response.read()


def delta(before, after):
    return {k: {name: n - before[k][name] for name, n in v.items()}
            if isinstance(v, dict) else v - before[k]
            for k, v in after.items() if k not in ("inUse", "limit")}


def validate(stats, parents, rejected):
    sources = {"ok": parents * len(NAMES), "timeout": 0, "busy": 0, "unavailable": 0,
               "upstream": 0, "invalid_json": 0, "too_large": 0}
    expected = {"complete": parents, "partial": 0, "cancelled": 0, "failed": rejected,
                "rejected": rejected, "sources": sources}
    check(stats == expected, f"unexpected aggregate accounting {stats}")


class Trial:
    def __init__(self, mode, child, origin, port, key, monitor):
        self.mode, self.origin, self.port = mode, origin, port
        self.proc, self.session, self.version = child
        self.monitor, self.args = monitor, monitor.args
        self.headers = {"Host": HOST, "X-API-Key": key}
        self.aggregate = mode in ("aggregate", "mixed")
        self.plain = mode != "aggregate"
        self.peak = {}

    def sample(self, phase):
        rss = self.monitor.sample(self.proc, self.mode + "-" + phase)
        point = {"rssMiB": rss}
        if self.args.sample_fds:
            point["openFds"] = self.monitor.last_fds
            if self.args.stop_open_fds:
                check(point["openFds"] <= self.args.stop_open_fds,
                      f"sampled {point['openFds']} descriptors, above stop threshold")
        for name, value in point.items():
            self.peak[name] = max(self.peak.get(name, 0), value)
        return point

    def metrics(self, used=0, requests=None):
        deadline = time.monotonic() + 2
        expected = {"plain": 0}
        if self.mode != "disabled":
            expected.update(dict.fromkeys(NAMES, used))
        while True:
            self.monitor.check()
            view = self.session().call("/metrics")
            stats = view.get("aggregate")
            if self.mode == "disabled":
                check("aggregate" not in view, "unexpected aggregate metrics without configuration")
            else:
                check(stats and stats["limit"] == LIMIT, "missing or invalid aggregate limit")
            flights = [{r["service"]: r["inFlight"] for r in view[k]} for k in ("health", "serviceLimits")]
            if (view["active"] == used and (used or not view["connections"]["active"])
                    and (requests is None or requests == view["requests"])
                    and (stats is None or stats["inUse"] == used) and flights == [expected, expected]):
                return view
            check(time.monotonic() < deadline, f"expected {used} active parents, got {view['active']}, "
                  f"connections {view['connections']['active']}, requests {view['requests']}/{requests}, "
                  f"flights {flights}, aggregate {stats}")
            time.sleep(.01)

    def batch(self, parents, probe, ordinary, row, times):
        batch = self.origin.batch = Batch()
        try:
            for client in parents:
                client.request("GET", "/home", headers=self.headers)
            if parents:
                check(batch.ready.wait(4), f"not all child responses reached the barrier {batch.calls}")
                self.sample("held")
                held = self.metrics(LIMIT)
                check(held["upstreamPools"]["reactors"] == self.args.workers, "unexpected reactor count")
                probe.request("GET", "/home", headers=self.headers)
                check(json.loads(completed(probe, 503)) == BUSY, "wrong overload classification")
                row["rejected"] += 1
            sent = []
            for client in ordinary:
                sent.append(time.perf_counter_ns())
                client.request("GET", "/plain", headers=self.headers)
            for client, start in zip(ordinary, sent):
                check(completed(client) == PLAIN, "incorrect plain response")
                times[(time.perf_counter_ns() - start + 999) // 1000] += 1
                row["plain"] += 1
            self.sample("beforeRelease" if parents else "plain")
        finally:
            batch.release()
        for index, client in enumerate(parents):
            check(json.loads(completed(client)) == COMPLETE, "incorrect grouped payload")
            if index == 0:
                self.sample("firstResponse")
            row["complete"] += 1
        expected = Counter({name: len(parents) for name in NAMES}) if parents else Counter()
        if ordinary:
            expected["plain"] = len(ordinary)
        check(batch.calls == expected, f"unexpected origin calls {batch.calls}")
        row["batches"] += 1

    def round(self, row, before):
        self.peak, times = {}, Counter()
        row["peak"] = self.peak
        started = time.monotonic()
        with contextlib.ExitStack() as stack:
            def client():
                return stack.enter_context(contextlib.closing(
                    http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)))

            parents = [client() for _ in range(LIMIT)] if self.aggregate else []
            probe = client() if parents else None
            ordinary = [client() for _ in range(LIMIT)] if self.plain else []
            for _ in range(self.args.batches):
                self.monitor.check()
                self.batch(parents, probe, ordinary, row, times)
        row["loadSeconds"] = round(time.monotonic() - started, 4)
        row["completed"] = row["plain"] + row["complete"] + row["rejected"]
        if times:
            row["plainLatencyMs"] = {f"p{q}": bench.percentile(times, q / 100) for q in (50, 95, 99)}
        after = self.metrics(requests=before["requests"] + row["completed"])
        row["drained"] = self.sample("drained")
        if self.mode != "disabled":
            row["aggregate"] = delta(before["aggregate"], after["aggregate"])
            validate(row["aggregate"], row["complete"], row["rejected"])
        deadline = time.monotonic() + self.args.idle
        while True:
            self.monitor.wait(min(deadline, time.monotonic() + 1))
            row["idle"] = self.sample("idle")
            if time.monotonic() >= deadline:
                break
        return after

    def run(self, report):
        self.monitor.cycle = 0
        cfg = config(self.mode, self.port, self.origin.port)
        result = self.session().call("/publish", {"config": cfg, "baseRevision": 0,
                                                  "reason": "Isolated aggregation batches"})
        check(result["revision"] == 1, "unexpected configuration revision")
        before = self.metrics(requests=0)
        report.update(version=self.version, baseline=self.sample("baseline"))
        for cycle in range(1, self.args.cycles + 1):
            self.monitor.cycle = cycle
            row = {"cycle": cycle, "batches": 0, "plain": 0, "complete": 0, "rejected": 0}
            report["rounds"].append(row)
            before = self.round(row, before)
        report["idleChange"] = {k: round(v - report["baseline"][k], 3)
                                for k, v in report["rounds"][-1]["idle"].items()}


def run(binary, mode, monitor, report):
    origin = Origin()
    key = random_password()
    with origin.start(1) as ports, tempfile.TemporaryDirectory(prefix="gp-aggregate-") as folder:
        origin.port, = ports
        listeners = fixture_ports()
        with contextlib.ExitStack() as stack:
            # Restrict the override to spawning this test child. The shared launcher
            # drops inherited GATEPINE_* options and supplies a fresh test key.
            with patch.dict(os.environ, TOKIO_WORKER_THREADS=str(monitor.args.workers)):
                child = stack.enter_context(stream_bench.gateway(
                    binary, folder, listeners["admin"], LIMIT, key, monitor))
            Trial(mode, child, origin, listeners["web"], key, monitor).run(report)


def cli():
    args = parse()
    result = {"ok": False, "platform": platform.system(), "arch": platform.machine(),
              "python": platform.python_version(), "runs": [],
              "parameters": {k: v for k, v in vars(args).items() if k != "binary"}}
    args.sample_fds = sys.platform.startswith("linux")
    args.profile = "aggregate"
    monitor = bench.Monitor(args)
    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, monitor.interrupt)
    try:
        binary = args.binary.resolve(strict=True)
        result["binarySha256"] = stream_bench.digest(binary)
        for mode in MODES if args.mode == "all" else (args.mode,):
            monitor.check()
            report = {"mode": mode, "rounds": []}
            result["runs"].append(report)
            run(binary, mode, monitor, report)
        monitor.check()
        result["ok"] = True
    except Exception as exc:
        result.update(cycle=monitor.cycle, error=f"{type(exc).__name__}: {exc}")
    result["sampling"] = monitor.summary()
    # Baselines belong to individual processes, not the sequence of modes.
    result["sampling"].pop("baselineOpenFds", None)
    print(json.dumps(result, ensure_ascii=False, indent=2))
    if monitor.signal:
        return 128 + monitor.signal
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(cli())
