"""Pool turnover accounting, scheduling and isolated CLI checks."""
import asyncio
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts import pool_shift as shift  # noqa: E402


class ShiftRules(unittest.TestCase):
    def test_limits_and_exclusive_modes(self):
        args = shift.parse([])
        self.assertEqual((args.origins, args.workers, args.window), (64, 2, 40))
        self.assertEqual(shift.parse(["--quick"]).window, 1)
        for bad in (["--origins", "1"], ["--origins", "15"], ["--origins", "102"],
                    ["--rate", "99"], ["--rate", "2001"], ["--workers", "0"],
                    ["--workers", "17"], ["--pool-keys", "1025"], ["--pool-idle", "0"],
                    ["--stop-rss-mib", "-1"], ["--burst", "1"], ["--burst", "577"],
                    ["--burst", "3", "--rate", "200"], ["--burst", "4", "--origins", "2"],
                    ["--burst", "6", "--pool-keys", "1"]):
            with self.subTest(argv=bad), contextlib.redirect_stderr(io.StringIO()), \
                    self.assertRaises(SystemExit):
                shift.parse(bad)

    def test_each_client_covers_both_disjoint_groups(self):
        for destinations, workers in ((2, 8), (64, 2), (64, 8), (100, 16)):
            width = destinations // 2
            for group, offset in (("A", 0), ("B", width)):
                for client in range(workers):
                    observed = {shift.site_for(group, width, client, t) for t in range(width)}
                    self.assertEqual(observed, set(range(offset, offset + width)))

    def test_default_reserve_and_hard_limit(self):
        for workers, burst, idle, expected in ((1, 72, None, (64, 32)), (8, 576, None, (512, 256)),
                                                (8, 72, None, (72, 0)), (1, 72, 1, (1, 0)),
                                                (8, 512, 4, (32, 0)), (16, 576, None, (576, 64))):
            args = shift.parse(["--workers", str(workers), "--burst", str(burst)]
                               + (["--pool-idle", str(idle)] if idle else []))
            self.assertEqual(shift.burst_expected(args), expected)

    def test_limits_require_real_telemetry_and_honor_explicit_settings(self):
        args = shift.parse(["--origins", "2", "--pool-keys", "4", "--pool-idle", "2"])
        row = dict(capacity=4, idleLimit=2, reserveCapacity=0, registered=4, reactors=2)
        shift.limits(args, row)
        for bad in (None, dict(row, capacity=256), dict(row, reactors=3),
                    dict(row, reserveCapacity=256), dict(row, registered=5)):
            with self.assertRaises(AssertionError):
                shift.limits(args, bad)

    def test_slots_use_absolute_arrival_and_keep_misses_visible(self):
        args = shift.parse(["--origins", "4", "--workers", "1", "--rate", "100"])
        work, conn = Mock(targets=[10, 20, 30, 40]), Mock()
        work.request.return_value = 20
        # Slot zero already missed. Slot one was due at 10 ms, started at
        # 103 ms, and took another 3 ms. No schedule reset or retry.
        clock = [101, 101, 102, 103, 106]
        with patch.object(shift.time, "perf_counter_ns", side_effect=[v * 1_000_000 for v in clock]):
            row = shift.transfer(work, conn, 0, "A", 0, 0, 2, threading.Event(), args)
        work.request.assert_called_once_with(conn, 101)
        stats = shift.combine([row], 2)
        self.assertEqual((stats["missed"], stats["completed"]), (1, 1))
        self.assertEqual(stats["endToEndMs"]["p99"], 96)
        self.assertEqual(stats["dispatchLagMs"]["p99"], 93)
        self.assertEqual(stats["requestMs"]["p99"], 3)

    def test_wrong_target_or_reconnected_client_stops_the_phase(self):
        args = shift.parse(["--origins", "2", "--workers", "1"])
        conn, work = Mock(), Mock(targets=[100, 200])
        work.request.return_value = 100
        with self.assertRaisesRegex(AssertionError, "destination"):
            shift.transfer(work, conn, 0, "B", shift.time.perf_counter_ns(), 0,
                           1, threading.Event(), args)

        def replace(*_):
            conn.sock = object()
            return 200

        work.request.side_effect = replace
        with self.assertRaisesRegex(AssertionError, "downstream"):
            shift.transfer(work, conn, 0, "B", shift.time.perf_counter_ns(), 0,
                           1, threading.Event(), args)

    def test_expiration_requires_a_real_old_connection_and_all_closures(self):
        group = shift.Group()
        self.assertIsNone(group.closed_after(0))
        group.accepted, group.closed = 4, 3
        self.assertIsNone(group.closed_after(0))
        group.closed, group.last_close = 4, 35 * shift.SECOND
        self.assertEqual(group.closed_after(3 * shift.SECOND), 32)
        self.assertEqual(group.closed_after(36 * shift.SECOND), 0)


class BurstCleanup(unittest.IsolatedAsyncioTestCase):
    async def test_cancellation_while_waiting_for_other_connections(self):
        group, writer = shift.Group(burst=2), Mock()
        task = asyncio.create_task(group.echo(None, writer))
        await asyncio.sleep(0)
        self.assertEqual(group.counts()["open"], 1)
        task.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await task
        writer.close.assert_called_once()
        self.assertEqual(group.counts()["open"], 0)


@unittest.skipUnless(os.environ.get("GATEPINE_TEST_BINARY"), "requires a local GatePine binary")
class ShiftGateway(unittest.TestCase):
    def exercise(self, *args, expect=0):
        binary = Path(os.environ["GATEPINE_TEST_BINARY"]).resolve()
        with tempfile.TemporaryDirectory(prefix="gp-shift-test-") as tmp:
            env = dict(os.environ, TMPDIR=tmp, TOKIO_WORKER_THREADS="0",
                       GATEPINE_POOL_KEYS="invalid", GATEPINE_POOL_IDLE="invalid")
            run = subprocess.run([sys.executable, "-B", str(ROOT / "scripts/pool_shift.py"),
                                  "--binary", str(binary), "--quick", *args],
                                 env=env, text=True, capture_output=True, timeout=40)
            self.assertEqual(run.returncode, expect, run.stdout + run.stderr[-500:])
            self.assertEqual(list(Path(tmp).iterdir()), [])
        report = json.loads(run.stdout)
        self.assertEqual(report["ok"], expect == 0)
        self.assertEqual(report["assessment"], "rehearsal" if expect == 0 else "failed")
        return report

    def test_shift_verifies_two_groups_and_reports_evictions(self):
        report = self.exercise("--origins", "4", "--workers", "2", "--pool-keys", "3", "--rate", "100")
        rows = report["phases"]
        self.assertEqual(report["gatewayRequests"], (4 + 100) * 3)
        self.assertEqual(report["gatewayErrors"], 0)
        self.assertEqual([r["group"] for r in rows], list("AABBAA"))
        self.assertGreater(report["idle"]["pools"]["evicted"], 0)
        self.assertEqual(report["flags"], [])
        for row in rows:
            self.assertEqual(row["minOriginsPerClient"], 2)
            self.assertEqual(row["completed"], row["reusedRequests"] + row["connectionsAdded"])
            self.assertLessEqual(row["after"]["pools"]["registered"], 3)

    def test_burst_checks_simultaneous_origins_and_hard_idle_cap(self):
        report = self.exercise("--burst", "6", "--workers", "2", "--pool-idle", "1")
        after = report["burst"]["after"]
        self.assertEqual(after["origins"]["A"]["peakOpen"], 6)
        self.assertEqual(after["origins"]["A"]["open"], 2)
        self.assertEqual(after["pools"]["reserveInUse"], 0)
        self.assertEqual(report["gatewayRequests"], 6)

    def test_low_rss_limit_fails_with_stage_information_and_cleanup(self):
        result = self.exercise("--origins", "2", "--stop-rss-mib", "1", expect=1)
        self.assertIn("RSS", result["error"])
        self.assertEqual(result["sampling"]["samples"], 1)
