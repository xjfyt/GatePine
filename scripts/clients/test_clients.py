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


def event(node, revision, status=408, milliseconds=4001):
    return dict(method="TCP", service="pool", route="probe", upstream=f"node-{node}:5432",
                status=status, revision=revision, durationMs=milliseconds)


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
        lab.admin = Mock(return_value={"logs": [event("a", 4)]})
        lab.publish = Mock(side_effect=lambda *_: setattr(lab, "revision", lab.revision + 1))
        lab.expect = Mock()
        lab.session = Mock(side_effect=lambda *_: contextlib.nullcontext(Mock()))
        with patch.object(runner, "Case") as case, patch.object(runner.time, "sleep"):
            case.return_value.active.return_value = False
            self.assertEqual(lab.exercise(60), {})
            case.return_value.idle_transaction.assert_not_called()
        self.assertEqual(lab.publish.call_args_list, [call("a", 180), call("b", 180),
                                                     call("a", 180), call("a", runner.EXPIRE),
                                                     call("a", 180)])
        self.assertIn(call(1, 1), lab.expect.call_args_list)
        lab.expect.assert_called_with(0, 0)
        self.assertEqual(lab.docker.call_args_list, [call("stop", "--time", "3", NODE),
                                                   call("kill", CLIENT)])


class PostgresIdleTests(unittest.TestCase):
    def test_explicit_single_protocol_and_bounded_time(self):
        base = ["--binary", "gatepine"]
        self.assertIsNone(runner.arguments(base).cutover_idle_seconds)
        def parse(protocol, seconds):
            return runner.arguments([*base, "--protocol", protocol, "--cutover-idle-seconds", str(seconds)])
        for seconds in (10, 1800):
            self.assertEqual(parse("postgres", seconds).cutover_idle_seconds, seconds)
        for protocol, seconds in (("postgres", 9), ("postgres", 1801), ("postgres", 0),
                                  ("all", 10), ("redis", 10), ("mysql", 10), ("ssh", 10)):
            with self.subTest(protocol=protocol, seconds=seconds), contextlib.redirect_stderr(io.StringIO()), \
                    self.assertRaises(SystemExit):
                parse(protocol, seconds)

    def test_idle_transaction_is_a_single_local_write(self):
        case = Case(Mock(), "postgres")
        case.lab.execute.return_value = "32|85\n"
        self.assertEqual(case.idle_transaction("a"), "32|85")
        node, command, sql = case.lab.execute.call_args.args
        self.assertEqual(node, "node-a")
        self.assertIn("127.0.0.1", command)
        self.assertIn("idle in transaction", sql)
        case.lab.execute.return_value = ""
        self.assertIsNone(case.idle_transaction("b"))
        for raw in ("32|", "32|85\n33|86", "invalid"):
            case.lab.execute.return_value = raw
            with self.assertRaises(RuntimeError):
                case.idle_transaction("a")

    def test_timeout_must_match_revision_endpoint_and_threshold(self):
        first, second = event("b", 3), event("a", 6)
        self.assertEqual(runner.duration([first, second], "postgres", "a", 6, 408, 4), 4001)
        for stale in (first, event("a", 3), event("b", 6), event("a", 6, 200), event("a", 6, 408, 3999)):
            with self.assertRaises(RuntimeError):
                runner.duration([stale], "postgres", "a", 6, 408, 4)

    def observe(self, change=None, identity="32|85"):
        lab = runner.Lab(Mock(), {}, "postgres")
        lab.revision = 3
        metrics = dict(bytesIn=50, bytesOut=100, requests=5, errors=1, ready=True, revision=3,
                       active=1, connections={"active": 1},
                       health=[dict(service="pool", endpoint="node-a:5432", drain=True, inFlight=1),
                               dict(service="pool", endpoint="node-b:5432", drain=False, inFlight=0)])
        lab.admin = Mock(side_effect=[metrics, {**metrics, **(change or {})}, metrics, metrics])
        case = Mock()
        case.idle_transaction.side_effect = ["32|85", identity, identity, identity]
        with patch.object(runner, "time") as clock:
            clock.monotonic.side_effect = [0, 0, 30, 30, 60, 60, 65]
            result = lab.quiet(case, "32|85", 65)
        self.assertEqual(clock.sleep.call_args_list, [call(30), call(30), call(5)])
        case.verify.assert_not_called()
        self.assertEqual(case.idle_transaction.call_args_list, [call("a")] * 4)
        return result

    def test_old_session_is_silent_and_keeps_its_identity(self):
        self.assertEqual(self.observe(), dict(plannedSeconds=65, observedSeconds=65, checks=4))
        for field in ("requests", "bytesIn", "bytesOut", "errors", "active", "revision"):
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                self.observe({field: 99})
        for value in ("33|85", "32|86", None):
            with self.assertRaises(RuntimeError):
                self.observe(identity=value)

    def test_interrupt_reaps_held_client_before_disposing_resources(self):
        lab = runner.Lab(Mock(prefix=["docker"], env={}), {}, "postgres")
        case = Case(lab, "postgres")
        case.active = Mock(return_value=True)
        with patch.object(subprocess, "Popen") as spawn:
            child = spawn.return_value.__enter__.return_value
            child.poll.return_value = None
            with self.assertRaises(KeyboardInterrupt), lab.cleanup:
                lab.resource(NET, "network", "rm")
                lab.ids["client"] = lab.resource(CLIENT, "rm", "-fv")
                with lab.session(case, "a"):
                    raise KeyboardInterrupt
            child.kill.assert_called_once_with()
            child.communicate.assert_not_called()
        self.assertEqual(lab.docker.call_args_list, [call("rm", "-fv", CLIENT, timeout=45),
                                                    call("network", "rm", NET, timeout=45)])

    def test_release_new_session_then_commit_old_and_reconnect_after_cancellation(self):
        lab = runner.Lab(Mock(), {}, "postgres")
        lab.ids = {"node-b": NODE, "client": CLIENT}
        lab.publish = Mock(side_effect=lambda *_: setattr(lab, "revision", lab.revision + 1))
        lab.expect = Mock()
        lab.quiet = Mock(return_value={"plannedSeconds": 60})
        lab.admin = Mock(return_value={"logs": [event("a", 1, 200, 67000), event("b", 3), event("a", 6)]})
        close = [Mock() for _ in range(6)]
        lab.session = Mock(side_effect=[contextlib.nullcontext(f) for f in close])
        with patch.object(runner, "Case") as case, patch.object(runner.time, "sleep"):
            client = case.return_value
            client.idle_transaction.side_effect = ["32|85", None, None]
            result = lab.exercise(2, 60)
        self.assertEqual(lab.publish.call_args_list, [call("a", 182), call("b", 122), call("b", 4),
                                                     call("b", 122), call("a", 122), call("a", 4),
                                                     call("a", 122)])
        self.assertEqual(client.verify.call_args_list, [call("a", 0), call("b", 0), call("b", 1),
                                                       call("b", 1), call("a", 1), call("a", 1), call("a", 1)])
        close[0].assert_called_once_with()
        close[2].assert_called_once_with(interrupted=True)
        lab.quiet.assert_called_once_with(client, "32|85", 60)
        self.assertEqual(result["cutoverIdle"]["commitRevision"], 1)
        self.assertEqual(result["cutoverIdle"]["timeoutRevision"], 3)
        self.assertNotIn("32|85", str(result))
        self.assertEqual(lab.docker.call_args_list[-2:], [call("kill", CLIENT), call("start", CLIENT, timeout=45)])
        lab.expect.assert_called_with(0, 0)


if __name__ == "__main__":
    unittest.main()
