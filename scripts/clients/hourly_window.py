#!/usr/bin/env python3
"""GP-18: exercise a populated, throwaway hourly archive and real loopback traffic."""
import argparse
import contextlib
from datetime import datetime, timezone
import http.client
import http.server
import json
import math
import os
from pathlib import Path
import resource
import signal
import sqlite3
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from scripts.clients import hourly_cost as cost
from scripts.smoke import check

FULL, SHORT = 744, 49
MASK = (1 << 60) - 1
PATH = "/metrics/hourly?hours="
BODY = b"origin:/probe"


def arguments(argv=None):
    p = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    p.add_argument("--binary", type=Path, default=cost.bench.ROOT / "target/release/gatepine")
    p.add_argument("--duration", type=int, default=75)
    p.add_argument("--rate", type=int, default=20)
    p.add_argument("--cross-midnight", action="store_true", help="wait up to a day for a real UTC midnight")
    p.add_argument("--limit-write", action="store_true", help="Linux only: briefly limit the test child's files")
    args = p.parse_args(argv)
    if not (75 <= args.duration <= 900 and 1 <= args.rate <= 100):
        p.error("duration must be 75..900 and rate must be 1..100")
    if args.limit_write and not (sys.platform.startswith("linux") and hasattr(resource, "prlimit")
                                 and signal.getsignal(signal.SIGXFSZ) == signal.SIG_IGN):
        p.error("--limit-write requires Linux prlimit and a Python process ignoring SIGXFSZ")
    return args


def fixture(hour):
    # v1: 95% of the HTTP samples at 1 ms, the remainder at 5 ms.
    count = 72000 + hour % 4096
    tail = count // 20
    return dict(observed=MASK, complete=MASK, requests=count, errors=hour % 17,
                bytes_in=count * 320, bytes_out=count * 4096,
                counts=[0, 0, 0, count - tail, 0, tail] + [0] * 15,
                sum_ns=(count + 4 * tail) * 1000000, max_us=5000)


@contextlib.contextmanager
def offline(data, *, writable=False):
    # Called only after the test child has exited. Do not create a database.
    path = data / "metrics-hourly.db"
    check(path.is_file() and not path.is_symlink() and path.stat().st_nlink == 1,
          "expected a private regular archive file")
    check(cost.sizes(data, FULL)["journalBytes"] == 0, "unexpected rollback journal")
    uri = path.as_uri() + ("?mode=rw" if writable else "?mode=ro")
    with contextlib.closing(sqlite3.connect(uri, uri=True, timeout=1)) as db:
        db.execute("PRAGMA trusted_schema=OFF")
        for name, value in (("application_id", 0x47504831), ("user_version", 1), ("page_size", 4096)):
            check(db.execute("PRAGMA " + name).fetchone() == (value,), "unexpected archive format")
        check(db.execute("PRAGMA quick_check").fetchall() == [("ok",)], "SQLite consistency check failed")
        yield db


def seed(data, anchor):
    with offline(data, writable=True) as db, db:
        rows = db.execute("SELECT payload FROM hours LIMIT 3").fetchall()
        check(1 <= len(rows) <= 2, "expected a clean shutdown of the fresh archive")
        for (raw,) in rows:
            row = json.loads(raw)
            check(all(row[k] == 0 for k in ("requests", "errors", "bytes_in", "bytes_out"))
                  and row["counts"] == [0] * 21, "unexpected pre-existing traffic")
        db.execute("PRAGMA max_page_count=1024")
        db.execute("DELETE FROM hours")
        db.executemany("INSERT INTO hours(hour,payload) VALUES(?,?)", (
            (hour, json.dumps(fixture(hour), separators=(",", ":")).encode())
            for hour in range(anchor - FULL, anchor)))
    return {"source": "synthetic-v1", "hours": FULL, "endExclusiveEpochHour": anchor,
            **cost.sizes(data, FULL)}


def utc_hour(timestamp):
    instant = datetime.fromisoformat(timestamp.replace("Z", "+00:00"))
    check(instant.tzinfo == timezone.utc and instant.timestamp() % 3600 == 0, "invalid UTC hour")
    return int(instant.timestamp() // 3600)


def inspect(report, hours, anchor, cutoff, *, status="ready", failures=0):
    """Compare each fixture hour by identity, never folding it into the real totals."""
    check(report["status"] == status and report["updatedAt"] and report["enabled"] is True
          and report["retentionHours"] == hours, "unexpected archive status")
    check(report["writeFailures"] == failures and report["droppedMinutes"] == report["clockSkews"] == 0,
          "unexpected archive diagnostics")
    rows = report["series"]
    check(len(rows) == hours, "wrong archive length")
    last = utc_hour(rows[-1]["time"])
    check(anchor <= last <= anchor + 1, "archive outside the expected run window")
    first = last - hours + 1
    real, populated = dict.fromkeys(cost.TOTALS, 0), {}
    for hour, row in enumerate(rows, first):
        check(utc_hour(row["time"]) == hour, "non-contiguous UTC hours")
        item = row["summary"]
        coverage = row["state"], row["observedMinutes"], row["completeMinutes"]
        if hour < cutoff or (hour >= anchor and item is None):
            check(item is None and coverage == ("missing", 0, 0), "an expired hour reappeared")
        elif hour < anchor:
            f = fixture(hour)
            expected = f["requests"], f["errors"], f["requests"], f["bytes_in"], f["bytes_out"]
            check(coverage == ("complete", 60, 60) and item is not None
                  and tuple(item[k] for k in cost.TOTALS) == expected
                  and (item["httpP95Ms"], item["httpP99Ms"]) == (1, 5)
                  and math.isclose(item["httpAvgMs"], f["sum_ns"] / f["requests"] / 1e6),
                  "constructed archive row changed")
        else:
            state, seen, complete = coverage
            check(0 <= complete <= seen <= 60 and seen > 0 and
                  state == ("complete" if complete == 60 else "partial"), "invalid real coverage")
            n = item["requests"]
            check(n == item["httpSamples"] and item["errors"] == item["bytesIn"] == 0
                  and item["bytesOut"] == n * len(BODY), "real traffic counters changed")
            for key in cost.TOTALS:
                real[key] += item[key]
            if n:
                populated[row["time"]] = n
    return dict(status=status, updatedAt=report["updatedAt"], writeFailures=failures,
                firstEpochHour=first, syntheticHours=anchor - max(first, cutoff),
                real=real, realRequestsByHour=populated)


def wait_report(admin, monitor, target="ready", timeout=10):
    deadline = time.monotonic() + timeout
    while True:
        monitor.check()
        if admin.call(PATH + "1")["status"] == target:
            return admin.call(PATH + str(FULL))
        check(time.monotonic() < deadline, "archive did not become " + target)
        monitor.wait(time.monotonic() + (1 if timeout > 10 else .1))


@contextlib.contextmanager
def limited(proc):
    # The child inherits SIG_IGN instead of Popen's normal SIGXFSZ reset.
    # Verify the post-exec process, which may itself have changed the disposition.
    check(proc.poll() is None, "test child has exited")
    status = Path(f"/proc/{proc.pid}/status").read_text()
    ignored = next((int(line.split()[1], 16) for line in status.splitlines() if line.startswith("SigIgn:")), 0)
    check(ignored & (1 << (signal.SIGXFSZ - 1)), "test child does not ignore SIGXFSZ")
    old = resource.prlimit(proc.pid, resource.RLIMIT_FSIZE)
    check(old[0] != 0, "test child already restricted")
    resource.prlimit(proc.pid, resource.RLIMIT_FSIZE, (0, old[1]))
    try:
        yield
    finally:
        if proc.poll() is None:
            resource.prlimit(proc.pid, resource.RLIMIT_FSIZE, old)
            check(resource.prlimit(proc.pid, resource.RLIMIT_FSIZE) == old, "file limit restore failed")


def write_recovery(proc, admin, port, anchor, monitor, checks):
    phase = time.time() % 60
    if phase > 50:
        monitor.wait(time.monotonic() + 62 - phase)
    before = inspect(wait_report(admin, monitor), FULL, anchor, anchor - FULL)
    with limited(proc):
        check(cost.smoke.fetch(port, "/probe")[1] == BODY, "forwarding failed under file limit")
        failed = wait_report(admin, monitor, "degraded", 70)
        count = failed["writeFailures"]
        checks["restricted"] = inspect(failed, FULL, anchor, anchor - FULL, status="degraded", failures=count)
        check(count > 0 and failed["updatedAt"] == before["updatedAt"]
              and checks["restricted"]["real"] == before["real"], "failed write leaked into snapshot")
        check(cost.smoke.fetch(port, "/probe")[1] == BODY, "forwarding failed while degraded")
    delta = cost.live(admin, FULL, 2, monitor)
    after = inspect(wait_report(admin, monitor, "ready", 70), FULL, anchor, anchor - FULL, failures=count)
    check(after["updatedAt"] > before["updatedAt"] and
          all(after["real"][k] == before["real"][k] + delta[k] for k in cost.TOTALS),
          "write recovery lost or replayed traffic")
    checks["recovered"] = after
    return after


def retained_floor(data, hours, anchor):
    with offline(data) as db:
        keys = [row[0] for row in db.execute("SELECT hour FROM hours ORDER BY hour")]
    check(keys and anchor <= keys[-1] <= anchor + 1 and len(keys) <= hours, "unexpected physical window")
    first = keys[-1] + 1 - hours
    check([k for k in keys if k < anchor] == list(range(first, anchor)), "physical eviction mismatch")
    return first


def exercise(binary, args, monitor, output):
    target = None
    if args.cross_midnight:
        wall = time.time()
        target = (int((wall + 120) // 86400) + 1) * 86400
        output["stage"] = "waitingForMidnight"
        monitor.wait(time.monotonic() + target - 90 - wall)
    with contextlib.ExitStack() as stack:
        output["stage"] = "bootstrap"
        data = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="gp-window-"))).resolve()
        origin = cost.smoke.running_server(stack, http.server.ThreadingHTTPServer, cost.Origin)
        ports, password = cost.smoke.fixture_ports(), cost.smoke.random_password()

        def start(hours=FULL, *, fresh=False, limit=False):
            return cost.instance(binary, data, ports, hours, password, not fresh, monitor,
                                 keep_ignored_signals=limit)

        with start(fresh=True) as (_, admin, version):
            output["version"] = version
            cost.archive(admin, FULL, monitor)
            cost.install(admin, ports["web"], origin.server_port)
        output["stage"] = "seed"
        anchor = int(time.time() // 3600)
        output["fixture"] = seed(data, anchor)
        if target:
            monitor.wait(time.monotonic() + target - 35 - time.time())
        output["stage"] = "measure"
        checks = output["checks"] = {}
        with start() as (proc, admin, _):
            initial = inspect(wait_report(admin, monitor), FULL, anchor, anchor - FULL)
            checks["initial"] = initial
            check(initial["real"]["requests"] == 0, "unexpected initial traffic")
            run = output["measurement"] = cost.measure(proc, data, ports["web"], FULL, args, monitor, target)
            check(run["planned"] == run["success"] > 0, "missed planned requests")
            live = run["live"] = cost.live(admin, FULL, run["success"], monitor)
            before = inspect(wait_report(admin, monitor), FULL, anchor, anchor - FULL)
            checks["beforeStop"] = before
            check(initial["updatedAt"] < before["updatedAt"] and
                  0 < before["real"]["requests"] <= run["success"], "missing natural minute commit")
        output["stage"] = "restart"
        retained_floor(data, FULL, anchor)
        with start(limit=args.limit_write) as (proc, admin, _):
            restored = inspect(wait_report(admin, monitor), FULL, anchor, anchor - FULL)
            checks["afterRestart"] = restored
            cost.live(admin, FULL, 0, monitor)
            persisted = restored["realRequestsByHour"]
            check(restored["real"] == live and
                  all(persisted.get(k, -1) >= v for k, v in before["realRequestsByHour"].items()),
                  "real traffic changed on restart")
            if target:
                check({utc_hour(k) for k in persisted} == {target // 3600 - 1, target // 3600}
                      and restored["syntheticHours"] + 1 == initial["syntheticHours"],
                      "missing live UTC midnight rollover")
            if args.limit_write:
                output["stage"] = "writeRecovery"
                restored = write_recovery(proc, admin, ports["web"], anchor, monitor, checks)
        cutoff = anchor - FULL
        for step, hours in (("shrink", SHORT), ("expand", FULL)):
            output["stage"] = step
            with start(hours) as (_, admin, _):
                row = checks[step] = inspect(wait_report(admin, monitor), hours, anchor, cutoff)
                check(row["real"] == restored["real"] and
                      row["realRequestsByHour"] == restored["realRequestsByHour"],
                      "live hours changed after resizing archive")
            if hours == SHORT:
                cutoff = retained_floor(data, SHORT, anchor)
            row["disk"] = cost.sizes(data, hours)
        output["stage"] = "complete"


def cli():
    args = arguments()
    monitor = cost.bench.Monitor(args)
    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, monitor.interrupt)
    result = dict(ok=False, stage="prepare", platform=sys.platform, rate=args.rate, durationSeconds=args.duration,
                  workers=os.environ.get("TOKIO_WORKER_THREADS"), crossMidnight=args.cross_midnight,
                  fileLimitProbe=args.limit_write)
    try:
        check(sqlite3.sqlite_version_info >= (3, 37, 0), "SQLite 3.37+ required")
        binary = args.binary.resolve(strict=True)
        result["binarySha256"] = cost.stream_bench.digest(binary)
        exercise(binary, args, monitor, result)
        monitor.check()
        result["ok"] = True
    except (AssertionError, OSError, http.client.HTTPException, sqlite3.Error, TypeError, ValueError, KeyError) as error:
        result["failure"] = str(error) if isinstance(error, AssertionError) else type(error).__name__
    print(json.dumps(result, indent=2))
    return 128 + monitor.signal if monitor.signal else 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(cli())
