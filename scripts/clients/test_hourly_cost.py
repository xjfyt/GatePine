"""Pure checks for the GP-18 client. No network, clock changes, subprocesses or databases."""
import contextlib
from datetime import datetime, timedelta, timezone
import io
from types import SimpleNamespace
import unittest
from unittest.mock import MagicMock, patch

if __package__:
    from . import hourly_cost as probe
else:
    import hourly_cost as probe


def report(hours, counts=()):
    end = datetime(2027, 1, 1, tzinfo=timezone.utc)
    rows = []
    for offset, count in enumerate([None] * (hours - len(counts)) + list(counts)):
        instant = end - timedelta(hours=hours - offset - 1)
        totals = None if count is None else dict(requests=count, errors=0, httpSamples=count,
                                                 bytesIn=0, bytesOut=13 * count)
        rows.append(dict(time=instant.isoformat(), state="partial" if totals else "missing",
                         observedMinutes=int(totals is not None), completeMinutes=0, summary=totals))
    return dict(enabled=bool(hours), retentionHours=hours, status="ready" if hours else "disabled",
                updatedAt=end.isoformat() if hours else None, series=rows,
                writeFailures=0, clockSkews=0, droppedMinutes=0)


class ProbeTests(unittest.TestCase):
    def test_isolated_child_closed_on_measurement_failure(self):
        with patch.dict(probe.os.environ, {"GATEPINE_DATA_DIR": "unrelated"}, clear=True), \
                patch.object(probe.subprocess, "Popen") as spawn, patch.object(probe.smoke, "Admin") as guest:
            proc = spawn.return_value
            proc.poll.return_value = None
            proc.wait.return_value = 0
            guest.return_value.call.return_value = {"initialized": False, "version": "test"}
            with self.assertRaisesRegex(RuntimeError, "measurement"):
                with probe.instance("binary", "fresh", {"admin": 1234}, 49, "synthetic", False, MagicMock()):
                    raise RuntimeError("measurement")
            self.assertEqual(spawn.call_args.args[0], ["binary", "--data-dir", "fresh", "--admin",
                                                       "127.0.0.1:1234", "--metrics-history-hours", "49"])
            self.assertNotIn("GATEPINE_DATA_DIR", spawn.call_args.kwargs["env"])
            proc.send_signal.assert_called_once_with(probe.signal.SIGINT)
            proc.wait.assert_called_once_with(timeout=15)
            proc.kill.assert_not_called()

    def test_bounded_local_options(self):
        self.assertEqual(probe.arguments(["--hours", "744", "0", "49"]).hours, [744, 0, 49])
        self.assertTrue(probe.arguments(["--hours", "49", "--cross-hour"]).cross_hour)
        for args in ("--cross-hour", "--hours 49 49", "--hours 1", "--rate 0", "--rate 101",
                     "--duration 74", "--duration 901", "--server http://example.invalid"):
            with self.subTest(args=args), contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                probe.arguments(args.split())

    def test_non_overlapping_slices_at_minute_and_hour_edges(self):
        for t, phase in [(54.999, "steady"), (55, "minuteEdge"), (60, "minuteEdge"),
                         (65, "steady"), (3595, "hourEdge"), (3604.99, "hourEdge"), (3605, "steady")]:
            self.assertEqual(probe.phase(t), phase)
        values = [(.001, .002)] * 99 + [(.007, .090), None]
        result = probe.latency(values)
        self.assertEqual((result["planned"], result["success"], result["notDispatched"]), (101, 100, 1))
        self.assertEqual(result["scheduledP99Ms"], 2)
        self.assertEqual(result["dispatchLagP99Ms"], 1)
        self.assertNotIn("scheduledP99Ms", probe.latency([]))

    def test_disabled_empty_and_observed_zero_are_distinct(self):
        self.assertEqual(probe.summarize(report(0), 0)["status"], "disabled")
        self.assertEqual(probe.summarize(report(744), 744)["observed"], [])
        history = probe.summarize(report(49, (4, 0)), 49)
        self.assertEqual(history["totals"]["requests"], 4)
        self.assertEqual(len(history["observed"]), 2)

    def test_diagnostics_bad_coverage_and_duplicate_hour_rejected(self):
        for field, value in (("retentionHours", 744), ("writeFailures", 1), ("clockSkews", 1),
                             ("droppedMinutes", 1), ("status", "degraded"), ("updatedAt", None)):
            with self.subTest(field=field), self.assertRaises(AssertionError):
                probe.summarize({**report(49), field: value}, 49)
        for field, value in (("state", "missing"), ("summary", None), ("completeMinutes", 2),
                             ("time", report(49)["series"][-2]["time"])):
            item = report(49, (7,))
            item["series"][-1][field] = value
            with self.subTest(field=field), self.assertRaises(AssertionError):
                probe.summarize(item, 49)

    def test_restart_requires_natural_commit_and_known_totals(self):
        initial = probe.summarize(report(49), 49)
        before = probe.summarize(report(49, (18, None)), 49)
        before["updatedAt"] = "2027-01-01T00:01:00Z"
        after = probe.summarize(report(49, (18, 7)), 49)
        run = dict(hours=49, planned=25, success=25, initial=initial, beforeStop=before,
                   afterRestart=after, live=after["totals"],
                   slices={"minuteEdge": {"success": 0}, "hourEdge": {"success": 10}})
        probe.reconcile(run, True)
        for change in ({"success": 24}, {"beforeStop": initial},
                       {"afterRestart": probe.summarize(report(49, (18, 6)), 49)},
                       {"afterRestart": probe.summarize(report(49, (17, 8)), 49)},
                       {"afterRestart": probe.summarize(report(49, (25, 0)), 49)},
                       {"live": {**after["totals"], "bytesOut": 1}}):
            with self.subTest(change=change), self.assertRaises(AssertionError):
                probe.reconcile({**run, **change}, True)

    def test_storage_bound_only_applies_to_main_file(self):
        def sizes(hours, *lengths):
            data = MagicMock()
            data.__truediv__.return_value.stat.side_effect = [
                FileNotFoundError() if n is None else SimpleNamespace(st_size=n) for n in lengths]
            return probe.sizes(data, hours)
        self.assertEqual(sizes(0, None, None)["mainBytes"], 0)
        self.assertEqual(sizes(49, probe.LIMIT, 100)["combinedBytes"], probe.LIMIT + 100)
        for args in ((49, probe.LIMIT + 1, None), (0, 0), (0, None, 0), (49, None, None)):
            with self.subTest(args=args), self.assertRaises(AssertionError):
                sizes(*args)

    def test_resource_deltas_and_joint_peak(self):
        samples = [dict(time=1, rssMiB=2, mainBytes=100, journalBytes=50, combinedBytes=150),
                   dict(time=3, rssMiB=3, mainBytes=125, journalBytes=0, combinedBytes=125)]
        missing = probe.resources(samples, 10)
        self.assertIsNone(missing["cpuSeconds"])
        self.assertIsNone(missing["openFds"])
        self.assertEqual(missing["combinedBytes"]["peak"], 150)
        for sample, cpu in zip(samples, (10.0, 10.5)):
            sample["processCpuSeconds"] = cpu
        result = probe.resources(samples, 10)
        self.assertEqual(result["cpuPercent"], 25)
        self.assertEqual(result["cpuUsPerResponse"], 50000)

    def test_cpu_slice_excludes_intervening_steady_time(self):
        points = [dict(time=t, processCpuSeconds=cpu, rssMiB=rss)
                  for t, cpu, rss in [(55, 0, 2), (65, 1, 3), (115, 26, 8), (125, 29, 5)]]
        result = probe.slices({k: [] for k in probe.PHASES}, points, 0)
        edges = result["minuteEdge"]["resources"]
        self.assertEqual(edges["sampledSeconds"], 20)
        self.assertEqual(edges["cpuPercent"], 20)
        self.assertEqual(edges["sampledPeaks"]["rssMiB"], 5)
        self.assertEqual(result["steady"]["resources"]["cpuPercent"], 50)
        self.assertNotIn("resources", result["hourEdge"])


if __name__ == "__main__":
    unittest.main()
