"""Offline checks. All filesystem changes are confined to throwaway SQLite fixtures."""
import contextlib
from datetime import datetime, timezone
import io
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import MagicMock, call, patch

if __package__:
    from . import hourly_window as probe
else:
    import hourly_window as probe

ANCHOR = int(datetime(2026, 12, 31, 23, tzinfo=timezone.utc).timestamp() // 3600)
FLOOR = ANCHOR - 744


def summary(count):
    return dict(requests=count, errors=0, httpSamples=count, bytesIn=0, bytesOut=count * 13)


def report(hours=744, end=ANCHOR, cutoff=FLOOR, real=(3,), failures=0, status="ready", stamp="a"):
    rows = []
    for hour in range(end - hours + 1, end + 1):
        when = datetime.fromtimestamp(hour * 3600, timezone.utc)
        item = dict(time=when.isoformat(), state="missing", observedMinutes=0, completeMinutes=0, summary=None)
        if cutoff <= hour < ANCHOR:
            n = 72000 + hour % 4096
            data = dict(requests=n, errors=hour % 17, bytesIn=n * 320, bytesOut=n * 4096, httpSamples=n,
                        httpP95Ms=1, httpP99Ms=5, httpAvgMs=1 + 4 * (n // 20) / n)
            item.update(state="complete", observedMinutes=60, completeMinutes=60, summary=data)
        if ANCHOR <= hour < ANCHOR + len(real):
            item.update(state="partial", observedMinutes=2, completeMinutes=1, summary=summary(real[hour - ANCHOR]))
        rows.append(item)
    return dict(enabled=True, retentionHours=hours, updatedAt=stamp, status=status, writeFailures=failures,
                clockSkews=0, droppedMinutes=0, series=rows)


def database(data):
    path = data / "metrics-hourly.db"
    blank = dict(observed=1, complete=0, requests=0, errors=0, counts=[0]*21, bytes_in=0, bytes_out=0)
    with contextlib.closing(sqlite3.connect(path)) as db, db:
        db.executescript("""PRAGMA page_size=4096;
                            PRAGMA application_id=0x47504831;
                            PRAGMA user_version=1;
                            CREATE TABLE hours (hour INTEGER PRIMARY KEY, payload BLOB NOT NULL);""")
        db.execute("INSERT INTO hours VALUES(?,?)", (ANCHOR, json.dumps(blank).encode()))
    return path


class WindowTests(unittest.TestCase):
    def test_no_existing_data_dir_process_or_remote_target_arguments(self):
        args = probe.arguments(["--cross-midnight", "--rate", "10"])
        self.assertTrue(args.cross_midnight)
        self.assertFalse(args.limit_write)
        for flags in ("--pid 1", "--data-dir .", "--server example.test", "--password fake",
                      "--rate 0", "--rate 101", "--duration 74", "--duration 901", "--limit"):
            with self.subTest(flags=flags), contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                probe.arguments(flags.split())

    def test_offline_fixture_has_744_finished_hours_and_valid_histograms(self):
        with tempfile.TemporaryDirectory() as folder:
            data = Path(folder).resolve()
            path = database(data)
            info = probe.seed(data, ANCHOR)
            self.assertEqual(info["hours"], 744)
            self.assertLess(info["mainBytes"], 4 * 1024 * 1024)
            with contextlib.closing(sqlite3.connect(path)) as db, db:
                rows = db.execute("SELECT hour, payload FROM hours ORDER BY hour").fetchall()
                self.assertEqual([k for k, _ in rows], list(range(FLOOR, ANCHOR)))
                for _, blob in rows:
                    row = json.loads(blob)
                    self.assertEqual(len(row["counts"]), 21)
                    self.assertEqual(sum(row["counts"]), row["requests"])
                    self.assertEqual(row["complete"], (1 << 60) - 1)
                    self.assertLessEqual(len(blob), 1024)
                db.execute("INSERT INTO hours VALUES(?,?)", (ANCHOR, b"real"))
            with self.assertRaisesRegex(AssertionError, "physical window"):
                probe.retained_floor(data, 744, ANCHOR)
            with contextlib.closing(sqlite3.connect(path)) as db, db:
                db.execute("DELETE FROM hours WHERE hour < ?", (ANCHOR - 48,))
            self.assertEqual(probe.retained_floor(data, 49, ANCHOR), ANCHOR - 48)

    def test_reject_unknown_or_previously_used_archive_without_replacement(self):
        for statement in ("PRAGMA user_version=2", "PRAGMA application_id=1",
                          "UPDATE hours SET payload=?", "DELETE FROM hours"):
            with self.subTest(statement=statement), tempfile.TemporaryDirectory() as folder:
                data = Path(folder).resolve()
                path = database(data)
                with contextlib.closing(sqlite3.connect(path)) as db, db:
                    db.execute(statement, (json.dumps(probe.fixture(1)).encode(),) if "?" in statement else ())
                before = path.read_bytes()
                with self.assertRaises(AssertionError):
                    probe.seed(data, ANCHOR)
                self.assertEqual(path.read_bytes(), before)

    def test_midnight_and_shrink_never_count_synthetic_hours_as_live_or_resurrect_deleted_hours(self):
        early = probe.inspect(report(), 744, ANCHOR, FLOOR)
        self.assertEqual(early["syntheticHours"], 743)
        for hours, cutoff, populated in ((744, FLOOR, 742), (49, FLOOR, 47), (744, ANCHOR-47, 47)):
            data = report(hours, ANCHOR + 1, cutoff, real=(3, 5))
            result = probe.inspect(data, hours, ANCHOR, cutoff)
            self.assertEqual(result["syntheticHours"], populated)
            self.assertEqual(result["real"], summary(8))
            self.assertEqual(list(result["realRequestsByHour"].values()), [3, 5])
        with self.assertRaisesRegex(AssertionError, "expired hour"):
            probe.inspect(report(), 744, ANCHOR, ANCHOR - 48)

    def test_malformed_hour_latency_real_coverage_and_diagnostics_fail(self):
        for change in ("time", "httpAvgMs", "httpP99Ms", "bytesOut", "completeMinutes", "droppedMinutes"):
            data = report(49)
            if change == "time":
                data["series"][1]["time"] = data["series"][0]["time"]
            elif change in ("httpAvgMs", "httpP99Ms"):
                data["series"][1]["summary"][change] = 8
            elif change == "bytesOut":
                data["series"][-1]["summary"][change] += 1
            elif change == "completeMinutes":
                data["series"][-1][change] = 3
            else:
                data[change] = 1
            with self.subTest(change=change), self.assertRaises(AssertionError):
                probe.inspect(data, 49, ANCHOR, FLOOR)

    def test_limit_is_refused_without_ignored_signal_and_restored_even_when_interrupted(self):
        proc = MagicMock(pid=1357)
        proc.poll.return_value = None
        resource = probe.resource
        flag = 1 << (probe.signal.SIGXFSZ - 1)
        with patch.object(Path, "read_text", return_value="SigIgn: 0") as state, \
                patch.object(resource, "prlimit", create=True, return_value=(12345, 98765)) as limit:
            with self.assertRaisesRegex(AssertionError, "SIGXFSZ"), probe.limited(proc):
                self.fail("signal guard bypassed")
            limit.assert_not_called()
            state.return_value = f"SigIgn:\t{flag:x}\n"
            with self.assertRaises(InterruptedError), probe.limited(proc):
                raise InterruptedError()
            pid = proc.pid, resource.RLIMIT_FSIZE
            self.assertEqual(limit.call_args_list, [call(*pid), call(*pid, (0, 98765)),
                                                   call(*pid, (12345, 98765)), call(*pid)])

    def test_recovery_requires_retained_failures_and_exact_pending_traffic(self):
        for update in (dict(), dict(real=(4,)), dict(real=(6,)), dict(stamp="a"), dict(failures=0)):
            expected = dict(real=(5,), failures=1, stamp="b")
            expected.update(update)
            sequence = [report(), report(failures=1, status="degraded"), report(**expected)]
            with self.subTest(update=update), patch.object(probe, "limited"), \
                    patch.object(probe, "wait_report", side_effect=sequence), \
                    patch.object(probe.cost.smoke, "fetch", return_value=({}, probe.BODY)), \
                    patch.object(probe.cost, "live", return_value=summary(2)):
                args = None, None, None, ANCHOR, MagicMock(), {}
                if update:
                    with self.assertRaises(AssertionError):
                        probe.write_recovery(*args)
                else:
                    self.assertEqual(probe.write_recovery(*args)["real"], summary(5))


if __name__ == "__main__":
    unittest.main()
