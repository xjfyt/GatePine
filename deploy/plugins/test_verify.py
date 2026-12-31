"""Check lab ownership and error handling without a container engine."""
import argparse
import json
import os
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import verify


class PrivateProject(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        args = argparse.Namespace(gateway_image="gateway:local", plugin_image="example:local",
                                  runtime_image="rust:1.97-bookworm")
        with patch.dict(os.environ, {"DOCKER_HOST": "unix:///tmp/example.sock",
                                     "GATEPINE_DEMO_BEARER": "not-inherited"}, clear=True):
            self.lab = verify.Lab(args, self.temp.name)

    def test_rejects_nonlocal_engine_without_invoking_compose(self):
        with patch.dict(os.environ, {"DOCKER_HOST": "tcp://example.invalid:2376"}, clear=True), \
                patch.object(verify, "run") as engine, self.assertRaises(RuntimeError):
            verify.endpoint()
        engine.assert_not_called()

    def test_preexisting_volumes_prevent_start_and_cleanup(self):
        def fake(command, stage, **kwargs):
            return "busy" if stage == "check volumes" else ""

        with patch.object(verify, "run", side_effect=fake) as engine, self.assertRaises(RuntimeError):
            self.lab.exercise()
        for call in engine.call_args_list:
            self.assertFalse({"up", "down", "rm", "stop"}.intersection(call.args[0]))

    def test_writable_gateway_socket_volume_is_rejected(self):
        mounts = [{"Type": "volume", "RW": True, "Name": self.lab.project + "_" + volume}
                  for volume in ("gateway_data", "sockets")]
        state = "\n".join(["10001:10001", "none", "true", self.lab.project, "{}",
                           json.dumps(mounts)])
        with patch.object(verify, "run", side_effect=["a" * 64, state]), self.assertRaises(RuntimeError):
            self.lab.inspect("gateway", ("gateway_data",), ("sockets",))
        self.assertNotIn("gateway", self.lab.ids)

    def test_checker_cli_and_errors_do_not_contain_credentials(self):
        self.assertNotIn("GATEPINE_DEMO_BEARER", self.lab.env)
        self.assertNotEqual(self.lab.compose_env["GATEPINE_DEMO_BEARER"], "not-inherited")
        self.lab.ids["gateway"] = "a" * 64
        failure = subprocess.CompletedProcess([], 1, b"", b"CHECK auth\n" + self.lab.values["token"].encode())
        with patch.object(subprocess, "run", return_value=failure) as engine, \
                self.assertRaisesRegex(RuntimeError, "at auth") as caught:
            self.lab.check("switch")
        command = engine.call_args.args[0]
        self.assertEqual(json.loads(engine.call_args.kwargs["input"]), self.lab.values)
        for secret in self.lab.values.values():
            self.assertNotIn(secret, " ".join(command))
            self.assertNotIn(secret, str(caught.exception))
        self.assertTrue(all("readonly" in s for s in command if s.startswith("type=")))

    def test_interrupted_checker_removed_by_full_id_before_own_stack(self):
        cid = "a" * 64
        with patch.object(verify, "run", side_effect=[cid, "", "", "", ""]) as engine:
            self.lab.cleanup()
        commands = [call.args[0] for call in engine.call_args_list]
        self.assertIn("label=org.gatepine.plugin-check=" + self.lab.project, commands[0])
        self.assertEqual(commands[1][-3:], ["rm", "-f", cid])
        self.assertIn(self.lab.project, commands[2])
        self.assertIn("down", commands[2])
        self.assertNotIn("--remove-orphans", commands[2])


if __name__ == "__main__":
    unittest.main()
