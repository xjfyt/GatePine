"""Exercise the disposable DNS fixture driver without Docker or a resolver."""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/dns-continuity.py"
SPEC = importlib.util.spec_from_file_location("dns_continuity", SCRIPT)
dns = importlib.util.module_from_spec(SPEC)
with patch.object(sys, "path", [str(SCRIPT.parent), *sys.path]):
    SPEC.loader.exec_module(dns)


class DnsDriver(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.work = self.root / "work"
        self.work.mkdir()
        self.neighbor = self.work / "hosts"
        self.neighbor.write_text("unrelated\n")
        stub = patch.object(dns.subprocess, "Popen")
        self.addCleanup(stub.stop)
        self.popen = stub.start()
        self.child = self.popen.return_value.__enter__.return_value
        self.child.stdin = io.StringIO()
        self.child.wait.return_value = 0

    def exercise(self, lines):
        self.child.stdout = lines
        output = io.StringIO()
        with patch.object(dns, "ROOT", self.root), contextlib.redirect_stdout(output):
            dns.run_container(SCRIPT, "fixture:local")
        return json.loads(output.getvalue())

    def tearDown(self):
        self.assertEqual(list(self.work.iterdir()), [self.neighbor])
        self.assertEqual(self.neighbor.read_text(), "unrelated\n")

    def test_read_only_isolated_mounts_and_updates_in_place(self):
        def replies():
            args = self.popen.call_args.args[0]
            for flag in ("--read-only", "--user=10001:10001", "--network=none", "--pull=never"):
                self.assertIn(flag, args)
            binds = [args[i + 1] for i, arg in enumerate(args) if arg == "--mount"]
            self.assertTrue(all(b.endswith(",readonly") for b in binds))
            folder, = self.work.glob("dns-continuity.*")
            hosts = folder / "hosts"
            for file, dest in ((hosts, "/etc/hosts"), (folder / "nsswitch.conf", "/etc/nsswitch.conf")):
                self.assertIn(f"type=bind,src={file},dst={dest},readonly", binds)
            self.assertEqual((folder / "nsswitch.conf").read_text(), "hosts: files\n")
            inode = hosts.stat().st_ino
            self.assertIn("127.0.0.1 grace.test", hosts.read_text())
            yield "gatepine-dns-switch expand\n"
            self.assertNotIn("grace.test", hosts.read_text())
            self.assertIn("127.0.0.2 multi.test", hosts.read_text())
            self.assertIn("127.0.0.1 multi.test", hosts.read_text())
            yield "gatepine-dns-switch remove\n"
            self.assertNotIn("127.0.0.1 multi.test", hosts.read_text())
            yield "gatepine-dns-switch recover\n"
            self.assertIn("127.0.0.1 grace.test", hosts.read_text())
            self.assertEqual(inode, hosts.stat().st_ino)
            yield 'gatepine-dns-result {"status":"passed"}\n'

        self.assertEqual(self.exercise(replies()), {"status": "passed"})
        self.assertEqual(self.child.stdin.getvalue(), "expand\nremove\nrecover\n")

    def test_reject_out_of_order_switch(self):
        with self.assertRaisesRegex(AssertionError, "unexpected mapping request"):
            self.exercise(["gatepine-dns-switch recover\n"])
        self.assertEqual(self.child.stdin.getvalue(), "")

    def test_premature_completion_is_not_a_pass(self):
        with self.assertRaisesRegex(AssertionError, "incomplete DNS verification"):
            self.exercise(['gatepine-dns-result {"status":"passed"}\n'])


if __name__ == "__main__":
    unittest.main()
