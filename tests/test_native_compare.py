"""Offline checks for native proxy comparisons. No Docker daemon required."""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("native_compare", ROOT / "scripts/native-comparison/run.py")
run = importlib.util.module_from_spec(spec)
with patch.object(sys, "path", list(sys.path)):
    spec.loader.exec_module(run)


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
