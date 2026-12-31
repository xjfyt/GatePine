#!/usr/bin/env python3
"""Optional, low-rate GP-18 comparison on loopback. Python 3.9+, no services required."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import contextlib
from datetime import datetime, timezone
import http.client
import http.server
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from scripts import bench, smoke, stream_bench
from scripts.smoke import check

HOURS = (0, 49, 744)
LIMIT = 4 * 1024 * 1024
TOTALS = ("requests", "errors", "httpSamples", "bytesIn", "bytesOut")
PHASES = ("steady", "minuteEdge", "hourEdge")


class Origin(smoke.HttpOrigin):
    # Avoid delaying the small body behind a separate response header packet.
    disable_nagle_algorithm = True


def arguments(argv=None):
    p = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    p.add_argument("--binary", type=Path, default=bench.ROOT / "target/release/gatepine")
    p.add_argument("--hours", type=int, nargs="+", choices=HOURS, default=HOURS)
    p.add_argument("--duration", type=int, default=75, help="seconds per run (75..900)")
    p.add_argument("--rate", type=int, default=20, help="total planned requests per second (1..100)")
    p.add_argument("--cross-hour", action="store_true", help="wait for a UTC hour boundary (single run)")
    args = p.parse_args(argv)
    if not (75 <= args.duration <= 900 and 1 <= args.rate <= 100):
        p.error("duration must be 75..900 and rate must be 1..100")
    if len(set(args.hours)) != len(args.hours) or (args.cross_hour and len(args.hours) != 1):
        p.error("use distinct retention values and a single value with --cross-hour")
    return args


@contextlib.contextmanager
def instance(binary, data, ports, hours, password, initialized, monitor, *, keep_ignored_signals=False):
    # smoke.gateway does not expose the child PID required for process samples.
    port = ports["admin"]
    command = [str(binary), "--data-dir", str(data), "--admin", f"{smoke.LOCAL}:{port}",
               "--metrics-history-hours", str(hours)]
    env = {k: v for k, v in os.environ.items() if not k.startswith("GATEPINE_")}
    proc = subprocess.Popen(command, cwd=data, env=env, start_new_session=True,
                            restore_signals=not keep_ignored_signals,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        guest = smoke.Admin(port)
        deadline = time.monotonic() + 20
        while True:
            monitor.check()
            check(proc.poll() is None, "gateway exited during startup")
            try:
                info = guest.call("/status")
                break
            except (OSError, http.client.HTTPException):
                check(time.monotonic() < deadline, "gateway startup timeout")
                time.sleep(.05)
        check(info["initialized"] is initialized, "unexpected gateway initialization state")
        admin = guest.session("hourlyprobe", password, "admin", bootstrap=not initialized)
        yield proc, admin, info["version"]
        check(proc.poll() is None, "gateway exited before shutdown")
    finally:
        if proc.poll() is None:
            proc.send_signal(signal.SIGINT)
            try:
                check(proc.wait(timeout=15) == 0, "unclean gateway shutdown")
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
                raise TimeoutError("gateway shutdown timeout")


def summarize(report, hours):
    check(report["enabled"] is bool(hours) and report["retentionHours"] == hours,
          "retention setting did not take effect")
    check(report["status"] == ("ready" if hours else "disabled"), "unexpected archive status")
    check(bool(report["updatedAt"]) == bool(hours), "unexpected archive timestamp")
    check(all(report[k] == 0 for k in ("writeFailures", "clockSkews", "droppedMinutes")),
          "archive diagnostics changed")
    check(len(report["series"]) == hours, "incorrect time axis length")
    totals = dict.fromkeys(TOTALS, 0)
    observed = []
    previous = None
    for row in report["series"]:
        hour = datetime.fromisoformat(row["time"].replace("Z", "+00:00")).timestamp()
        check(hour % 3600 == 0 and (previous is None or hour == previous + 3600),
              "incorrect UTC hour sequence")
        previous = hour
        seen, complete = row["observedMinutes"], row["completeMinutes"]
        check(0 <= complete <= seen <= 60, "invalid minute coverage")
        expected = "complete" if complete == 60 else "partial" if seen else "missing"
        summary = row["summary"]
        check(row["state"] == expected and (summary is None) == (seen == 0),
              "missing and observed minutes must be distinct")
        if seen:
            check(summary["errors"] == 0 and summary["requests"] == summary["httpSamples"],
                  "unexpected hourly HTTP counts")
            for key in TOTALS:
                totals[key] += summary[key]
            observed.append({"time": row["time"], "observedMinutes": seen,
                             "completeMinutes": complete, "requests": summary["requests"]})
    return {"status": report["status"], "updatedAt": report["updatedAt"],
            "observed": observed, "totals": totals}


def archive(admin, hours, monitor):
    deadline = time.monotonic() + 10
    while True:
        monitor.check()
        report = admin.call("/metrics/hourly?hours=744")
        if report["status"] != "starting" or time.monotonic() >= deadline:
            return summarize(report, hours)
        time.sleep(.05)


def sizes(data, hours):
    def length(suffix):
        try:
            size = (data / ("metrics-hourly.db" + suffix)).stat().st_size
        except FileNotFoundError:
            return 0
        check(hours > 0, "archive file present when disabled")
        return size
    main, journal = length(""), length("-journal")
    check(main <= LIMIT and (not hours or main > 0), "archive absent or over 4 MiB")
    return {"mainBytes": main, "journalBytes": journal, "combinedBytes": main + journal}


def point(proc, data, hours):
    check(proc.poll() is None, "gateway exited while sampling")
    sample = {"time": time.monotonic(), "rssMiB": bench.memory(proc.pid), **sizes(data, hours)}
    if sys.platform.startswith("linux"):
        sample.update(stream_bench.process_cost(proc.pid))
        sample["openFds"] = bench.open_fds(proc.pid)
        check("processCpuSeconds" in sample, "missing process CPU sample")
    return sample


def phase(utc):
    boundary = int((utc + 5) // 60) * 60
    if utc >= boundary + 5:
        return "steady"
    return "hourEdge" if boundary % 3600 == 0 else "minuteEdge"


def resources(points, count):
    elapsed = points[-1]["time"] - points[0]["time"]
    result = {"samples": len(points), "elapsedSeconds": round(elapsed, 4),
              "maxGapSeconds": round(max(b["time"] - a["time"] for a, b in zip(points, points[1:])), 4)}
    for key in ("rssMiB", "processHighWaterMiB", "openFds", "mainBytes", "journalBytes", "combinedBytes"):
        values = [p[key] for p in points if key in p]
        result[key] = dict(first=values[0], peak=max(values), last=values[-1]) if values else None
    cpu = None
    if "processCpuSeconds" in points[0]:
        cpu = points[-1]["processCpuSeconds"] - points[0]["processCpuSeconds"]
        check(cpu >= 0, "CPU counter moved backwards")
    result.update(cpuSeconds=round(cpu, 6) if cpu is not None else None,
                  cpuPercent=round(cpu * 100 / elapsed, 4) if cpu is not None else None,
                  cpuUsPerResponse=round(cpu * 1e6 / count, 2) if cpu is not None and count else None)
    return result


def slices(phases, points, wall_offset):
    # Never subtract counters across two disjoint visits to the same phase.
    intervals = {key: [] for key in PHASES}
    for a, b in zip(points, points[1:]):
        intervals[phase(wall_offset + (a["time"] + b["time"]) / 2)].append((a, b))
    results = {key: latency(rows) for key, rows in phases.items()}
    for name, pairs in intervals.items():
        if not pairs:
            continue
        elapsed = sum(b["time"] - a["time"] for a, b in pairs)
        stats = {"sampledSeconds": round(elapsed, 4), "cpuPercent": None, "sampledPeaks": {}}
        if "processCpuSeconds" in points[0]:
            used = sum(b["processCpuSeconds"] - a["processCpuSeconds"] for a, b in pairs)
            stats["cpuPercent"] = round(100 * used / elapsed, 4)
        for field in ("rssMiB", "openFds", "mainBytes", "journalBytes", "combinedBytes"):
            stats["sampledPeaks"][field] = max((b[field] for _, b in pairs if field in b), default=None)
        results[name]["resources"] = stats
    return results


def latency(rows):
    # Keep missed slots in the denominator even though no response latency exists.
    completed = [pair for pair in rows if pair is not None]
    result = {"planned": len(rows), "success": len(completed), "notDispatched": len(rows) - len(completed)}
    if completed:
        index = (len(completed) * 99 + 99) // 100 - 1
        for key, values in zip(("dispatchLagP99Ms", "scheduledP99Ms"), zip(*completed)):
            result[key] = round(sorted(values)[index] * 1000, 3)
    return result


def measure(proc, data, port, hours, args, monitor, target):
    phases = {key: [] for key in PHASES}
    with contextlib.closing(http.client.HTTPConnection(smoke.LOCAL, port, timeout=5)) as conn, \
            ThreadPoolExecutor(max_workers=1) as sampler:
        points = [point(proc, data, hours)]
        wall, start = time.time(), time.monotonic()
        if target:
            check(wall + 5 <= target <= wall + args.duration - 5, "missed UTC hour window")
        pending = None
        for n in range(args.rate * args.duration):
            offset = n / args.rate
            due = start + offset
            monitor.wait(due)
            if n and n % args.rate == 0:
                if pending:
                    points.append(pending.result())
                pending = sampler.submit(point, proc, data, hours)
            rows = phases[phase(wall + offset)]
            lag = time.monotonic() - due
            if lag > .1:
                rows.append(None)
                continue
            conn.request("GET", "/probe", headers={"Host": smoke.HOST})
            response = conn.getresponse()
            check(response.status == 200 and response.read() == b"origin:/probe", "invalid proxy response")
            rows.append((lag, time.monotonic() - due))
        monitor.wait(start + args.duration)
        elapsed = time.monotonic() - start
        check(abs(time.time() - wall - elapsed) < .5, "wall clock discontinuity")
        points.extend((pending.result(), point(proc, data, hours)))
    total = latency([pair for rows in phases.values() for pair in rows])
    return {"startedAt": datetime.fromtimestamp(wall, timezone.utc).isoformat(),
            **total, "successPerSecond": round(total["success"] / elapsed, 3),
            "slices": slices(phases, points, wall - start),
            "resources": resources(points, total["success"])}


def live(admin, hours, count, monitor):
    deadline = time.monotonic() + 5
    while True:
        monitor.check()
        metrics = admin.call("/metrics")
        if metrics["active"] == 0 and metrics["requests"] == count:
            break
        check(time.monotonic() < deadline, "completed request count mismatch")
        time.sleep(.05)
    check(("hourly" in metrics) == bool(hours), "unexpected hourly metrics visibility")
    check(metrics["errors"] == 0 and metrics["http"]["samples"] == count, "HTTP totals mismatch")
    return {key: metrics["http"]["samples"] if key == "httpSamples" else metrics[key] for key in TOTALS}


def reconcile(row, crossing):
    check(row["planned"] == row["success"] > 0, "missed planned requests")
    check(row["slices"]["minuteEdge"]["success"] + row["slices"]["hourEdge"]["success"] > 0,
          "no minute boundary sampled")
    if not row["hours"]:
        return
    initial, before, after = row["initial"], row["beforeStop"], row["afterRestart"]
    check(initial["totals"]["requests"] == 0 and before["updatedAt"] > initial["updatedAt"]
          and 0 < before["totals"]["requests"] <= row["success"], "missing natural minute commit")
    check(row["live"] == after["totals"], "archive totals changed across restart")
    persisted = {item["time"]: item["requests"] for item in after["observed"]}
    check(all(persisted.get(item["time"], -1) >= item["requests"] for item in before["observed"]),
          "committed hour regressed after restart")
    if crossing:
        check(sum(value > 0 for value in persisted.values()) == 2, "missing traffic on either side of hour")


def install(admin, port, origin):
    config = {
        "listeners": [dict(id="web", protocol="http", bind=smoke.LOCAL, port=port)],
        "services": [dict(id="local", protocol="http",
                          endpoints=[dict(host=smoke.LOCAL, port=origin, weight=1)])],
        "routes": [dict(id="probe", host=smoke.HOST, listenerId="web", pathPrefix="/",
                        action="proxy", serviceId="local")],
    }
    admin.call("/publish", {"baseRevision": 0, "config": config, "reason": "Local hourly probe"})


def exercise(binary, args, row, monitor):
    hours, target = row["hours"], None
    if args.cross_hour:
        wall = time.time()
        target = (int((wall + 12) // 3600) + 1) * 3600
        monitor.wait(time.monotonic() + target - 35 - wall)
    with contextlib.ExitStack() as stack:
        data = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="gp-hourly-"))).resolve()
        server = smoke.running_server(stack, http.server.ThreadingHTTPServer, Origin)
        ports, password = smoke.fixture_ports(), smoke.random_password()
        launch = binary, data, ports, hours, password
        with instance(*launch, False, monitor) as (proc, admin, version):
            row.update(version=version, initial=archive(admin, hours, monitor))
            install(admin, ports["web"], server.server_port)
            row.update(measure(proc, data, ports["web"], hours, args, monitor, target))
            row["live"] = live(admin, hours, row["success"], monitor)
            row["beforeStop"] = archive(admin, hours, monitor)
        row["onDisk"] = sizes(data, hours)
        with instance(*launch, True, monitor) as (_, admin, restarted):
            check(version == restarted, "version changed on restart")
            row["afterRestart"] = archive(admin, hours, monitor)
            live(admin, hours, 0, monitor)
        sizes(data, hours)
        reconcile(row, args.cross_hour)


def cli():
    args = arguments()
    monitor = bench.Monitor(args)
    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, monitor.interrupt)
    result = {"ok": False, "platform": sys.platform, "workers": os.environ.get("TOKIO_WORKER_THREADS"),
              "durationSeconds": args.duration, "rate": args.rate, "crossHour": args.cross_hour, "runs": []}
    try:
        binary = args.binary.resolve(strict=True)
        result["binarySha256"] = stream_bench.digest(binary)
        for hours in args.hours:
            monitor.check()
            row = {"hours": hours}
            result["runs"].append(row)
            exercise(binary, args, row, monitor)
            monitor.check()
        result["ok"] = True
    except (AssertionError, OSError, http.client.HTTPException, ValueError, KeyError) as error:
        result["failure"] = str(error) if isinstance(error, AssertionError) else type(error).__name__
    print(json.dumps(result, indent=2))
    return 128 + monitor.signal if monitor.signal else 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(cli())
