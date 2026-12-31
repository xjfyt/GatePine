"""SSE lifetime benchmark invariants, with an optional three-mode binary run."""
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

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts import stream_bench as bench  # noqa: E402


class Limits(unittest.TestCase):
    def test_defaults_and_bounds(self):
        args = bench.parse([])
        self.assertEqual((args.streams, args.duration), (32, 180))
        args = bench.parse(["--quick", "--streams", "128"])
        self.assertEqual((args.streams, args.duration), (128, 2))
        self.assertEqual(bench.parse(["--mode", "responses", "--head-kib", "255"]).head_kib, 255)
        for invalid in (["--streams", "0"], ["--streams", "129"], ["--duration", "1"],
                        ["--duration", "3601"], ["--quick", "--duration", "2"],
                        ["--stop-rss-mib", "0"], ["--head-kib", "64"],
                        ["--mode", "chat", "--head-kib", "256"], ["--idle", "-1"]):
            with self.subTest(invalid=invalid), contextlib.redirect_stderr(io.StringIO()), \
                    self.assertRaises(SystemExit):
                bench.parse(invalid)

    def test_every_origin_is_loopback_and_only_translated_routes_enable_ai(self):
        for mode in bench.MODES:
            cfg = bench.config(8021, 8022, mode, 128, True)
            self.assertEqual(cfg["listeners"][0]["bind"], "127.0.0.1")
            self.assertEqual(cfg["services"][0]["endpoints"], [{"host": "127.0.0.1", "port": 8022}])
            self.assertEqual(cfg["routes"][1]["redirect"], "/after")
            self.assertEqual(cfg["services"][0]["llm"], mode == bench.RAW)
            if mode == bench.RAW:
                self.assertNotIn("aiTargets", cfg)
            else:
                self.assertEqual(cfg["aiTargets"][0]["task"], mode)
                self.assertEqual(cfg["aiTargets"][0]["maxConcurrency"], 128)
                self.assertEqual(cfg["policies"][0]["apiKeyEnv"], bench.KEY)


class Framing(unittest.IsolatedAsyncioTestCase):
    async def decode(self, parts):
        reader = asyncio.StreamReader()
        for piece in parts:
            reader.feed_data(bench.chunk(piece))
        reader.feed_data(b"0\r\n\r\n")
        reader.feed_eof()
        return [frame async for frame in bench.events(reader, b"\r\n\r\n")]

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


if __name__ == "__main__":
    unittest.main()
