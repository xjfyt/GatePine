"""Offline checks for native proxy comparisons. No Docker daemon required."""
import contextlib
import http.server
import importlib.util
import io
import json
from pathlib import Path
import shutil
import socketserver
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("native_compare", ROOT / "scripts/native-comparison/run.py")
run = importlib.util.module_from_spec(spec)
with patch.object(sys, "path", [str(ROOT), *sys.path]):
    spec.loader.exec_module(run)
    from scripts.smoke import running_server


def sample(rps):
    return {"rps": rps, "requests": rps, "errors": 0, "bodyMiBps": 1,
            "warmupSuccess": 10, "warmupErrors": 0, "latencyMs": {"p99": 0.5},
            "originConnectionsAdded": 0}


def report(baseline, pairs):
    rows = []
    for n, (ref, current) in enumerate(pairs, start=1):
        order = [(baseline, ref), ("gatepine", current)]
        if n % 2 == 0:
            order.reverse()
        rows.extend(dict(sample(rps), host=host, round=n) for host, rps in order)
    result = {"throughput": rows, "baseline": baseline, "direct": sample(100000),
              "gatepineMetrics": {"errors": 0}}
    if baseline == "reference":
        result["referenceMetrics"] = {"errors": 0}
    return result


def paced(scheduled=1):
    return dict(sample(1000), warmupSuccess=100, dispatched=1000, notDispatched=0,
                ioErrors=0, incorrectReplies=0, warmupIoErrors=0, warmupIncorrectReplies=0,
                warmupNotDispatched=0, ms=1000, warmupMs=100,
                dispatchLagMs={"p99": 0.1}, scheduledLatencyMs={"p99": scheduled})


def fixed_report(pairs, baseline="nginx"):
    return {
        "baseline": baseline, "direct": dict(paced(), host="origin"),
        "parameters": {"rounds": len(pairs), "rate": 1000, "windowMs": 1000, "warmupMs": 100},
        "fixed": [dict(paced(p99), host=h, round=n)
                  for n, pair in enumerate(pairs, 1)
                  for h, p99 in zip((baseline, "gatepine"), pair)],
        "gatepineMetrics": {"errors": 0}, "referenceMetrics": {"errors": 0},
    }


class FixedRateTests(unittest.TestCase):
    def test_modes_are_exclusive_and_each_lane_gets_a_slot(self):
        self.assertIsNone(run.parse_args([])[0].rate)
        self.assertEqual(run.planned(333, 101), 34)
        self.assertEqual(run.parse_args(["--rate", "2000", "--require-p99"])[0].rate, 2000)
        for flags in (["--require-p99"], ["--rate", "100", "--require-throughput"],
                      ["--rate", "99"], ["--rate", "20001"],
                      ["--rate", "100", "--concurrency", "1,64"],
                      ["--rate", "100", "--window-ms", "100"]):
            with self.subTest(flags=flags), contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit):
                    run.parse_args(flags)

    def test_schedule_to_finish_not_wire_or_rounded_ratio_controls_the_gate(self):
        data = fixed_report([(0.5, 0.6), (2.5, 3)])
        run.summarize_fixed(data)
        self.assertTrue(data["fixedP99WithinLimit"])
        self.assertEqual(data["median"]["gatepine"]["fixedScheduledP99Ms"], 1.8)
        data = fixed_report([(30, 36.001)])
        run.summarize_fixed(data)
        self.assertEqual(data["ratio"]["fixedScheduledP99Ms"], 1.2)
        self.assertEqual(data["ratio"]["fixedP99Ms"], 1.0)
        self.assertFalse(data["fixedP99WithinLimit"])

    def test_empty_and_missed_windows_never_disappear_from_the_median(self):
        data = fixed_report([(1, 1), (1, 1)])
        data["fixed"][1].update(errors=1000, notDispatched=1000, dispatched=0, rps=0,
                                latencyMs={"p99": None}, scheduledLatencyMs={"p99": None},
                                dispatchLagMs={"p99": None})
        run.summarize_fixed(data)
        self.assertIsNone(data["median"]["gatepine"]["fixedScheduledP99Ms"])
        self.assertIsNone(data["ratio"]["fixedP99Ms"])
        self.assertEqual(data["median"]["gatepine"]["notDispatched"], 1000)
        self.assertFalse(data["errorFree"])
        self.assertTrue(data["overloaded"])
        self.assertFalse(data["fixedP99WithinLimit"])

    def test_direct_warmup_reference_and_drain_affect_eligibility(self):
        for change, overloaded, error_free in [
                (dict(warmupSuccess=99, warmupErrors=1, warmupIoErrors=1), False, False),
                (dict(warmupSuccess=99, warmupErrors=1, warmupNotDispatched=1), True, False),
                (dict(ms=1100.001), True, True), (dict(warmupMs=110.01), True, True)]:
            data = fixed_report([(1, 1)])
            data["direct"].update(change)
            run.summarize_fixed(data)
            self.assertEqual(data["overloaded"], overloaded)
            self.assertEqual(data["errorFree"], error_free)
            self.assertFalse(data["fixedP99WithinLimit"])
        data = fixed_report([(1, 1)], "reference")
        data["referenceMetrics"]["errors"] = 1
        run.summarize_fixed(data)
        self.assertFalse(data["errorFree"])
        self.assertFalse(data["fixedP99WithinLimit"])

    def test_fixed_samples_require_complete_slots_and_pairs(self):
        data = fixed_report([(1, 1)])
        data["fixed"][1]["dispatched"] -= 1
        with self.assertRaisesRegex(ValueError, "count mismatch"):
            run.summarize_fixed(data)
        data["fixed"].pop()
        with self.assertRaisesRegex(ValueError, "incomplete"):
            run.summarize_fixed(data)

    def test_cli_fixed_rate_uses_internal_targets_and_preserves_exit_status(self):
        hosts = []

        def docker(*args, **kwargs):
            if args[:2] == ("image", "inspect"):
                return json.dumps([{"Id": args[2], "Os": "linux", "Architecture": "amd64"}])
            if args[:2] == ("run", "-d"):
                self.assertIn("--pull=never", args)
                self.assertIn("--network", args)
                self.assertNotIn("-p", args)
                return args[args.index("--network-alias") + 1]
            if args[0] == "inspect":
                return args[-1]
            if args[:3] == ("exec", "client", "/bench/load"):
                self.assertEqual(args[5:], ("origin:9001", "4", "16", "100", "1000", "1000"))
                hosts.append(args[4])
                return json.dumps(paced(1.3 if args[4] == "gatepine:8080" else 1))
            return ""

        for required in (True, False):
            argv = ["run.py", "--rate", "1000", "--rounds", "2",
                    "--warmup-ms", "100", "--window-ms", "1000"]
            if required:
                argv.append("--require-p99")
            hosts.clear()
            stdout = io.StringIO()
            metrics = lambda: dict(errors=0, requests=2200, rssBytes=123)
            with patch.object(run, "docker", docker), patch.object(sys, "argv", argv), \
                    patch.object(run, "configure", return_value=("local", metrics)), \
                    contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(run.main(), int(required))
            data = json.loads(stdout.getvalue())
            self.assertEqual(data["mode"], "fixed")
            self.assertNotIn("throughput", data)
            self.assertFalse(data["fixedP99WithinLimit"])
            self.assertEqual(hosts, ["origin:9000", "nginx:8080", "gatepine:8080",
                                     "gatepine:8080", "nginx:8080"])

    @unittest.skipUnless(shutil.which("rustc"), "native client requires rustc")
    def test_native_client_measures_loopback_and_rejects_a_bad_body(self):
        class Origin(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                pass

            def do_GET(self):
                self.wfile.write(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n" + self.server.body)

        class Stats(socketserver.BaseRequestHandler):
            def handle(self):
                self.request.sendall(bytes(8))

        with contextlib.ExitStack() as stack:
            binary = Path(stack.enter_context(tempfile.TemporaryDirectory())) / "load"
            subprocess.run(["rustc", "--edition=2024", run.ROOT / "load.rs", "-o", binary],
                           check=True, timeout=60)
            origin = running_server(stack, http.server.ThreadingHTTPServer, Origin)
            stats = running_server(stack, socketserver.TCPServer, Stats)
            for content in (b"pong", b"oops"):
                origin.body = content
                cmd = [binary, "client", "%s:%s" % origin.server_address,
                       "%s:%s" % stats.server_address, "4", "2", "100", "100", "100"]
                row = json.loads(subprocess.check_output(cmd, timeout=15))
                self.assertEqual(row["requests"], 10)
                self.assertEqual(row["dispatched"] + row["notDispatched"], 10)
                self.assertEqual(row["warmupErrors"] + row["warmupSuccess"], 10)
                self.assertGreaterEqual(row["ms"], 100)
                if content == b"pong":
                    self.assertGreater(row["rps"], 0)
                    self.assertGreaterEqual(row["scheduledLatencyMs"]["p99"], row["latencyMs"]["p99"])
                else:
                    self.assertEqual(row["errors"], 10)
                    self.assertGreater(row["incorrectReplies"], 0)
                    self.assertIsNone(row["scheduledLatencyMs"]["p99"])
                    self.assertEqual(row["rps"], 0)


class NativeComparisonTests(unittest.TestCase):
    def test_default_and_invalid_profiles(self):
        options, sizes, levels = run.parse_args([])
        self.assertIsNone(options.reference_image)
        self.assertEqual(options.policy_profile, "none")
        self.assertEqual((sizes, levels), ([4], [16]))
        for argv in (["--reference-image="], ["--reference-image=-option"],
                     ["--policy-profile", "large"], ["--policy-profile", "unexpected"]):
            with self.subTest(args=argv), contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit):
                    run.parse_args(argv)

    def test_affinity_is_symmetric_and_pins_all_roles(self):
        cli = ["--rust-image", "rust:trixie", "--nginx-image", "nginx:stable-alpine"]
        args, _, _ = run.parse_args(cli + ["--pin-cpus", "2,4,9"])
        self.assertEqual((args.rust_image, args.nginx_image), ("rust:trixie", "nginx:stable-alpine"))
        for role, cpu in (("client", 2), ("gatepine", 4), ("nginx", 4), ("reference", 4), ("origin", 9)):
            self.assertIn("--cpus=1", run.affinity(args, role))
            self.assertIn(f"--cpuset-cpus={cpu}", run.affinity(args, role))
        default = run.parse_args([])[0]
        self.assertEqual(run.affinity(default, "gatepine"), run.LIMITS)
        for value in ["", "0", "1,1,2", "01,1,2", "-3,4,5", "a,b,c", "0,1,2,3"]:
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                run.parse_args(["--pin-cpus", value])

    def test_profile_is_deterministic_and_fits_the_origin_header_limit(self):
        blank = run.gateway_config("192.168.1.5", "none")
        self.assertEqual(blank["policies"], [])
        self.assertNotIn("policyIds", blank["routes"][0])
        cfg = run.gateway_config("192.168.1.5", "large")
        self.assertEqual(cfg, run.gateway_config("192.168.1.5", "large"))
        self.assertEqual(len(cfg["policies"]), 512)
        self.assertEqual(cfg["routes"][0]["policyIds"], [f"rule-{i}" for i in range(504, 512)])
        for i, policy in enumerate(cfg["policies"]):
            self.assertEqual(policy["denyIps"], [f"192.0.2.{n}" for n in range(1, 33)])
            self.assertEqual(policy["requestHeaders"], {f"x-bench-rule-{i}": "active"})
        self.assertLess(len(json.dumps(cfg)), 8 * 1024 * 1024)

    def test_legacy_nginx_gate_uses_full_precision(self):
        data = report("nginx", [(50000, 49999)])
        del data["baseline"]
        run.summarize(data)
        self.assertEqual(data["ratio"]["throughputRps"], 1.0)
        self.assertFalse(data["medianAtLeastNginx"])
        self.assertFalse(data["medianAtLeastBaseline"])
        self.assertNotIn("medianAtLeastReference", data)

    def test_paired_ratios_keep_round_identity_and_do_not_replace_gate(self):
        data = report("reference", [(10, 12), (100, 50), (20, 15)])
        run.summarize(data)
        self.assertEqual([x["throughputRps"] for x in data["roundRatios"]], [1.2, 0.5, 0.75])
        self.assertEqual(data["pairedMedianThroughputRatio"], 0.75)
        self.assertNotIn("nginx", json.dumps(data).lower())
        data = report("reference", [(10, 20), (100, 50), (500, 600)])
        run.summarize(data)
        self.assertEqual(data["ratio"]["throughputRps"], 0.5)
        self.assertEqual(data["pairedMedianThroughputRatio"], 1.2)
        self.assertFalse(data["medianAtLeastBaseline"])

    def test_duplicate_or_misidentified_rounds_are_not_pooled(self):
        data = report("reference", [(20, 30)])
        data["parameters"] = {"rounds": 2}
        with self.assertRaisesRegex(ValueError, "incomplete"):
            run.summarize(data)
        data["throughput"] *= 2
        with self.assertRaisesRegex(ValueError, "duplicate"):
            run.summarize(data)
        data["baseline"] = "nginx"
        with self.assertRaisesRegex(ValueError, "unexpected"):
            run.summarize(data)

    def test_failed_reference_or_missing_pair_cannot_pass(self):
        data = report("reference", [(1, 2), (2, 4)])
        data["referenceMetrics"]["errors"] = 1
        run.summarize(data)
        self.assertFalse(data["errorFree"])
        self.assertFalse(data["medianAtLeastBaseline"])
        data["throughput"].pop()
        with self.assertRaises(ValueError):
            run.summarize(data)
        data = report("reference", [(0, 100)])
        run.summarize(data)
        self.assertIsNone(data["pairedMedianThroughputRatio"])
        self.assertFalse(data["medianAtLeastReference"])

    def test_cli_uses_both_versions_and_no_nginx_with_reference_image(self):
        # Rehearse Docker orchestration and inspect the actual publish payloads.
        # Local interleaved workers use different bootstrap credentials.
        configs, images, secrets, hosts = [], [], [], []

        def docker(*args, **kwargs):
            if args[:2] == ("image", "inspect"):
                images.append(args[2])
                return json.dumps([{"Id": args[2], "Os": "linux", "Architecture": "arm64"}])
            if args[0] == "volume":
                return "volume"
            if args[:2] == ("run", "-d"):
                name = args[args.index("--network-alias") + 1]
                if name in ("reference", "gatepine"):
                    secrets.append(kwargs["extra_env"]["GATEPINE_BOOTSTRAP_TOKEN"])
                return name
            if args[0] == "inspect":
                return args[-1]
            if args[:2] == ("exec", "-i"):
                if args[3] == "sh":
                    self.assertNotIn("private-test-value", kwargs["stdin"])
                    self.assertNotIn("bootstrapToken", kwargs["stdin"])
                    configs.append(json.loads(kwargs["stdin"])["config"])
                    return ""
                method = args[-1].rsplit("/", 1)[1]
                if method == "publish":
                    self.assertIn('data-binary = "@/tmp/bench.json"', kwargs["stdin"])
                    self.assertLess(len(kwargs["stdin"]), 1024)
                return json.dumps({"initialized": False, "token": "private-test-value",
                                   "version": "test", "revision": 1, "requests": 200,
                                   "errors": 0, "rssBytes": 100})
            if args[0] == "exec":
                name = args[4].split(":")[0]
                hosts.append(name)
                return json.dumps(sample({"origin": 1000, "gatepine": 99, "reference": 100}[name]))
            return ""

        for require in (False, True):
            with self.subTest(require=require):
                configs.clear()
                images.clear()
                secrets.clear()
                hosts.clear()
                argv = ["run.py", "--reference-image", "gatepine:old", "--policy-profile",
                        "large", "--rounds", "2"]
                if require:
                    argv.append("--require-throughput")
                stdout = io.StringIO()
                with patch.object(run, "docker", docker), patch.object(sys, "argv", argv), \
                        contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(io.StringIO()):
                    status = run.main()
                self.assertEqual(status, int(require))
                self.assertEqual(images, [run.RUST, "gatepine:old", "gatepine:local"])
                self.assertEqual(hosts, ["origin", "reference", "gatepine", "gatepine", "reference"])
                self.assertEqual(len(set(secrets)), 2)
                self.assertEqual(len(configs), 2)
                self.assertEqual(configs[0], configs[1])
                body = stdout.getvalue()
                self.assertNotIn("nginx", body.lower())
                self.assertNotIn("private-test-value", body)
                for secret in secrets:
                    self.assertNotIn(secret, body)
                result = json.loads(body)
                self.assertEqual(result["baseline"], "reference")
                self.assertEqual(result["baselineImage"], "gatepine:old")
                self.assertEqual(result["parameters"]["policyProfile"], "large")
                self.assertFalse(result["medianAtLeastReference"])
                self.assertEqual(result["referenceMetrics"]["requests"], 200)
                self.assertEqual(result["gatepineMetrics"]["requests"], 200)
