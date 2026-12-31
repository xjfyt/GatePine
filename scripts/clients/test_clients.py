"""Pure unit tests for the GP-12 runner. No Docker, credentials or network required."""

import contextlib
import io
import os
import subprocess
import unittest
from unittest.mock import Mock, call, patch

import run as runner
from protocols import Case, ENTRY, PORTS, query, shell


NET = "a" * 64
GATEWAY = "b" * 64
CLIENT = "c" * 64
NODE = "d" * 64
IMAGE = "sha256:" + "e" * 64


class IsolationTests(unittest.TestCase):
    def test_cli_rejects_external_targets_arbitrary_images_and_unbounded_time(self):
        with contextlib.redirect_stderr(io.StringIO()):
            for options in (["--server", "remote.invalid"], ["--protocol", "ssh:22"],
                            ["--runtime-image", "unknown:latest"], ["--postgres-image", "other"],
                            ["--hold-seconds", "0"], ["--hold-seconds", "601"]):
                with self.subTest(options=options), self.assertRaises(SystemExit):
                    runner.arguments(["--binary", "gatepine", *options])

    def test_remote_daemons_are_rejected_before_engine_commands(self):
        with patch.dict(os.environ, {"DOCKER_HOST": "tcp://outside.invalid"}, clear=True), \
                patch.object(runner, "run") as command:
            with self.assertRaisesRegex(RuntimeError, "Unix socket"):
                runner.Docker("unused")
            command.assert_not_called()
        with patch.dict(os.environ, {}, clear=True), \
                patch.object(runner, "run", return_value="ssh://outside.invalid") as command:
            with self.assertRaisesRegex(RuntimeError, "Unix socket"):
                runner.Docker("unused")
            self.assertEqual(command.call_args.args[0][:3], ["docker", "context", "inspect"])

    def test_network_and_owned_containers_cleaned_on_start_error(self):
        docker = Mock(side_effect=[NET, "true", GATEWAY, GATEWAY, CLIENT,
                                   runner.CommandError("start"), "", "", ""])
        lab = runner.Lab(docker, {"runtime": IMAGE, "mysql": IMAGE}, "mysql")
        with self.assertRaisesRegex(runner.CommandError, "start"), lab.cleanup:
            lab.network()
            lab.create("gateway", [], [], {})
            lab.create("client", [], [], {"MYSQL_PASSWORD": "dummy"})
        calls = docker.call_args_list
        self.assertIn("--internal", calls[0].args)
        for create in (calls[2], calls[4]):
            self.assertIn("--pull=never", create.args)
            self.assertIn(NET, create.args)
            self.assertIn(IMAGE, create.args)
            self.assertIn(lab.label, create.args)
            self.assertFalse(set(create.args) & {"--mount", "--volume", "-v", "--publish", "-p",
                                                "--privileged", "--network=host", "dummy"})
        self.assertIn("--env=MYSQL_PASSWORD", calls[4].args)
        self.assertEqual(calls[-3:], [call("rm", "-fv", CLIENT, timeout=45),
                                     call("rm", "-fv", GATEWAY, timeout=45),
                                     call("network", "rm", NET, timeout=45)])

    def test_network_must_actually_be_internal_and_cleanup_must_use_full_id(self):
        docker = Mock(side_effect=[NET, "false", ""])
        lab = runner.Lab(docker, {}, "ssh")
        with self.assertRaisesRegex(RuntimeError, "internal network"), lab.cleanup:
            lab.network()
        docker.assert_called_with("network", "rm", NET, timeout=45)
        with self.assertRaisesRegex(RuntimeError, "resource ID"), lab.cleanup:
            lab.resource("other-container", "rm", "-fv")
        self.assertEqual(docker.call_count, 3)

    def test_admin_and_docker_diagnostics_do_not_print_credentials(self):
        lab = runner.Lab(Mock(), {}, "postgres")
        lab.execute = Mock(return_value="{}")
        lab.token = "fake-bearer"
        lab.admin("bootstrap", {"password": "dummy-password"})
        role, command, body = lab.execute.call_args.args
        self.assertEqual(role, "gateway")
        self.assertIn("http://127.0.0.1:9080/admin/v1/bootstrap", command)
        for value in (lab.token, "dummy-password"):
            self.assertNotIn(value, " ".join(command))
            self.assertIn(value, body)
        response = subprocess.CompletedProcess(["docker"], 1, b"fake-bearer", b"dummy-password")
        with patch.object(subprocess, "run", return_value=response), \
                self.assertRaises(runner.CommandError) as failure:
            runner.run(["docker", "fake-bearer"], data=body)
        self.assertEqual(str(failure.exception), "command exited 1")


class ProtocolTests(unittest.TestCase):
    def test_fixed_client_targets_and_real_terminal(self):
        for protocol in ("postgres", "mysql", "redis"):
            self.assertIn("gateway", query(protocol))
            self.assertIn(str(ENTRY), query(protocol))
            self.assertIn("127.0.0.1", query(protocol, local=True))
            self.assertIn(str(PORTS[protocol]), query(protocol, local=True))
        self.assertIn("--skip-reconnect", query("mysql"))
        self.assertIn("-tt", shell(True))
        self.assertIn("StrictHostKeyChecking=yes", shell(True))
        self.assertIn("gp@gateway", shell(True))

    def test_live_drain_and_exact_metrics(self):
        for protocol in PORTS:
            cfg = runner.config(protocol, "b", 180)
            endpoints = cfg["services"][0]["endpoints"]
            self.assertEqual([node["drain"] for node in endpoints], [True, False])
            self.assertEqual(cfg["routes"][0]["idleSeconds"], 180)
            health = [{"service": "pool", "endpoint": f"{row['host']}:{row['port']}",
                       "inFlight": 1, "drain": row["drain"]} for row in endpoints]
            metrics = {"ready": True, "revision": 2, "health": health,
                       "active": 2, "connections": {"active": 2}}
            self.assertTrue(runner.matches(metrics, protocol, 2, "b", 1, 1))
            self.assertFalse(runner.matches(metrics, protocol, 1, "b", 1, 1))
            self.assertFalse(runner.matches(metrics, protocol, 2, "a", 1, 1))
            self.assertFalse(runner.matches(metrics, protocol, 2, "b", 0, 2))
            metrics["connections"]["active"] = 3
            self.assertFalse(runner.matches(metrics, protocol, 2, "b", 1, 1))

    def test_only_actual_queued_redis_transaction_counts(self):
        lab = Mock()
        case = Case(lab, "redis")
        lab.execute.return_value = "name=gp12 multi=-1\nname=other multi=1"
        self.assertFalse(case.active("a"))
        lab.execute.return_value = "name=gp12 multi=1 cmd=incr"
        self.assertTrue(case.active("a"))

    def test_held_sessions_require_correct_result_and_disconnect(self):
        for protocol in PORTS:
            with self.subTest(protocol=protocol), patch.object(subprocess, "Popen") as popen:
                lab = runner.Lab(Mock(prefix=["docker"], env={}), {}, protocol)
                lab.ids["client"] = CLIENT
                case = Case(Mock(), protocol)
                case.active = Mock(return_value=True)
                child = popen.return_value.__enter__.return_value
                child.poll.return_value = None
                child.returncode = 0
                for node, interrupted, valid in [("a", False, True), ("b", False, False),
                                                  ("a", True, False)]:
                    output = "\n".join(case.expected(node, 2 if interrupted else 1))
                    child.communicate.return_value = (output.encode(), None)
                    with lab.session(case, "a") as finish:
                        if valid:
                            finish()
                        else:
                            with self.assertRaises(RuntimeError):
                                finish(interrupted=interrupted)

    def test_phases_cover_recovery_expiry_and_cancellation(self):
        lab = runner.Lab(Mock(), {}, "postgres")
        lab.ids = {"node-b": NODE, "client": CLIENT}
        lab.admin = Mock(return_value={"logs": [{"route": "probe", "status": 408,
                                                  "durationMs": runner.EXPIRE * 1000}]})
        lab.publish = Mock()
        lab.expect = Mock()
        lab.session = Mock(side_effect=lambda *_: contextlib.nullcontext(Mock()))
        with patch.object(runner, "Case") as case, patch.object(runner.time, "sleep"):
            case.return_value.active.return_value = False
            lab.exercise(60)
        self.assertEqual(lab.publish.call_args_list, [call("a", 180), call("b", 180),
                                                     call("a", 180), call("a", runner.EXPIRE),
                                                     call("a", 180)])
        self.assertIn(call(1, 1), lab.expect.call_args_list)
        lab.expect.assert_called_with(0, 0)
        self.assertEqual(lab.docker.call_args_list, [call("stop", "--time", "3", NODE),
                                                   call("kill", CLIENT)])


if __name__ == "__main__":
    unittest.main()
