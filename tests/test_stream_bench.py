"""SSE lifetime invariants, including the optional unobserved proxy control."""
import asyncio
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts import stream_bench as bench  # noqa: E402


class Limits(unittest.TestCase):
    def test_defaults_and_bounds(self):
        args = bench.parse([])
        self.assertEqual((args.streams, args.duration, args.cycles), (32, 180, 1))
        args = bench.parse(["--quick", "--streams", "128"])
        self.assertEqual((args.streams, args.duration), (128, 2))
        self.assertEqual(bench.MODES, ("chat", "responses", "passthrough"))
        self.assertEqual(bench.parse(["--mode", "raw", "--head-kib", "63"]).mode, "raw")
        self.assertEqual(bench.parse(["--mode", "responses", "--head-kib", "255"]).head_kib, 255)
        self.assertEqual(bench.parse(["--cycles", "20"]).cycles, 20)
        for invalid in (["--streams", "0"], ["--streams", "129"], ["--duration", "1"],
                        ["--duration", "3601"], ["--quick", "--duration", "2"],
                        ["--cycles", "0"], ["--cycles", "21"], ["--stop-open-fds", "0"],
                        ["--stop-rss-mib", "0"], ["--head-kib", "64"],
                        ["--mode", "raw", "--head-kib", "64"], ["--mode", "passthrough", "--head-kib", "64"],
                        ["--mode", "chat", "--head-kib", "256"], ["--idle", "-1"]):
            with self.subTest(invalid=invalid), contextlib.redirect_stderr(io.StringIO()), \
                    self.assertRaises(SystemExit):
                bench.parse(invalid)

    def test_descriptor_threshold_requires_linux(self):
        options = ["--stop-open-fds", "300"]
        with patch.object(sys, "platform", "linux"):
            self.assertEqual(bench.parse(options).stop_open_fds, 300)
        with patch.object(sys, "platform", "darwin"), contextlib.redirect_stderr(io.StringIO()), \
                self.assertRaises(SystemExit):
            bench.parse(options)

    def test_long_campaign_refreshes_session_between_rounds(self):
        with patch.object(bench.subprocess, "Popen") as start, patch.object(bench, "Admin") as factory, \
                patch.object(bench.time, "monotonic", return_value=50) as clock:
            start.return_value.poll.side_effect = [None, 0]
            admin = factory.return_value
            admin.call.return_value = {"initialized": False, "version": "test"}
            admin.session.side_effect = ["first", "second"]
            with bench.gateway("gatepine", ".", 8080, 8, "fixture", Mock()) as child:
                _, current, _ = child
                self.assertEqual(current(), "first")
                clock.return_value += 8 * 3600
                self.assertEqual(current(), "second")
                self.assertEqual(current(), "second")
            self.assertEqual(admin.session.call_count, 2)
            first, second = admin.session.call_args_list
            self.assertEqual(first.args, second.args)
            self.assertTrue(first.kwargs["bootstrap"])
            self.assertNotIn("bootstrap", second.kwargs)

    def test_every_origin_is_loopback_and_only_translated_routes_enable_ai(self):
        for mode in (*bench.MODES, bench.RAW):
            cfg = bench.config(8021, 8022, mode, 128, True)
            self.assertEqual(cfg["listeners"][0]["bind"], "127.0.0.1")
            self.assertEqual(cfg["services"][0]["endpoints"], [{"host": "127.0.0.1", "port": 8022}])
            self.assertEqual(cfg["routes"][1]["redirect"], "/after")
            self.assertEqual(cfg["services"][0]["llm"], mode == "passthrough")
            if mode in ("passthrough", "raw"):
                self.assertNotIn("aiTargets", cfg)
                self.assertNotIn("policies", cfg)
                self.assertEqual(cfg["routes"][0]["action"], "proxy")
            else:
                self.assertEqual(cfg["aiTargets"][0]["task"], mode)
                self.assertEqual(cfg["aiTargets"][0]["maxConcurrency"], 128)
                self.assertEqual(cfg["policies"][0]["apiKeyEnv"], bench.KEY)

    def test_raw_and_observed_configurations_only_differ_in_one_flag(self):
        for swapped in (False, True):
            raw = bench.config(8021, 8022, "raw", 128, swapped)
            observed = bench.config(8021, 8022, "passthrough", 128, swapped)
            raw["services"][0]["llm"] = True
            self.assertEqual(raw, observed)
        self.assertEqual(bench.request_body("raw", "0008"), bench.request_body("passthrough", "0008"))
        self.assertEqual(bench.delta("raw", "松"), bench.delta("passthrough", "松"))
        self.assertEqual(bench.ending("raw"), bench.ending("passthrough"))


class Framing(unittest.IsolatedAsyncioTestCase):
    async def decode(self, parts):
        reader = asyncio.StreamReader()
        for piece in parts:
            reader.feed_data(bench.chunk(piece))
        reader.feed_data(b"0\r\n\r\n")
        reader.feed_eof()
        traffic = {"bytesOut": 0}
        got = [frame async for frame in bench.events(reader, b"\r\n\r\n", traffic)]
        self.assertEqual(traffic["bytesOut"], sum(map(len, parts)))
        return got

    async def test_split_utf8_and_usage_with_multiple_events_per_http_chunk(self):
        first = bench.delta("chat", "松" + "x" * (248 * 1024))
        tail = bench.ending("chat")
        parts = [bench.HEARTBEAT, first, tail, bench.DONE]
        split = first.index("松".encode()) + 1
        got = await self.decode([parts[0] + first[:split], first[split:-1],
                                 first[-1:] + tail[:20], tail[20:] + parts[-1]])
        self.assertEqual(got, parts)

    async def test_fail_instead_of_silently_ignoring_oversize_or_truncated_frames(self):
        for raw in (b"data: partial\r\n", b"x" * bench.MAX_EVENT + b"\r\n\r\n"):
            with self.assertRaises(AssertionError):
                await self.decode([raw])

    async def test_first_byte_is_observed_once_before_the_event_completes(self):
        reader = asyncio.StreamReader()
        seen = asyncio.Event()
        first = Mock(side_effect=seen.set)
        frames = bench.events(reader, b"\r\n\r\n", first_byte=first)
        reader.feed_data(b"4\r\nd")
        pending = asyncio.create_task(frames.__anext__())
        await asyncio.wait_for(seen.wait(), 2)
        self.assertFalse(pending.done())
        reader.feed_data(b"ata\r\n" + bench.chunk(b": ok\r\n\r\n" + bench.DONE) + b"0\r\n\r\n")
        reader.feed_eof()
        self.assertEqual(await pending, b"data: ok\r\n\r\n")
        self.assertEqual([frame async for frame in frames], [bench.DONE])
        first.assert_called_once_with()

    def test_rewritten_alias_and_event_sequence_are_mandatory(self):
        raw = (b'event: response.output_text.delta\ndata: {"type":"response.output_text.delta",'
               b'"delta":"value","sequence_number":3}\n\n')
        self.assertEqual(bench.translated(raw, "responses", 3), "value")
        with self.assertRaisesRegex(AssertionError, "sequence"):
            bench.translated(raw, "responses", 4)
        with self.assertRaisesRegex(AssertionError, "alias"):
            bench.translated(b'data: {"model":"local-model","choices":[]}\n\n', "chat", 0)


class Totals(unittest.TestCase):
    def setUp(self):
        row = {"requests": 8, "errors": 1, "usageSamples": 7, "inputTokens": 77, "outputTokens": 49}
        self.metrics = {"requests": 9, "errors": 1, "active": 0, "connections": {"active": 0},
                        "llm": dict(row, streams=8),
                        "ai": {"targets": [dict(row, active=0, limited=0)]}}

    def test_legacy_fields_and_cancellations(self):
        self.assertEqual(bench.accounting(self.metrics, "chat", 8, 1, True)["usageSamples"], 7)
        self.metrics["llm"].update(activeStreams=0, peakStreams=8, completedStreams=7,
                                   cancelledStreams=1, failedStreams=0, usageUnknown=1,
                                   firstContentSamples=8)
        self.assertEqual(bench.accounting(self.metrics, "responses", 8, 1, True)["usageUnknown"], 1)
        self.metrics["llm"]["cancelledStreams"] = 0
        with self.assertRaisesRegex(AssertionError, "cancelledStreams"):
            bench.accounting(self.metrics, "responses", 8, 1, True)

    def test_overcounted_usage_or_abandoned_lease_fails(self):
        row = self.metrics["ai"]["targets"][0]
        row["inputTokens"] += 11
        with self.assertRaisesRegex(AssertionError, "inputTokens"):
            bench.accounting(self.metrics, "chat", 8, 1, True)
        row["active"] = 1
        with self.assertRaisesRegex(AssertionError, "active"):
            bench.accounting(self.metrics, "chat", 8, 1, True)

    def test_raw_absence_of_model_metrics_does_not_bypass_gateway_checks(self):
        traffic = {"bytesIn": 700, "bytesOut": 4000}
        metrics = {"requests": 9, "errors": 1, "active": 0, "connections": {"active": 0},
                   "bytesIn": 700, "bytesOut": 4004}

        def verify(**changes):
            return bench.accounting(dict(metrics, **changes), "raw", 8, 1, True, 1, traffic, 4)

        self.assertIsNone(verify())
        for changes in ({"llm": {}}, {"ai": {"targets": []}}, {"bytesIn": 699}, {"bytesOut": 4000},
                        {"connections": {"active": 1}}, {"active": 1}, {"errors": 0}, {"requests": 8}):
            with self.subTest(changes=changes), self.assertRaises(AssertionError):
                verify(**changes)

    def test_cumulative_bytes_and_peak_concurrency_are_independent(self):
        traffic = {"bytesIn": 1800, "bytesOut": 78500}
        for row in (self.metrics, self.metrics["llm"], self.metrics["ai"]["targets"][0]):
            for key, value in row.items():
                if isinstance(value, int):
                    row[key] = value * 2
        self.metrics["llm"].update(traffic, peakStreams=8, activeStreams=0, completedStreams=14,
                                   cancelledStreams=2, firstContentSamples=16)
        self.metrics.update(bytesIn=1800, bytesOut=78504)

        def check():
            return bench.accounting(self.metrics, "chat", 8, 1, True, 2, traffic, 4)

        self.assertEqual(check()["inputTokens"], 154)
        self.metrics["llm"]["peakStreams"] = 16
        with self.assertRaisesRegex(AssertionError, "peakStreams"):
            check()
        self.metrics["llm"]["peakStreams"] = 8
        self.metrics["llm"]["bytesIn"] -= 1
        with self.assertRaisesRegex(AssertionError, "LLM bytesIn"):
            check()
        self.metrics["llm"]["bytesIn"] += 1
        self.metrics["bytesOut"] -= 4
        with self.assertRaisesRegex(AssertionError, "gateway bytesOut"):
            check()

    def test_skip_warmup_and_require_disjoint_median_windows(self):
        rows = [{"mode": "chat", "phases": {"idle": {"rssMiB": rss, "openFds": fds}},
                 "peakSampledRssMiB": 111 + i, "peakOpenFds": 34 + i}
                for i, (rss, fds) in enumerate(zip([90, 32, 57, 34, 43, 46, 38],
                                                   [12, 13, 14, 13, 15, 16, 16]))]
        self.assertIsNone(bench.summary(rows[:-1])["postWarmup"])
        summary = bench.summary(rows)
        self.assertEqual(summary["idleOpenFds"], [12, 13, 14, 13, 15, 16, 16])
        self.assertEqual(summary["peakOpenFds"], 40)
        self.assertEqual(summary["postWarmup"]["openFds"]["delta"], 3)
        self.assertEqual(summary["postWarmup"]["rssMiB"],
                         {"earlyMedian": 34, "lateMedian": 43, "delta": 9})
        for row in rows:
            row["phases"]["idle"].pop("openFds")
            row["peakOpenFds"] = None
        summary = bench.summary(rows)
        self.assertIsNone(summary["idleOpenFds"])
        self.assertIsNone(summary["peakOpenFds"])
        self.assertIsNone(summary["postWarmup"]["openFds"])


@unittest.skipUnless(os.environ.get("GATEPINE_TEST_BINARY"), "set GATEPINE_TEST_BINARY for gateway tests")
class LocalGateway(unittest.TestCase):
    def run_fixture(self, *options):
        binary = Path(os.environ["GATEPINE_TEST_BINARY"]).resolve()
        cmd = [sys.executable, "-B", str(ROOT / "scripts/stream_bench.py"),
               "--binary", str(binary), "--quick", "--idle", "0", *options]
        with tempfile.TemporaryDirectory() as folder:
            env = dict(os.environ, TMPDIR=folder, GATEPINE_AI_MAX_INFLIGHT="invalid-host-value")
            with subprocess.Popen(cmd, env=env, cwd=folder, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE, text=True) as proc:
                try:
                    out, err = proc.communicate(timeout=90)
                except subprocess.TimeoutExpired:
                    proc.terminate()
                    proc.communicate(timeout=40)
                    raise
            self.assertFalse(list(Path(folder).glob("gatepine-stream-*")))
        return proc.returncode, json.loads(out), [json.loads(line) for line in err.splitlines()]

    def test_all_modes_with_live_cutover_and_cancellation(self):
        rc, result, samples = self.run_fixture()
        self.assertEqual(rc, 0, result.get("error"))
        self.assertTrue(result["ok"])
        self.assertEqual([row["mode"] for row in result["runs"]], list(bench.MODES))
        for row in result["runs"]:
            self.assertEqual((row["revision"], row["cancelled"], row["completed"]), (2, 1, 7))
            if row["mode"] == "passthrough":
                self.assertEqual(row["proxyTiming"]["firstByteMs"]["count"], 8)
                self.assertEqual(row["proxyTiming"]["terminalByteMs"]["count"], 7)
            else:
                self.assertNotIn("proxyTiming", row)
            self.assertEqual(row["samples"], sum(s["mode"] == row["mode"] for s in samples))
            for stage, active in (("baseline", 0), ("admitted", 8), ("head", 8), ("midpoint", 8),
                                  ("beforeCancel", 8), ("afterCancel", 7), ("beforeTerminal", 7),
                                  ("drained", 0), ("idle", 0)):
                self.assertEqual(row["phases"][stage]["active"], active)
            if sys.platform.startswith("linux"):
                self.assertGreater(row["peakOpenFds"], row["phases"]["idle"]["openFds"])

    def test_threshold_stops_and_cleans_up_failed_run(self):
        rc, result, samples = self.run_fixture("--mode", "chat", "--stop-rss-mib", "1")
        self.assertEqual(rc, 1)
        self.assertFalse(result["ok"])
        self.assertIn("stop threshold", result["error"])
        self.assertEqual(samples[-1]["phase"], "baseline")

    def test_raw_proxy_lifetime_and_byte_counts_during_hot_updates(self):
        rc, result, samples = self.run_fixture("--mode", "raw", "--cycles", "2")
        self.assertEqual(rc, 0, result.get("error"))
        self.assertTrue(all("activeStreams" not in s for s in samples))
        for n, row in enumerate(result["runs"], 1):
            self.assertEqual((row["mode"], row["headKiB"], row["revision"]), ("raw", 60, n + 1))
            self.assertIsNone(row["llm"])
            self.assertEqual((row["slowReaders"], row["cancelled"], row["completed"]), (1, 1, 7))
            for phase, active in (("head", 8), ("afterCancel", 7), ("drained", 0), ("idle", 0)):
                self.assertEqual(row["phases"][phase]["active"], active)
            for key, count in (("firstByteMs", 8), ("terminalByteMs", 7)):
                values = row["proxyTiming"][key]
                self.assertEqual(values["count"], count)
                self.assertGreaterEqual(values["max"], values["median"])
                self.assertGreaterEqual(values["median"], 0)
            self.assertGreater(row["traffic"]["bytesOut"], 8 * 60 * 1024)
            self.assertGreater(row["traffic"]["bytesIn"], 0)
        self.assertEqual(result["runs"][0]["traffic"], result["runs"][1]["traffic"])

    @unittest.skipUnless(sys.platform.startswith("linux"), "requires Linux /proc")
    def test_descriptor_ceiling_stops_before_load(self):
        rc, result, samples = self.run_fixture("--mode", "chat", "--stop-open-fds", "1")
        self.assertEqual(rc, 1)
        self.assertIn("open FDs", result["error"])
        self.assertEqual((result["cycle"], samples[-1]["phase"]), (1, "baseline"))

    def test_cycles_keep_one_revision_history_and_accounting_context(self):
        for mode, extra in (("responses", []), ("passthrough", ["--steady"])):
            with self.subTest(mode=mode):
                rc, result, samples = self.run_fixture("--mode", mode, "--cycles", "2", *extra)
                self.assertEqual(rc, 0, result.get("error"))
                first, last = result["runs"]
                self.assertEqual([first["cycle"], last["cycle"]], [1, 2])
                self.assertEqual(last["phases"]["baseline"]["revision"], first["revision"])
                self.assertEqual(last["revision"], 1 if extra else 3)
                self.assertEqual(last["llm"]["requests"], 16)
                self.assertEqual(last["llm"]["usageSamples"], 16 if extra else 14)
                self.assertEqual(last["samples"], sum(s["cycle"] == 2 for s in samples))
                for key in ("bytesIn", "bytesOut"):
                    self.assertGreater(last["traffic"][key], 0)
                    self.assertEqual(last["llm"][key], first["traffic"][key] + last["traffic"][key])
                    self.assertEqual(last["phases"]["baseline"][key], first["phases"]["idle"][key])
                summary, = result["summaries"]
                self.assertEqual(summary["cycles"], 2)
                self.assertEqual(summary["idleRssMiB"],
                                 [row["phases"]["idle"]["rssMiB"] for row in (first, last)])


if __name__ == "__main__":
    unittest.main()
