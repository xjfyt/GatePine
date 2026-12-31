"""Offline contract tests for custom ACME directories. No Certbot or network."""
import contextlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest
from unittest.mock import Mock, patch

from scripts import renew


DIRECTORY = "https://acme.example.org:8443/dir"
CONFIG = "/var/lib/gatepine/acme internal"


def cli(*options, source="webroot"):
    argv = ["--id", "demo", "--sni", "demo.example", "--source", source]
    if source == "pem":
        argv.extend(["--pem-dir", "/srv/certs"])
    else:
        argv.extend(["--email", "ops@example.org", "--agree-tos", "--domain", "demo.example"])
        if source == "webroot":
            argv.extend(["--webroot", "/srv/acme"])
        else:
            argv.extend(["--dns-plugin", "dns-cloudflare", "--dns-credentials", "/etc/dns.ini"])
    return renew.parser().parse_args([*argv, *options])


class DirectoryOptions(unittest.TestCase):
    def test_console_and_cli_use_the_same_input_examples(self):
        cases = json.loads((Path(__file__).parent / "fixtures/acme_cases.json").read_text(encoding="utf-8"))
        for valid in (True, False):
            prefix = "valid" if valid else "invalid"
            for key in ("Directories", "CaFiles"):
                for value in cases[prefix + key]:
                    if key == "Directories":
                        options = ["--acme-directory=" + value, "--config-dir", CONFIG]
                    else:
                        options = ["--acme-directory", DIRECTORY, "--config-dir", CONFIG,
                                   "--acme-ca-file=" + value]
                    with self.subTest(valid=valid, key=key, value=value):
                        if valid:
                            self.assertEqual(renew.settings(cli(*options)), Path(CONFIG, "live/demo"))
                        else:
                            with self.assertRaises(renew.Problem):
                                renew.settings(cli(*options))
                        if key == "CaFiles" and not valid:
                            with self.assertRaises(renew.Problem):
                                renew.settings(cli("--acme-directory", DIRECTORY, "--config-dir=" + value))

    def test_options_require_certbot_and_an_explicit_separate_config(self):
        custom = ["--acme-directory", DIRECTORY, "--config-dir", CONFIG]
        for args in [
            cli(*custom, source="pem"),
            cli("--acme-ca-file", "/etc/ca.pem", source="pem"),
            cli("--acme-ca-file", "/etc/ca.pem"),
            cli("--acme-directory=", "--config-dir", CONFIG),
            cli(*custom, "--acme-ca-file="),
            cli("--acme-directory", DIRECTORY),
            cli("--acme-directory", DIRECTORY, "--config-dir="),
            cli("--acme-directory", DIRECTORY, "--config-dir", "/etc/letsencrypt"),
        ]:
            with self.subTest(args=args), self.assertRaises(renew.Problem):
                renew.settings(args)

    def test_custom_dry_run_is_static_even_with_an_existing_certificate_tree(self):
        for source in ("webroot", "dns"):
            args = cli("--acme-directory", DIRECTORY, "--config-dir", CONFIG,
                       "--acme-ca-file", "/etc/Local CA/root.pem", source=source)
            command = renew.certbot_command(args)
            self.assertEqual(command.count("--server"), 1)
            self.assertEqual(command[command.index("--server") + 1], DIRECTORY)
            self.assertEqual(command[command.index("--config-dir") + 1], CONFIG)
            self.assertIn("--webroot" if source == "webroot" else "--dns-cloudflare", command)
            self.assertNotIn("--no-verify-ssl", command)
            with patch.object(Path, "stat", side_effect=AssertionError), \
                    patch.object(renew, "check_acme_files") as files, \
                    patch.object(renew, "inspect") as inspect, patch.object(renew, "Management") as api, \
                    patch.object(renew.subprocess, "run") as proc, contextlib.redirect_stdout(io.StringIO()) as log:
                self.assertEqual(renew.run(args), 0)
                for call in (files, inspect, api, proc):
                    call.assert_not_called()
                for value in (DIRECTORY, args.acme_ca_file, CONFIG):
                    self.assertNotIn(value, log.getvalue())

    def test_default_issuer_retains_old_environment_and_local_checks(self):
        args = cli()
        self.assertEqual(renew.settings(args), Path("/etc/letsencrypt/live/demo"))
        with patch.dict(os.environ, {"REQUESTS_CA_BUNDLE": "existing", "GATEPINE_TOKEN": "demo"}), \
                patch.object(renew.subprocess, "run") as proc:
            renew.issue(args)
            self.assertNotIn("--server", proc.call_args.args[0])
            env = proc.call_args.kwargs["env"]
            self.assertEqual(env["REQUESTS_CA_BUNDLE"], "existing")
            self.assertNotIn("GATEPINE_TOKEN", env)
        with patch.object(Path, "exists", return_value=True), \
                patch.object(renew, "inspect", return_value=("", "", b"", time.time() + 30 * 86400)) as inspect:
            self.assertEqual(renew.run(args), 0)
            inspect.assert_called_once()

    def test_invalid_directory_is_redacted_before_apply(self):
        private = "https://user:private@acme.example/dir?token=secret"
        args = cli("--acme-directory", private, "--config-dir", CONFIG, "--apply")
        with patch.object(renew, "Management") as api, patch.object(renew, "issue") as issue, \
                contextlib.redirect_stderr(io.StringIO()) as errors:
            self.assertEqual(renew.cycle(args), 1)
            for text in ("user", "private", "acme.example", "secret"):
                self.assertNotIn(text, errors.getvalue())
            api.assert_not_called()
            issue.assert_not_called()


@unittest.skipUnless(os.name == "posix", "uses POSIX report locks and absolute paths")
class CertificateTrust(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.ca = self.root / "private root.pem"
        self.config = self.root / "private config"
        self.reports = self.root / "reports"
        self.reports.mkdir(mode=0o700)
        self.args = cli("--apply", "--acme-directory", DIRECTORY, "--config-dir", str(self.config),
                        "--acme-ca-file", str(self.ca), "--ca-file", "/srv/ingress.pem",
                        "--admin-ca", "/srv/admin.pem", "--status-dir", str(self.reports))

    def failure(self):
        with contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(renew.cycle(self.args), 1)
        report = (self.reports / "demo.json").read_text()
        self.assertEqual(json.loads(report)["errorCode"], "issue")
        for value in (DIRECTORY, "private", str(self.root)):
            self.assertNotIn(value, report + err.getvalue())

    def test_missing_directory_or_malformed_ca_and_default_alias_fail_before_contact(self):
        with patch.object(renew, "Management") as api, patch.object(renew.subprocess, "run") as proc:
            self.failure()
            self.ca.mkdir()
            self.failure()
            self.ca.rmdir()
            self.ca.write_text("private data, not PEM")
            self.failure()
            self.args.acme_ca_file = None
            self.config.symlink_to("/etc/letsencrypt", target_is_directory=True)
            self.failure()
            api.assert_not_called()
            proc.assert_not_called()

    @unittest.skipUnless(shutil.which("openssl"), "requires a local PEM generator")
    def test_acme_trust_is_private_to_issuer_and_rechecked_each_cycle(self):
        subprocess.run(["openssl", "req", "-new", "-x509", "-nodes", "-newkey", "rsa:2048",
                        "-subj", "/CN=Example Test CA", "-days", "1", "-out", str(self.ca),
                        "-keyout", str(self.root / "fixture.key")], check=True, capture_output=True)
        state = {"revision": 7, "config": {"listeners": [
            {"protocol": "https", "id": "edge", "certificateIds": ["demo"]}]}}
        api = Mock(side_effect=[{"role": "admin"}, state])
        material = ("", "", b"", time.time() + 30 * 86400)
        with patch.dict(os.environ, {"REQUESTS_CA_BUNDLE": "existing", "GATEPINE_TOKEN": "private",
                                     "GATEPINE_OTHER": "private"}), \
                patch.object(renew, "Management", return_value=api) as management, \
                patch.object(renew, "inspect", return_value=material) as inspect, \
                patch.object(renew, "deploy") as deploy, patch.object(renew.subprocess, "run") as proc:
            self.assertEqual(renew.run(self.args), 0)
            management.assert_called_once_with(self.args.admin, "private", Path("/srv/admin.pem"))
            inspect.assert_called_once_with(self.config / "live/demo", "demo.example", Path("/srv/ingress.pem"), ())
            deploy.assert_called_once()
            argv = proc.call_args.args[0]
            self.assertEqual(argv[argv.index("--server") + 1], DIRECTORY)
            self.assertNotIn(str(self.ca), argv)
            self.assertNotIn("private", argv)
            env = proc.call_args.kwargs["env"]
            self.assertEqual(env["REQUESTS_CA_BUNDLE"], str(self.ca))
            self.assertEqual(os.environ["REQUESTS_CA_BUNDLE"], "existing")
            self.assertFalse(any(k.startswith("GATEPINE_") for k in env))
            self.ca.write_text("private replacement")
            self.failure()
            management.assert_called_once()
            proc.assert_called_once()

    def test_failed_certbot_keeps_its_command_and_diagnostics_out_of_reports(self):
        self.args.acme_ca_file = None
        state = {"revision": 7, "config": {"listeners": [
            {"protocol": "https", "id": "edge", "certificateIds": ["demo"]}]}}
        api = Mock(side_effect=[{"role": "admin"}, state])
        error = subprocess.CalledProcessError(1, ["certbot", "--server", DIRECTORY], stderr=b"private")
        with patch.object(renew, "Management", return_value=api), \
                patch.object(renew.subprocess, "run", side_effect=error) as proc, \
                patch.object(renew, "inspect") as inspect, patch.object(renew, "deploy") as deploy:
            self.failure()
            proc.assert_called_once()
            self.assertEqual(proc.call_args.kwargs["stderr"], subprocess.DEVNULL)
            inspect.assert_not_called()
            deploy.assert_not_called()


if __name__ == "__main__":
    unittest.main()
