"""Cross-check the independent gateway fixture against console presets."""
import contextlib
from email.message import Message
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts import provider_matrix as matrix  # noqa: E402


class Fixture(unittest.TestCase):
    def test_all_deployments_are_loopback_and_keys_are_references(self):
        targets = list(matrix.deployments(matrix.PRESETS))
        document = matrix.config(8080, 8081, targets)
        self.assertEqual(document["listeners"][0]["bind"], "127.0.0.1")
        self.assertEqual(len(document["services"]), 1)
        self.assertEqual(document["services"][0]["endpoints"], [{"host": "127.0.0.1", "port": 8081}])
        self.assertEqual(len(targets), 18)
        self.assertEqual(len({t["keyEnv"] for t in targets}), len(matrix.PRESETS))
        for t in targets:
            self.assertEqual(t["serviceId"], "peer")
            self.assertTrue(t["model"].startswith("fixture-"))
            self.assertTrue(t["keyEnv"].startswith("GATEPINE_AI_MATRIX_"))

    def test_console_preset_path_and_adapter_match_fixture(self):
        if not shutil.which("node") or not (ROOT / "web/src/components/ai/presets.ts").is_file():
            self.skipTest("requires the web source and Node.js 24")
        if int(subprocess.check_output(["node", "-p", "process.versions.node.split('.')[0]"])) < 24:
            self.skipTest("requires Node.js 24")
        code = """
            import { presets } from './web/src/components/ai/presets.ts'
            console.log(JSON.stringify(presets))
        """
        rows = json.loads(subprocess.check_output(
            ["node", "--input-type=module", "-e", code], cwd=ROOT, timeout=12))
        self.assertCountEqual([[p["id"], p["provider"], p["basePath"]] for p in rows],
                              [[key, *fields] for key, fields in matrix.PRESETS.items()])
        document = ROOT / "docs/03-config/05-providers.md"
        if document.is_file():
            text = document.read_text(encoding="utf-8")
            for p in rows:
                host = ("{WorkspaceId}." if p.get("workspace") else "") + p["host"]
                self.assertIn(f"`{host}` | `{p['basePath']}`", text)

    def test_completion_race_waits_once_but_rejects_double_counting(self):
        target = next(matrix.deployments(["deepseek"]))
        admin = Mock()
        done = dict(id="deepseek", active=0, requests=2, errors=0, usageSamples=2,
                    inputTokens=12, outputTokens=4)
        admin.call.side_effect = [
            {"ai": {"targets": [{**done, "active": 1, "requests": 1}]}},
            {"ai": {"targets": [done]}},
            {"ai": {"targets": [{**done, "usageSamples": 3}]}},
        ]
        self.assertEqual(matrix.accounting(admin, target, 2), done)
        with self.assertRaisesRegex(matrix.Mismatch, "^counters$"):
            matrix.accounting(admin, target, 2)

    def test_root_and_gemini_paths(self):
        root, gemini = matrix.deployments(["deepseek", "gemini"])
        self.assertEqual(matrix.expected_path(root, False), "/chat/completions")
        self.assertEqual(matrix.expected_path(gemini, True),
                         "/v1beta/models/fixture-gemini:streamGenerateContent?alt=sse")

    def test_duplicate_or_wrong_upstream_authentication_header_fails_closed(self):
        target = next(matrix.deployments(["bailian"]))
        headers = Message()
        headers["Authorization"] = "Bearer example"
        call = ("/compatible-mode/v1/chat/completions", headers, {"model": target["model"]})
        matrix.check_upstream(target, "json", call, "example")
        for key in ("Authorization", "X-Api-Key", "X-Goog-Api-Key"):
            with self.subTest(header=key):
                headers[key] = "another fixture"
                with self.assertRaisesRegex(matrix.Mismatch, "^authentication$"):
                    matrix.check_upstream(target, "json", call, "example")
                del headers[key]
                if key == "Authorization":
                    headers[key] = "Bearer example"

    def test_terminal_content_and_usage_are_verified(self):
        target = next(matrix.deployments(["deepseek"]))
        head, tail = matrix.chat.stream_parts("openai", target["alias"])
        matrix.check_response(target, "sse", head + tail)
        for bad in (head, head + head + tail, head + tail + b"data: [DONE]\n\n",
                    head + tail.replace(b'"total_tokens": 8', b'"total_tokens": 0')):
            with self.assertRaises(matrix.Mismatch):
                matrix.check_response(target, "sse", bad)

    def test_failure_reports_never_include_paths_or_response_details(self):
        secret = "private-sample-not-for-output"
        for exc in (OSError(secret), AssertionError(secret), ValueError(secret), KeyError(secret)):
            with self.subTest(kind=type(exc).__name__), patch.object(matrix, "exercise", side_effect=exc):
                report = matrix.run(__file__, ["openai"])
                self.assertFalse(report["ok"])
                self.assertNotIn(secret, json.dumps(report))
                self.assertNotIn(__file__, json.dumps(report))
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            status = matrix.main(["--binary", str(Path(__file__) / secret)])
        self.assertNotEqual(status, 0)
        self.assertNotIn(secret, output.getvalue())
        self.assertEqual(json.loads(output.getvalue())["error"], "io")


@unittest.skipUnless(os.environ.get("GATEPINE_TEST_BINARY"), "set GATEPINE_TEST_BINARY for gateway tests")
class Gateway(unittest.TestCase):
    def test_full_matrix_as_a_standalone_script(self):
        command = [sys.executable, "-B", str(ROOT / "scripts/provider_matrix.py"),
                   "--binary", os.environ["GATEPINE_TEST_BINARY"]]
        run = subprocess.run(command, capture_output=True, timeout=90)
        result = json.loads(run.stdout)
        self.assertEqual(run.returncode, 0, (result["phase"], result.get("error"), result["checks"][-1:]))
        self.assertTrue(result["ok"])
        self.assertEqual(result["scope"], "loopback")
        self.assertEqual(result["liveRequests"], 0)
        self.assertEqual(result["verifiedRequests"], 44)
        self.assertEqual(result["fixtureUsage"], {"inputTokens": 260, "outputTokens": 86})
        self.assertEqual(len(result["checks"]), 41)
        self.assertEqual({row["preset"] for row in result["checks"]}, set(matrix.PRESETS))
        self.assertTrue(all(row["passed"] for row in result["checks"]))
        for marker in (b"private", b"Bearer ", b"GATEPINE_", b"fixture-", b"127.0.0.1"):
            self.assertFalse(marker in run.stdout + run.stderr, "unsanitized test output")


if __name__ == "__main__":
    unittest.main()
