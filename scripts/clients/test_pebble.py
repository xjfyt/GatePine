"""Pure GP-14 checks. No Docker daemon, network or account is required."""

import contextlib
import io
import os
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import Mock, patch

import pebble

SOURCE, GATEWAY, GUEST = (letter * 64 for letter in "abc")


def elf(machine=62):
    return b"\x7fELF\x02\x01" + bytes(12) + machine.to_bytes(2, "little")


def archive():
    data = io.BytesIO()
    with tarfile.open(fileobj=data, mode="w") as tar:
        info = tarfile.TarInfo("app")
        info.size = len(elf())
        tar.addfile(info, io.BytesIO(elf()))
    return data.getvalue()


class PebbleTests(unittest.TestCase):
    def setUp(self):
        self.docker = Mock()
        self.docker.image.side_effect = ["sha256:" + letter * 64 for letter in "def"]
        self.lab = pebble.Fixture(self.docker)
        self.lab.cli = Mock(side_effect=[archive(), b"", b"", b"", b"", pebble.RESULT + b"\n"])
        tag = self.lab.tag
        self.lab.containers = Mock(side_effect=[
            {}, {tag + "-source": SOURCE, tag + "-gateway": GATEWAY, tag + "-guest": GUEST}, {}])
        names = {tag + "-qa", tag + "-http"}
        self.lab.volumes = Mock(side_effect=[set(), {tag + "-qa"}, names, names, set()])
        self.docker.side_effect = ["linux/amd64\n" * 3, SOURCE, "", "", GATEWAY, "", "", GUEST,
                                   "", "", "", "", ""]
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        (root / "clients").mkdir()
        for name in ("smoke.py", "renew.py", "clients/pebble_guest.py"):
            (root / name).write_text("fixture")
        (root / "binary").write_bytes(elf())
        self.args = pebble.arguments(["--binary", str(root / "binary")])
        scripts = patch.object(pebble, "SCRIPTS", root)
        scripts.start()
        self.addCleanup(scripts.stop)

    def test_local_arguments_and_elf_platform(self):
        self.assertEqual(self.args.runtime, "rust:trixie")
        self.assertEqual(self.args.certbot, "certbot/certbot:v5.8.0")
        self.assertEqual(self.args.pebble, pebble.PEBBLE)
        self.assertEqual(pebble.platform(elf(183)), "linux/arm64")
        for data in (b"wrong", elf(8), elf()[:8]):
            with self.assertRaises(RuntimeError):
                pebble.platform(data)
        with contextlib.redirect_stderr(io.StringIO()):
            for flag in ("--admin=x", "--token=x", "--port=1", "--runtime=--pull", "--pebble=a,b"):
                with self.subTest(flag=flag), self.assertRaises(SystemExit):
                    pebble.arguments(["--binary", "unused", flag])

    def test_no_ports_host_paths_or_external_network(self):
        self.lab.run(self.args)
        calls = [c.args for c in self.docker.call_args_list]
        source, gateway, guest = [args for args in calls if args[0] == "create"]
        for args in (source, gateway, guest):
            for item in ("--pull=never", "--user=10001:10001", "--read-only", "--cap-drop=ALL",
                         "--security-opt=no-new-privileges", "--log-driver=none", self.lab.label):
                self.assertIn(item, args)
            self.assertFalse(any(a.startswith(("--publish", "--privileged", "type=bind")) for a in args))
            self.assertFalse(set(args) & {"-p", "-v"})
        self.assertIn("--network=none", source)
        self.assertIn("--network=none", gateway)
        self.assertIn("--network=container:" + GATEWAY, guest)
        self.assertIn("--env=GATEPINE_ACME_FIXTURE=1", guest)
        self.assertEqual(guest[-2:], ("-B", "/qa/pebble_guest.py"))
        self.assertTrue(any(a.endswith("dst=/data/sites/acme,readonly") for a in gateway))
        self.assertTrue(any(a.endswith("dst=" + pebble.CHALLENGE) for a in guest))
        self.assertTrue(any(a.endswith("dst=/qa,readonly") for a in guest))
        volumes = [args for args in calls if args[:2] == ("volume", "create")]
        self.assertEqual(len(volumes), 2)
        for args in volumes:
            self.assertIn("--opt=type=tmpfs", args)
            self.assertIn("uid=10001,gid=10001,mode=0700", " ".join(args))
        self.assertEqual([args for args in calls if args[0] == "start"], [("start", GATEWAY)])
        cli = self.lab.cli.call_args_list
        self.assertEqual(cli[0].args, ("cp", SOURCE + ":/app", "-"))
        self.assertEqual(cli[1].kwargs["data"], elf())
        self.assertEqual([c.args[-1] for c in cli[1:-1]],
                         ["/qa/pebble-cli", "/qa/smoke.py", "/qa/renew.py", "/qa/pebble_guest.py"])
        self.assertEqual(cli[-1].args, ("start", "-a", GUEST))
        self.assertEqual(cli[-1].kwargs["timeout"], 600)

    def test_wrong_machine_stops_before_creation(self):
        self.docker.side_effect = ["linux/amd64\nlinux/arm64\nlinux/amd64\n"]
        with self.assertRaisesRegex(RuntimeError, "incompatible"):
            self.lab.run(self.args)
        self.assertEqual(self.docker.call_count, 1)
        self.lab.cli.assert_not_called()

    def test_descriptor_passed_to_docker_transfers_the_complete_elf(self):
        payload = elf() + bytes(range(256)) * 256
        self.args.binary.write_bytes(payload)
        responses = iter(self.docker.side_effect)
        transfers = []

        def inspect(*args, **kwargs):
            if args[0] == "exec":
                self.assertEqual(args[-1], "/tmp/gatepine")
                fd = kwargs["data"].fileno()
                self.assertEqual(os.lseek(fd, 0, os.SEEK_CUR), 0)
                transfers.append(b"".join(iter(lambda: os.read(fd, 4096), b"")))
            return next(responses)

        self.docker.side_effect = inspect
        self.lab.run(self.args)
        self.assertEqual(transfers, [payload])

    def test_guest_failure_releases_dependents_before_volumes(self):
        self.lab.cli.side_effect = [archive(), b"", b"", b"", b"",
                                    RuntimeError("Docker operation failed at rollback (exit 1)")]
        with self.assertRaises(RuntimeError):
            self.lab.run(self.args)
        self.assertEqual(self.lab.stage, "rollback")
        self.assertEqual([c.args for c in self.docker.call_args_list[-5:]], [
            ("rm", "-fv", GUEST), ("rm", "-fv", GATEWAY), ("rm", "-fv", SOURCE),
            ("volume", "rm", self.lab.tag + "-http"), ("volume", "rm", self.lab.tag + "-qa")])

    def test_unrelated_names_and_invalid_ids_are_never_removed(self):
        self.lab.containers.side_effect = [{"foreign": GUEST, self.lab.tag + "-gateway": "bad"}, {}]
        self.lab.volumes.side_effect = [{"unrelated"}, set()]
        self.lab.cleanup()
        self.docker.assert_not_called()

    def test_extra_guest_output_prevents_success_and_is_not_echoed(self):
        self.lab.cli.side_effect = [archive(), b"", b"", b"", b"", b"unexpected\n" + pebble.RESULT]
        out, err = io.StringIO(), io.StringIO()
        with patch.object(pebble, "arguments", return_value=self.args), patch.object(pebble, "Docker"), \
                patch.object(pebble, "Fixture", return_value=self.lab), patch("signal.signal"), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            self.assertEqual(pebble.main(), 1)
        self.assertEqual((out.getvalue(), err.getvalue()), ("", "CHECK guest\n"))


if __name__ == "__main__":
    unittest.main()
