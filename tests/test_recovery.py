"""Exercise offline backup, restore and the exclusive data-directory lock.

Set GATEPINE_TEST_BINARY to an already built local GatePine executable.
"""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.smoke import (  # noqa: E402
    HOST, LOCAL, PAGE, TIMEOUT, fetch, fixture_ports, gateway, random_password,
)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY to run isolated recovery checks")
class Recovery(unittest.TestCase):
    def test_cold_backup_and_repair(self):
        ports = fixture_ports()
        web, control = ports["web"], ports["admin"]
        config = {
            "listeners": [{"id": "web", "protocol": "http", "bind": LOCAL, "port": web}],
            "routes": [{"id": "site", "listenerId": "web", "host": HOST,
                        "pathPrefix": "/", "action": "static", "mount": "app"}],
        }
        password = random_password()
        with tempfile.TemporaryDirectory(prefix="gatepine-recovery-") as tmp:
            live, backup, restored = [Path(tmp).resolve() / n for n in ("live", "backup", "restored")]
            app = live / "sites/app"
            app.mkdir(parents=True)
            (app / "index.html").write_bytes(PAGE)
            with gateway(BINARY, live, control, False) as guest:
                admin = guest.session("owner", password, "admin", bootstrap=True)
                initial = admin.call("/publish", {
                    "baseRevision": 0, "config": config, "reason": "Initial static site",
                })
                self.assertEqual(initial["revision"], 1)
                self.assertEqual(fetch(web, "/")[1], PAGE)

            # Copy only after a graceful shutdown. Restore into a fresh empty
            # directory, with the original instance completely out of the path.
            shutil.copytree(live, backup)
            restored.mkdir()
            shutil.copytree(backup, restored, dirs_exist_ok=True)
            with gateway(BINARY, restored, control, True) as guest:
                fetch(control, "/healthz")
                admin = guest.session("owner", password, "admin")
                self.assertEqual(admin.call("/config")["config"], initial["config"])
                self.assertEqual(fetch(web, "/")[1], PAGE)

            # An incomplete volume must fail readiness, without losing access
            # to the saved revision or preventing the operator from repairing it.
            (restored / "sites/app").rename(restored / "sites/repaired")
            with gateway(BINARY, restored, control, True) as guest:
                fetch(control, "/healthz", 503)
                admin = guest.session("owner", password, "admin")
                state = admin.call("/config")
                self.assertFalse(state["ready"])
                self.assertEqual(state["revision"], 1)
                self.assertEqual(state["config"], initial["config"])
                state["config"]["routes"][0]["mount"] = "repaired"
                repaired = admin.call("/publish", {
                    "baseRevision": 1, "config": state["config"], "reason": "Repair site mount",
                })
                self.assertEqual(repaired["revision"], 2)
                fetch(control, "/healthz")
                self.assertEqual(fetch(web, "/")[1], PAGE)

            with gateway(BINARY, restored, control, True) as guest:
                admin = guest.session("owner", password, "admin")
                self.assertEqual(admin.call("/config"), repaired)
                self.assertEqual(admin.call("/revisions/1")["config"], initial["config"])
                self.assertEqual(fetch(web, "/")[1], PAGE)

    def test_exclusive_data_directory(self):
        with tempfile.TemporaryDirectory(prefix="gatepine-lock-") as tmp:
            port = fixture_ports()["admin"]
            with gateway(BINARY, tmp, port, False):
                # No business ports and a distinct ephemeral admin port ensure
                # the second startup fails on the lock rather than a bind error.
                second = subprocess.run(
                    [str(Path(BINARY).resolve()), "--data-dir", tmp, "--admin", LOCAL + ":0"],
                    cwd=tmp, capture_output=True, timeout=TIMEOUT, encoding="utf-8",
                    env={k: v for k, v in os.environ.items() if not k.startswith("GATEPINE_")},
                )
                self.assertNotEqual(second.returncode, 0)
                self.assertIn("数据目录正被其他实例使用", second.stderr)
                fetch(port, "/healthz")


if __name__ == "__main__":
    unittest.main()
