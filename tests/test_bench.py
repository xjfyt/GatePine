"""Guard the soak runner's duration, pacing, RSS and interruption semantics."""
import contextlib
import io
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts import bench  # noqa: E402


class Profiles(unittest.TestCase):
    def test_custom_benchmark_stays_unpaced(self):
        args = bench.parse([])
        self.assertEqual((args.rate, args.duration, args.cycles, args.concurrency), (0, 10, 1, 8))
        self.assertEqual(bench.parse(["--seconds", "1.25"]).duration, 1.25)
        self.assertIsNone(args.origins)
        self.assertIsNone(args.pool_idle)
        self.assertIsNone(args.pool_keys)

    def test_capacity_options_are_bounded(self):
        for count in (2, 64, bench.SITES):
            args = bench.parse(["--origins", str(count), "--pool-idle", "1"])
            self.assertEqual((args.origins, args.pool_idle), (count, 1))
        for flag, value in (("--origins", 1), ("--origins", bench.SITES + 1),
                            ("--pool-keys", 0), ("--pool-keys", 1025), ("--pool-idle", 0), ("--pool-idle", 257)):
            with self.subTest(flag=flag, value=value), contextlib.redirect_stderr(io.StringIO()), \
                    self.assertRaises(SystemExit):
                bench.parse([flag, str(value)])

    def test_targets_cover_all_ports_and_only_allow_this_sites_swap(self):
        targets = list(range(41001, 41065))
        config = bench.fixture(41000, targets)
        ports = [s["endpoints"][0]["port"] for s in config["services"]]
        self.assertEqual(ports, targets + targets[:36])
        client = Mock()
        reply = client.getresponse.return_value
        reply.status = 200
        work = bench.Workload(None, 41000, targets)
        reply.read.return_value = b"41002:/ping?q=65"
        self.assertEqual(work.request(client, 65), 41002)
        reply.read.return_value = b"41063:/ping?q=65"
        with self.assertRaisesRegex(AssertionError, "incorrect backend"):
            work.request(client, 65)
        work.changing = True
        self.assertEqual(work.request(client, 65), 41063)
        for body in (b"41003:/ping?q=65", b"41002:/ping?q=66"):
            reply.read.return_value = body
            with self.assertRaisesRegex(AssertionError, "incorrect backend"):
                work.request(client, 65)

    def test_multi_day_cycles(self):
        for hours in (24, 72):
            args = bench.parse(["--profile", f"{hours}h"])
            self.assertEqual(args.cycles * (args.duration + args.drain + args.idle), hours * 3600)
            self.assertEqual((args.sample_every, args.publish_every), (10, 60))
            self.assertEqual((args.rate, args.concurrency), (100, 2))
        self.assertEqual(bench.parse(["--profile", "quick", "--publish-every", "0"]).publish_every, 0)

    def test_profiles_never_accept_ambiguous_timings_or_nonfinite_limits(self):
        for argv in (
            ["--profile", "24h", "--duration", "1"], ["--profile", "72h", "--cycles", "9"],
            ["--profile", "quick", "--rate", "0"], ["--profile", "72h", "--stop-rss-mib", "inf"],
            ["--profile", "quick", "--max-idle-mib", "nan"], ["--profile", "quick", "--publish-every", "3"],
            ["--profile", "24h", "--publish-every", "0.2"],
            ["--max-idle-mib", "128"], ["--rate", "-1"],
        ):
            with self.subTest(argv=argv), contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                bench.parse(argv)

    def test_linux_descriptor_sampling_is_opt_in_and_preserves_the_high_water_mark(self):
        with patch.object(bench.sys, "platform", "linux"):
            monitor = bench.Monitor(bench.parse(["--profile", "quick", "--sample-fds"]))
        child, output = Mock(pid=982), io.StringIO()
        child.poll.return_value = None
        with patch.object(bench, "memory", return_value=14), contextlib.redirect_stderr(output), \
                patch.object(bench, "open_fds", side_effect=[12, 14, 42, 16]) as count:
            plain = bench.Monitor(bench.parse([]))
            plain.sample(child, "load")
            self.assertNotIn("lastOpenFds", plain.summary())
            for phase in ("baseline", "baseline", "load", "idle"):
                monitor.sample(child, phase)
        self.assertEqual(count.call_count, 4)
        count.assert_called_with(982)
        self.assertEqual([json.loads(p)["openFds"] for p in output.getvalue().splitlines()],
                         [12, 14, 42, 16])
        summary = monitor.summary()
        self.assertEqual((summary["baselineOpenFds"], summary["peakSampledOpenFds"],
                          summary["lastOpenFds"]), (14, 42, 16))

    def test_descriptor_sampling_does_not_silently_substitute_zero(self):
        with patch.object(bench.sys, "platform", "darwin"), contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit):
                bench.parse(["--sample-fds"])
        with patch.object(bench.sys, "platform", "linux"):
            monitor = bench.Monitor(bench.parse(["--sample-fds"]))
        child = Mock()
        child.poll.return_value = None
        with patch.object(bench, "memory", return_value=10), \
                patch.object(bench, "open_fds", side_effect=PermissionError):
            with self.assertRaises(PermissionError):
                monitor.sample(child, "idle")
        self.assertIsNone(monitor.summary()["lastOpenFds"])

    def test_monitor_stops_over_budget_and_reports_sample(self):
        args = bench.parse(["--profile", "quick", "--stop-rss-mib", "100"])
        monitor = bench.Monitor(args)
        output = io.StringIO()
        proc = Mock()
        proc.poll.return_value = None
        with patch.object(bench, "memory", return_value=101), contextlib.redirect_stderr(output):
            with self.assertRaisesRegex(AssertionError, "stop threshold"):
                monitor.sample(proc, "load")
        self.assertEqual(json.loads(output.getvalue())["rssMiB"], 101)
        self.assertEqual(monitor.summary()["peakSampledRssMiB"], 101)
        monitor.interrupt(signal.SIGINT, None)
        with self.assertRaises(InterruptedError):
            monitor.wait(0)


class Assessment(unittest.TestCase):
    def setUp(self):
        self.args = bench.parse(["--profile", "24h"])
        self.monitor = bench.Monitor(self.args)
        self.rows = [{"idleRssMiB": 20, "elapsedSeconds": 3600 * (i + 1),
                      "hotPublishes": 44, "successPerSecond": 95} for i in range(24)]

    def test_rehearsals_and_partial_runs_are_not_evidence_of_stability(self):
        for n in (0, 8, 9, 23):
            self.assertEqual(bench.assess(self.args, self.rows[:n], self.monitor)["status"], "incomplete")
        quick = bench.parse(["--profile", "quick"])
        result = bench.assess(quick, self.rows[:9], self.monitor)
        self.assertEqual(result["status"], "rehearsal")
        self.assertNotIn("medianSlopeMiBPerHour", result)

    def test_slope_ignores_outliers_and_warmup(self):
        for row in self.rows[:3]:
            row["idleRssMiB"] = 100
        self.rows[4]["idleRssMiB"] = 55
        self.rows[-2]["idleRssMiB"] = 57
        result = bench.assess(self.args, self.rows, self.monitor)
        self.assertEqual(result["status"], "within_limits")
        self.assertEqual((result["growthMiB"], result["medianSlopeMiBPerHour"]), (0, 0))

    def test_sustained_growth_and_limits(self):
        for i, row in enumerate(self.rows):
            row["idleRssMiB"] += i * 2
        result = bench.assess(self.args, self.rows, self.monitor)
        self.assertEqual(result["status"], "review")
        self.assertEqual((result["growthMiB"], result["medianSlopeMiBPerHour"]), (36, 2))
        self.assertCountEqual(result["flags"], ["idle_growth", "idle_limit"])

    def test_require_representative_traffic_and_sampling(self):
        self.rows[0].update(hotPublishes=1, successPerSecond=4)
        self.monitor.max_gap = 61
        result = bench.assess(self.args, self.rows, self.monitor)
        self.assertEqual(result["status"], "review")
        self.assertCountEqual(result["flags"], ["sampling_gap", "low_traffic", "low_publish_count"])

    def test_control_group_does_not_require_publishes(self):
        for row in self.rows:
            row["hotPublishes"] = 0
        self.args.publish_every = 0
        self.assertEqual(bench.assess(self.args, self.rows, self.monitor)["status"], "within_limits")


class OriginFixture(unittest.TestCase):
    def test_pool_snapshots_distinguish_absent_from_inconsistent_counts(self):
        admin = Mock()
        admin.call.return_value = {}
        self.assertIsNone(bench.pool_stats(admin))
        stats = dict(capacity=256, registered=256, reactors=8, created=500, evicted=244,
                     idleLimit=32, reserveCapacity=256, reserveInUse=8)
        admin.call.return_value = {"upstreamPools": stats}
        self.assertEqual(bench.pool_stats(admin), stats)
        for key, value in (("reactors", 257), ("created", 501), ("reserveInUse", 257),
                           ("capacity", 255), ("idleLimit", -1), ("evicted", True)):
            admin.call.return_value = {"upstreamPools": {**stats, key: value}}
            with self.subTest(key=key), self.assertRaises(AssertionError):
                bench.pool_stats(admin)

    def test_count_accepted_connections_not_requests(self):
        pool = bench.Origins()
        with pool.start(2) as ports:
            self.assertNotEqual(*ports)
            for port in ports:
                with contextlib.closing(bench.http.client.HTTPConnection(bench.LOCAL, port, timeout=5)) as conn:
                    for n in range(3):
                        conn.request("GET", f"/ping?q={n}")
                        reply = conn.getresponse()
                        self.assertEqual(reply.read(), f"{port}:/ping?q={n}".encode("ascii"))
            self.assertEqual(pool.connections, 2)

    def test_partial_startup_failure_shuts_down_bound_sockets(self):
        start = bench.asyncio.start_server
        opened = []

        async def bind_once(*args, **kwargs):
            if opened:
                raise OSError("fixture bind failure")
            opened.append(await start(*args, **kwargs))
            return opened[-1]

        with patch.object(bench.asyncio, "start_server", bind_once), self.assertRaisesRegex(OSError, "bind failure"):
            with bench.Origins().start(2):
                self.fail("startup should fail")
        self.assertFalse(opened[0].is_serving())


@unittest.skipUnless(os.environ.get("GATEPINE_TEST_BINARY"), "requires an isolated local test binary")
class LocalRun(unittest.TestCase):
    def test_independent_origins_verify_actual_replies_per_client(self):
        binary = Path(os.environ["GATEPINE_TEST_BINARY"]).resolve()
        cmd = [sys.executable, "-B", str(ROOT / "scripts/bench.py"), "--binary", str(binary),
               "--baseline-idle", "0", "--duration", "1", "--concurrency", "4", "--rate", "100",
               "--origins", "4", "--pool-keys", "512", "--pool-idle", "1", "--publish-every", "0.4", "--idle", "0.1"]
        report = subprocess.run(cmd, capture_output=True, timeout=45, text=True,
                                env=dict(os.environ, TOKIO_WORKER_THREADS="2", GATEPINE_POOL_IDLE="0"))
        self.assertEqual(report.returncode, 0, report.stdout)
        result = json.loads(report.stdout)
        first = result["cycles"][0]
        self.assertEqual((result["origins"], result["configuredWorkers"]), (4, 2))
        self.assertEqual((first["minOriginsPerClient"], first["originsHit"]), (4, 4))
        self.assertGreaterEqual(first["originConnectionsAdded"], 0)
        for sample in (result["baselineUpstreamPools"], first["upstreamPools"], first["idleUpstreamPools"]):
            self.assertEqual(sample["capacity"], 512)
            self.assertEqual((sample["idleLimit"], sample["reserveCapacity"], sample["reserveInUse"]), (1, 0, 0))
            self.assertEqual((sample["reactors"], sample["registered"], sample["evicted"]), (2, 8, 0))
        self.assertGreater(first["hotPublishes"], 0)
        self.assertEqual(result["gatewayRequests"], 1000 + first["requests"] + 4 * result["revision"])

    def test_short_run_checks_request_and_revision_totals(self):
        binary = Path(os.environ["GATEPINE_TEST_BINARY"]).resolve()
        cmd = [sys.executable, "-B", str(ROOT / "scripts/bench.py"), "--binary", str(binary),
               "--baseline-idle", "0", "--duration", "1.0", "--concurrency", "2", "--rate", "100",
               "--publish-every", "0.25", "--idle", "0.1"]
        report = subprocess.run(cmd, capture_output=True, timeout=45, text=True)
        self.assertEqual(report.returncode, 0, report.stdout)
        result = json.loads(report.stdout)
        self.assertTrue(result["ok"])
        first = result["cycles"][0]
        self.assertGreater(first["hotPublishes"], 0)
        self.assertEqual(result["revision"], first["hotPublishes"] + 1)
        self.assertEqual(result["gatewayErrors"], 0)
        self.assertEqual(result["gatewayRequests"], 1000 + first["requests"] + 2 * result["revision"])

    def test_termination_during_load_reclaims_temporary_instance(self):
        with tempfile.TemporaryDirectory(prefix="gatepine-check-cleanup-") as tmp:
            binary = Path(os.environ["GATEPINE_TEST_BINARY"]).resolve()
            cmd = [sys.executable, "-B", str(ROOT / "scripts/bench.py"), "--profile", "quick",
                   "--binary", str(binary)]
            with subprocess.Popen(cmd, env=dict(os.environ, TMPDIR=tmp), stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE, text=True) as proc:
                try:
                    samples = 0
                    while select.select([proc.stderr], [], [], 30)[0]:
                        line = proc.stderr.readline()
                        self.assertTrue(line, "soak process exited before load")
                        if json.loads(line).get("phase") == "load":
                            samples += 1
                            if samples >= 2:
                                break
                    else:
                        self.fail("did not observe a load sample")
                    self.assertTrue(list(Path(tmp).glob("gatepine-bench-*")))
                finally:
                    proc.terminate()
                    out, _ = proc.communicate(timeout=40)
            self.assertEqual(proc.returncode, 128 + signal.SIGTERM)
            result = json.loads(out)
            self.assertFalse(result["ok"])
            self.assertEqual(result["assessment"]["status"], "incomplete")
            self.assertEqual(result["error"], "SIGTERM")
            self.assertFalse(list(Path(tmp).glob("gatepine-bench-*")))


if __name__ == "__main__":
    unittest.main()
