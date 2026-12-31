"""Local TLS and mocked API contract checks. Never executes Certbot."""
import contextlib
import copy
from datetime import datetime, timezone
import io
import json
import os
from pathlib import Path
import shlex
import shutil
from string import Template
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import Mock, patch

from scripts import renew


def cli(*extra):
    return renew.parser().parse_args(["--id", "demo", "--sni", "demo.example", *extra])


class API:
    def __init__(self, fail=None):
        self.fail = fail
        self.calls = []
        self.original = {
            "revision": 7,
            "config": {
                "listeners": [{"protocol": "https", "id": "edge", "certificateIds": ["demo"]}],
                "certificates": [{"id": "demo", "certFile": "old.pem", "keyFile": "old.key"}],
            },
        }

    def __call__(self, path, data=None):
        self.calls.append((path, data))
        if path == "/certificates":
            return [{"id": "demo", "daysLeft": 5}]
        if path == "/certificates/import":
            return {"id": data["id"], "certFile": "new.pem", "keyFile": "new.key"}
        if path == "/preview":
            return {"warnings": ["verify"] if self.fail == "preview" else []}
        if path == "/publish":
            if self.fail == "lost":
                self.state = {"revision": 8, "config": data["config"]}
                raise renew.Problem("timeout")
            if self.fail == "stale":
                self.state = self.original
                raise renew.Problem("stale")
            return {"revision": 8, "config": data["config"]}
        if path == "/config":
            return self.state
        if path == "/rollback":
            if self.fail == "concurrent":
                raise renew.Problem("409")
            return {"revision": 9}
        raise AssertionError(path)


class Rotation(unittest.TestCase):
    def setUp(self):
        self.material = ("test certificate", "test key", b"new", time.time() + 3600 * 24 * 30)
        delay = patch.object(renew.time, "sleep")
        delay.start()
        self.addCleanup(delay.stop)

    def deploy(self, api, responses, args=None):
        with patch.object(renew, "probe", side_effect=responses):
            renew.deploy(args or cli(), api, api.original, self.material)

    def test_replace(self):
        api = API()
        original = copy.deepcopy(api.original)
        self.deploy(api, [b"old", b"new"])
        self.assertEqual(api.original, original)
        self.assertEqual([p for p, _ in api.calls], [
            "/certificates", "/certificates/import", "/preview", "/publish"])
        req = api.calls[-1][1]
        self.assertEqual(req["baseRevision"], 7)
        self.assertEqual(req, api.calls[-2][1])
        self.assertEqual(req["config"]["certificates"][0]["certFile"], "new.pem")
        self.assertNotIn("test key", str(req))

    def test_already_applied(self):
        api = API()
        self.deploy(api, [b"new"])
        self.assertEqual(api.calls, [])

    def test_preview_blocks(self):
        api = API("preview")
        with self.assertRaisesRegex(renew.Problem, "警告"):
            self.deploy(api, [b"old"])
        self.assertEqual(api.calls[-1][0], "/preview")

    def test_reconcile_lost_publish_response(self):
        api = API("lost")
        self.deploy(api, [b"old", b"new"])
        self.assertEqual(api.calls[-1][0], "/config")

    def test_stale_publish_does_not_undo_other_release(self):
        api = API("stale")
        with self.assertRaisesRegex(renew.Problem, "stale"):
            self.deploy(api, [b"old"])
        self.assertNotIn("/rollback", [p for p, _ in api.calls])

    def test_tls_failure_rolls_back_with_cas(self):
        api = API()
        with self.assertRaisesRegex(renew.Problem, "恢复版本 7"):
            self.deploy(api, [b"old", OSError(), b"old", b"old"])
        path, body = api.calls[-1]
        self.assertEqual(path, "/rollback")
        self.assertEqual((body["baseRevision"], body["revision"]), (8, 7))

    def test_concurrent_release_prevents_rollback(self):
        api = API("concurrent")
        with self.assertRaisesRegex(renew.Problem, "回滚未确认"):
            self.deploy(api, [b"old"] * 4)
        self.assertEqual([p for p, _ in api.calls].count("/rollback"), 1)

    def test_first_binding_is_explicit(self):
        api = API()
        api.original["config"]["listeners"][0]["certificateIds"] = ["other"]
        api.original["config"]["certificates"][0]["id"] = "other"
        with self.assertRaisesRegex(renew.Problem, "--listener"):
            self.deploy(api, [])
        self.assertEqual(api.calls, [])
        self.deploy(api, [b"new"], cli("--listener", "edge"))
        self.assertEqual(api.calls[-1][1]["config"]["listeners"][0]["certificateIds"],
                         ["other", "demo"])

    def test_new_listener_and_cert_require_port_acknowledgement(self):
        api = API()
        api.original["config"] = {"listeners": [], "certificates": []}
        args = cli("--listener", "edge", "--create-bind", "127.0.0.1", "--create-port", "8443")
        with self.assertRaisesRegex(renew.Problem, "--allow-warnings"):
            self.deploy(api, [], args)
        self.assertEqual(api.calls, [])
        args.allow_warnings = True
        self.deploy(api, [b"new"], args)
        listener = api.calls[-1][1]["config"]["listeners"][0]
        self.assertEqual(listener["certificateIds"], ["demo"])
        self.assertEqual(listener["port"], 8443)
        self.assertEqual(listener["protocol"], "https")

    def test_remote_http_denied(self):
        with self.assertRaisesRegex(renew.Problem, "HTTPS"):
            renew.Management("http://example.com", "dummy", None)

    def test_webroot_command_rejects_wildcard(self):
        args = cli("--source", "webroot", "--domain", "*.example.com",
                   "--email", "admin@example.com", "--agree-tos", "--webroot", "/tmp/acme")
        with self.assertRaisesRegex(renew.Problem, "通配符"):
            renew.certbot_command(args)
        args.domain = ["demo.example.com"]
        self.assertIn("--webroot", renew.certbot_command(args))

    def test_dns_plugin_offline(self):
        with tempfile.TemporaryDirectory() as td, patch.object(renew.subprocess, "run") as proc, \
                patch.object(renew, "Management") as api:
            args = cli("--source", "dns", "--domain", "*.example.com", "--dns-plugin",
                       "dns-cloudflare", "--dns-credentials", "dns.ini",
                       "--config-dir", td, "--agree-tos", "--email", "admin@example.com")
            self.assertIn("--dns-cloudflare-credentials", renew.certbot_command(args))
            self.assertEqual(renew.run(args), 0)
            proc.assert_not_called()
            api.assert_not_called()

    def test_certbot_does_not_inherit_gatepine_secrets(self):
        args = cli("--source", "webroot", "--domain", "demo.example.com",
                   "--email", "admin@example.com", "--agree-tos", "--webroot", "/tmp/acme")
        with patch.dict(os.environ, {"GATEPINE_TOKEN": "dummy"}), \
                patch.object(renew.subprocess, "run") as proc:
            renew.issue(args)
            self.assertNotIn("GATEPINE_TOKEN", proc.call_args.kwargs["env"])


class ScheduledRenewal(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.token = Path(folder.name) / "key"
        self.token.write_text("test-first")
        self.token.chmod(0o600)
        self.args = cli("--source", "webroot", "--webroot", folder.name,
                        "--email", "admin@example.com", "--agree-tos", "--domain", "demo.example",
                        "--watch", "--apply", "--token-file", str(self.token))
        self.info = {"id": "demo", "names": ["demo.example"]}
        self.state = API().original
        self.calls = []

    def expire(self, seconds):
        self.info["expiresAt"] = datetime.fromtimestamp(1700000000 + seconds, timezone.utc).isoformat()

    def api(self, path, data=None):
        self.calls.append(path)
        return {"/me": {"role": "admin"}, "/config": self.state, "/certificates": [self.info]}[path]

    def test_invalid_settings_do_not_call_management(self):
        for opts in (["--watch"], ["--watch", "--apply"], ["--interval-hours", "0"],
                     ["--interval-hours", "25"], ["--renew-before-days", "0"],
                     ["--renew-before-days", "91"], ["--renew-before-days", "30", "--allow-warnings"]):
            with self.subTest(opts=opts), self.assertRaises(renew.Problem):
                renew.settings(cli("--pem-dir", "example", *opts))

    def test_next_tick_reloads_key_and_checks_exact_expiry(self):
        self.expire(30 * 86400 + 1)

        def timeout(seconds):
            self.assertEqual(seconds, 12 * 3600)
            if stop.wait.call_count == 1:
                self.assertEqual(self.calls, ["/me", "/config", "/certificates"])
                issue.assert_not_called()
                self.token.write_text("test-second")
                self.expire(30 * 86400)
                return False
            return True

        stop = Mock()
        stop.is_set.return_value = False
        stop.wait.side_effect = timeout
        with patch.object(renew, "Management", return_value=self.api) as auth, \
                patch.object(renew, "issue") as issue, \
                patch.object(renew, "inspect", return_value=("", "", b"", 1800000000)), \
                patch.object(renew.time, "time", return_value=1700000000), \
                patch.object(renew, "deploy") as deploy:
            self.assertEqual(renew.watch(self.args, stop), 0)
            self.assertEqual(stop.wait.call_count, 2)
            self.assertEqual([c.args[1] for c in auth.call_args_list], ["test-first", "test-second"])
            issue.assert_called_once()
            deploy.assert_called_once()

    def test_failed_cycle_waits_and_redacts_errors(self):
        self.args.interval_hours = 1
        stop = Mock()
        stop.is_set.return_value = False
        stop.wait.side_effect = [False, True]
        with patch.object(renew, "run", side_effect=[OSError("test-first"), 0]), \
                contextlib.redirect_stderr(io.StringIO()) as err:
            renew.watch(self.args, stop)
            self.assertEqual([c.args[0] for c in stop.wait.call_args_list], [3600, 3600])
            self.assertNotIn("test-first", err.getvalue())

    def test_missing_metadata_or_domain_mismatch_refuses_issuance(self):
        with patch.object(renew, "Management", return_value=self.api), patch.object(renew, "issue") as issue:
            with self.assertRaisesRegex(renew.Problem, "有效期"):
                renew.run(self.args)
            self.expire(3600)
            self.info["names"].append("second.example")
            with self.assertRaisesRegex(renew.Problem, "域名集合"):
                renew.run(self.args)
            self.info["names"] = ["other.example"]
            with self.assertRaisesRegex(renew.Problem, "SNI"):
                renew.run(self.args)
            issue.assert_not_called()

    def test_removed_binding_stays_removed(self):
        self.state["config"]["listeners"][0]["certificateIds"] = []
        self.args.listener = "edge"
        with patch.object(renew, "Management", return_value=self.api), patch.object(renew, "issue") as issue:
            with self.assertRaisesRegex(renew.Problem, "已绑定"):
                renew.run(self.args)
            issue.assert_not_called()

    def test_issuance_never_uses_mixed_revisions(self):
        self.expire(3600)
        self.info["revision"] = self.state["revision"] + 1
        with patch.object(renew, "Management", return_value=self.api), patch.object(renew, "issue") as issue:
            with self.assertRaisesRegex(renew.Problem, "配置版本"):
                renew.run(self.args)
            issue.assert_not_called()

    def test_systemd_template_maps_to_watch_options(self):
        folder = Path(renew.__file__).resolve().parents[1] / "deploy/systemd"
        settings = dict(line.split("=", 1) for line in (folder / "portal.conf.example").read_text().splitlines()
                        if line and not line.startswith("#"))
        unit = (folder / "gatepine-renew@.service").read_text()
        command = unit.replace(chr(92) + "\n", " ").split("ExecStart=", 1)[1].splitlines()[0]
        parts = shlex.split(Template(command.replace("%i", "portal")).substitute(settings))
        args = renew.parser().parse_args(parts[4:])
        self.assertTrue(args.apply and args.watch)
        self.assertEqual(renew.settings(args), Path("/var/lib/gatepine-renew/portal/config/live/portal"))
        self.assertEqual(args.domain, [args.sni])
        self.assertEqual(args.token_file, Path("/etc/gatepine-renew/portal.token"))
        self.assertIn("--work-dir", renew.certbot_command(args))

    @unittest.skipUnless(os.name == "posix", "requires SIGTERM")
    def test_watch_cli_exits_during_interval_without_waiting_for_timeout(self):
        self.token.unlink()
        cmd = [sys.executable, "-B", "-u", renew.__file__, "--watch", "--apply", "--id", "demo",
               "--sni", "demo.example", "--pem-dir", str(self.token.parent), "--token-file", str(self.token)]
        with subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as proc:
            watchdog = threading.Timer(10, proc.kill)
            watchdog.start()
            try:
                self.assertIn("demo", proc.stdout.readline())
                self.assertIn("重试", proc.stdout.readline())
                proc.terminate()
                self.assertEqual(proc.wait(timeout=3), 0)
            finally:
                watchdog.cancel()
                if proc.poll() is None:
                    proc.kill()

    @unittest.skipUnless(os.name == "posix", "requires POSIX access modes")
    def test_readable_key_rejected(self):
        self.token.chmod(0o644)
        with patch.object(renew, "Management") as auth:
            with self.assertRaisesRegex(renew.Problem, "属主"):
                renew.run(self.args)
            auth.assert_not_called()

    def test_no_shortening_existing_validity(self):
        with patch.object(renew, "probe", return_value=b"old"):
            with self.assertRaisesRegex(renew.Problem, "有效期"):
                renew.deploy(self.args, self.api, self.state, ("", "", b"other", 10), 11)
            self.assertEqual(self.calls, [])


@unittest.skipUnless(os.name == "posix", "requires POSIX lock and directory descriptors")
class StatusReport(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.reports = self.root / "reports"
        self.reports.mkdir(mode=0o750)
        self.token = self.root / "key"
        self.token.write_text("private-demo")
        self.token.chmod(0o600)
        self.args = cli("--apply", "--pem-dir", str(self.root), "--token-file", str(self.token),
                        "--status-dir", str(self.reports))
        self.path = self.reports / "demo.json"
        self.api = API()
        self.clock = 1700000000
        self.material = ("private-certificate", "private-key", b"new", self.clock + 12 * 86400)
        active = contextlib.ExitStack()
        self.addCleanup(active.close)
        active.enter_context(patch.object(renew.time, "time", side_effect=lambda: self.clock))
        active.enter_context(patch.object(renew.time, "sleep"))
        self.management = active.enter_context(patch.object(renew, "Management", return_value=self.call))
        self.inspect = active.enter_context(patch.object(renew, "inspect", return_value=self.material))
        self.probe = active.enter_context(patch.object(renew, "probe", return_value=b"new"))

    def load(self):
        data = self.path.read_bytes()
        self.assertLessEqual(len(data), 1024)
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o640)
        for token in (b"private", b"demo.example", b"127.0.0.1", str(self.root).encode()):
            self.assertNotIn(token, data)
        return json.loads(data)

    def call(self, path, data=None):
        if path == "/me":
            self.assertEqual(self.load()["status"], "checking")
            return {"role": "admin"}
        if path == "/config":
            return self.api.original
        if path == "/certificates":
            return [{"id": "demo", "daysLeft": 5, "names": ["demo.example"],
                     "revision": 7, "expiresAt": renew.utc_stamp(self.clock + 5 * 86400)}]
        return self.api(path, data)

    def test_verified_check_then_failure_preserves_only_success_and_verification(self):
        self.assertEqual(renew.run(self.args), 2)
        stamp = "2023-11-14T22:13:20Z"
        self.assertEqual(self.load(), {"version": 1, "id": "demo", "status": "unchanged",
                                      "attemptedAt": stamp, "lastSuccessAt": stamp,
                                      "lastVerifiedAt": stamp, "warning": True, "revision": 7})
        self.clock += 3600
        self.args.watch = True
        self.management.side_effect = OSError("private-token")
        with contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(renew.cycle(self.args), 1)
            self.assertNotIn("private", err.getvalue())
        current = self.load()
        self.assertEqual(current, {"version": 1, "id": "demo", "status": "failed",
                                   "attemptedAt": renew.utc_stamp(self.clock), "warning": False,
                                   "lastSuccessAt": stamp, "lastVerifiedAt": stamp,
                                   "errorCode": "access",
                                   "nextCheckAt": renew.utc_stamp(self.clock + 12 * 3600)})
        self.management.side_effect = None
        self.args.renew_before_days = 2
        self.assertEqual(renew.run(self.args), 2)
        recovered = self.load()
        self.assertEqual(recovered["status"], "not_due")
        self.assertNotIn("errorCode", recovered)
        self.assertEqual(recovered["lastVerifiedAt"], stamp)
        self.assertEqual(recovered["lastSuccessAt"], renew.utc_stamp(self.clock))
        self.assertTrue(recovered["warning"])
        self.assertEqual(self.probe.call_count, 1)
        self.assertEqual(self.inspect.call_count, 1)

    def test_report_distinguishes_deployed_rolled_back_and_unconfirmed(self):
        self.probe.side_effect = [b"old", b"new"]
        self.assertEqual(renew.run(self.args), 2)
        success = self.load()
        self.assertEqual((success["status"], success["revision"]), ("deployed", 8))
        for failure, code, revision in ((None, "tls_rollback", 9),
                                        ("concurrent", "rollback_unconfirmed", None),
                                        ("preview", "preview", None),
                                        ("stale", "publish", None)):
            self.api = API(failure)
            self.clock += 3600
            self.probe.side_effect = [b"old"] * 4
            with self.subTest(failure=failure), self.assertRaises(renew.Problem):
                renew.run(self.args)
            report = self.load()
            self.assertEqual((report["status"], report["errorCode"]), ("failed", code))
            self.assertEqual(report.get("revision"), revision)
            self.assertEqual(report["lastVerifiedAt"], success["lastVerifiedAt"])

    def test_failed_issue_and_inspection_never_serialize_exception_details(self):
        self.inspect.side_effect = ValueError("private-certificate")
        with self.assertRaises(ValueError):
            renew.run(self.args)
        self.assertEqual(self.load()["errorCode"], "inspect")
        a = cli("--source", "webroot", "--domain", "demo.example", "--email", "demo@example.com",
                "--agree-tos", "--webroot", str(self.root), "--apply", "--token-file", str(self.token),
                "--status-dir", str(self.reports))
        with patch.object(renew, "issue", side_effect=renew.Problem("private-error")), \
                self.assertRaises(renew.Problem):
            renew.run(a)
        self.assertEqual(self.load()["errorCode"], "issue")

    def test_lock_independence_and_interrupted_atomic_write(self):
        other = copy.copy(self.args)
        other.id = "demo-2"
        with renew.reporting(self.args) as attempt:
            with self.assertRaisesRegex(renew.Problem, "正在进行"):
                renew.run(self.args)
            with renew.reporting(other) as second:
                second.status = "not_due"
            self.assertEqual(self.load()["status"], "checking")
            attempt.status = "not_due"
        self.assertEqual(json.loads((self.reports / "demo-2.json").read_bytes())["id"], "demo-2")
        old = self.path.read_bytes()
        with patch.object(os, "replace", side_effect=OSError("private")), \
                self.assertRaisesRegex(renew.Problem, "无法初始化"):
            renew.run(self.args)
        self.management.assert_not_called()
        self.assertEqual(self.path.read_bytes(), old)
        self.assertFalse(list(self.reports.glob("*.tmp")))

    def test_invalid_destination_or_stale_file_never_reaches_management(self):
        for change in ({"apply": False}, {"status_dir": Path("relative")}, {"id": "../demo"}):
            a = copy.copy(self.args)
            vars(a).update(change)
            with self.subTest(change=change), self.assertRaises(renew.Problem):
                renew.run(a)
        self.reports.chmod(0o770)
        with self.assertRaises(renew.Problem):
            renew.run(self.args)
        self.reports.chmod(0o750)
        self.path.symlink_to(self.token)
        with self.assertRaises(renew.Problem):
            renew.run(self.args)
        self.assertEqual(self.token.read_text(), "private-demo")
        self.path.unlink()
        for raw in (b"private", b"X" * 1025,
                    b'{"version":1,"id":"other","status":"checking"}',
                    b'{"version":1,"id":"demo","status":"not_due","lastSuccessAt":"private"}'):
            self.path.write_bytes(raw)
            self.path.chmod(0o640)
            with self.assertRaises(renew.Problem):
                renew.run(self.args)
            self.assertEqual(self.path.read_bytes(), raw)
        self.management.assert_not_called()


@unittest.skipUnless(shutil.which("openssl"), "requires local openssl fixture generator")
class OfflineTLS(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory()
        cls.dir = Path(cls.temp.name)
        cls.ca = cls.dir / "fullchain.pem"
        cls.key = cls.dir / "privkey.pem"
        cfg = cls.dir / "fixture.conf"
        cfg.write_text("""[req]
prompt=no
distinguished_name=dn
x509_extensions=ext
[dn]
CN=demo.example
[ext]
subjectAltName=DNS:demo.example
basicConstraints=critical,CA:FALSE
extendedKeyUsage=serverAuth
""")
        subprocess.run(["openssl", "req", "-new", "-x509", "-nodes", "-newkey", "rsa:2048",
                        "-config", str(cfg), "-days", "3", "-out", str(cls.ca),
                        "-keyout", str(cls.key)], check=True, capture_output=True)

    @classmethod
    def tearDownClass(cls):
        cls.temp.cleanup()

    def test_offline_expiry_without_network_or_api(self):
        with patch.object(renew, "Management") as api, patch.object(socket, "create_connection") as conn:
            args = cli("--pem-dir", str(self.dir), "--ca-file", str(self.ca))
            with contextlib.redirect_stderr(io.StringIO()) as warning:
                self.assertEqual(renew.run(args), 2)
                self.assertIn("到期", warning.getvalue())
            api.assert_not_called()
            conn.assert_not_called()

    def test_hostname_and_chain_trust_required(self):
        with self.assertRaises(ssl.SSLCertVerificationError):
            renew.inspect(self.dir, "other.example", self.ca)
        with self.assertRaises(ssl.SSLCertVerificationError):
            renew.inspect(self.dir, "demo.example", None)

    @unittest.skipUnless(os.environ.get("GATEPINE_TEST_BINARY"), "set GATEPINE_TEST_BINARY")
    def test_live_renewal_and_challenge_mapping(self):
        from scripts import smoke

        ports = smoke.fixture_ports()
        with tempfile.TemporaryDirectory() as td, smoke.gateway(
                os.environ["GATEPINE_TEST_BINARY"], td, ports["admin"], False) as guest:
            admin = guest.session("renewadmin", smoke.random_password(), "admin", bootstrap=True)
            token = admin.call("/tokens", {"name": "rotation", "role": "admin"})["token"]
            acme = Path(td, "sites/acme")
            acme.mkdir(parents=True)
            (acme / "proof").write_text("test")
            config = admin.call("/config")["config"]
            config["listeners"] = [{"id": "web", "protocol": "http", "bind": smoke.LOCAL,
                                    "port": ports["web"]}]
            prefix = "/.well-known/acme-challenge"
            config["routes"] = [{"id": "challenge", "action": "static", "host": smoke.HOST,
                                 "pathPrefix": prefix, "methods": ["GET", "HEAD"],
                                 "listenerId": "web", "mount": "acme", "stripPrefix": True}]
            admin.call("/publish", {"baseRevision": 0, "config": config, "reason": "fixture"})
            self.assertEqual(smoke.fetch(ports["web"], prefix + "/proof")[1], b"test")
            args = cli("--admin", "http://127.0.0.1:" + str(ports["admin"]), "--apply",
                       "--pem-dir", str(self.dir), "--ca-file", str(self.ca), "--warn-days", "0",
                       "--listener", "edge", "--create-bind", smoke.LOCAL, "--allow-warnings",
                       "--create-port", str(ports["secure"]), "--port", str(ports["secure"]))
            with patch.dict(os.environ, {"GATEPINE_TOKEN": token}):
                self.assertEqual(renew.run(args), 0)
                self.assertEqual(renew.run(args), 0)
                self.assertEqual(admin.call("/config")["revision"], 2)
                args.port = ports["tunnel"]
                with patch.object(renew.time, "sleep"), self.assertRaisesRegex(renew.Problem, "恢复版本 2"):
                    renew.run(args)
            self.assertEqual(admin.call("/config")["revision"], 4)
            args.port = ports["secure"]
            self.assertEqual(renew.probe(args), renew.inspect(self.dir, "demo.example", self.ca)[2])

    @unittest.skipUnless(os.environ.get("GATEPINE_TEST_BINARY"), "set GATEPINE_TEST_BINARY")
    @unittest.skipUnless(os.name == "posix", "requires POSIX status reports")
    def test_live_watch_rotates_once_and_skips_next_cycle(self):
        from scripts import smoke

        ports = smoke.fixture_ports()
        with tempfile.TemporaryDirectory() as td, tempfile.TemporaryDirectory() as reports, smoke.gateway(
                os.environ["GATEPINE_TEST_BINARY"], td, ports["admin"], False,
                extra_env={"GATEPINE_RENEWAL_DIR": reports}) as guest:
            admin = guest.session("timeradmin", smoke.random_password(), "admin", bootstrap=True)
            grant = {"name": "timer", "role": "admin", "ttlDays": 1,
                     "scopes": ["config:read", "config:write", "certificates:write"]}
            token = Path(td) / "renew.token"
            token.write_text(admin.call("/tokens", grant)["token"])
            token.chmod(0o600)
            common = ["--admin", "http://127.0.0.1:" + str(ports["admin"]), "--apply",
                      "--token-file", str(token), "--listener", "edge", "--warn-days", "0",
                      "--port", str(ports["secure"])]
            self.assertEqual(renew.run(cli(*common, "--pem-dir", str(self.dir), "--ca-file", str(self.ca),
                                           "--create-bind", smoke.LOCAL, "--allow-warnings",
                                           "--create-port", str(ports["secure"]))), 0)
            pem = Path(td) / "fullchain.pem"
            subprocess.run(["openssl", "req", "-new", "-x509", "-nodes", "-newkey", "rsa:2048",
                            "-config", str(self.dir / "fixture.conf"), "-days", "60", "-out", str(pem),
                            "-keyout", str(Path(td) / "privkey.pem")], check=True, capture_output=True)
            self.assertEqual(admin.call("/certificates")[0]["renewal"], {"status": "unavailable"})
            args = cli(*common, "--watch", "--pem-dir", td, "--ca-file", str(pem), "--status-dir", reports)
            stop = Mock()
            stop.is_set.return_value = False
            stop.wait.side_effect = [False, True]
            with patch.object(renew, "inspect", wraps=renew.inspect) as inspection:
                renew.watch(args, stop)
                inspection.assert_called_once()
            self.assertEqual(admin.call("/config")["revision"], 2)
            self.assertEqual(renew.probe(args), renew.inspect(Path(td), "demo.example", pem)[2])
            info = admin.call("/certificates")[0]
            report = info["renewal"]
            self.assertEqual(info["revision"], 2)
            self.assertEqual(report, json.loads(Path(reports, "demo.json").read_bytes()))
            self.assertEqual(report["status"], "not_due")
            self.assertEqual(report["revision"], 2)
            self.assertIn("lastVerifiedAt", report)
            self.assertIn("nextCheckAt", report)
            Path(reports, "demo.json").write_text('{"id":"demo","key":"private"}')
            broken = admin.call("/certificates")[0]
            self.assertEqual(broken["renewal"], {"status": "unavailable"})
            self.assertEqual(broken["status"], "valid")

    def test_real_loopback_probe_matches_candidate(self):
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain(self.ca, self.key)
        expected = renew.inspect(self.dir, "demo.example", self.ca)[2]
        with socket.socket() as server:
            server.bind(("127.0.0.1", 0))
            server.listen()
            server.settimeout(5)

            def accept():
                conn, _ = server.accept()
                with ctx.wrap_socket(conn, server_side=True):
                    pass

            worker = threading.Thread(target=accept)
            worker.start()
            try:
                args = cli("--port", str(server.getsockname()[1]), "--ca-file", str(self.ca))
                self.assertEqual(renew.probe(args), expected)
            finally:
                worker.join(timeout=6)


if __name__ == "__main__":
    unittest.main()
