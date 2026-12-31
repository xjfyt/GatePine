"""The standalone project must use the checked SDK example without overwrites."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SDK = ROOT / "plugins" / "sdk"


class Starter(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.base = Path(temporary.name)

    def generate(self, target):
        return subprocess.run(
            [sys.executable, "-I", "-B", ROOT / "scripts/new-plugin.py", target],
            cwd=self.base, text=True, capture_output=True, timeout=10,
        )

    def test_detached_project_with_spaces_uses_local_sdk(self):
        target = self.base / 'team "one"'
        result = self.generate(target.name)
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = (target / "Cargo.toml").read_text()
        path, _ = json.JSONDecoder().raw_decode(manifest.split("path = ", 1)[1])
        relative = Path(path)
        self.assertFalse(relative.is_absolute())
        self.assertEqual((target / relative).resolve(), SDK)
        for name in ("main.rs", "company.rs", "tests.rs"):
            self.assertEqual((target / "src" / name).read_bytes(),
                             (SDK / "examples/starter" / name).read_bytes())
        self.assertFalse((target / "target").exists())

    def test_refuses_existing_directories_files_and_links(self):
        existing = self.base / "owned"
        existing.mkdir()
        sentinel = existing / "Cargo.toml"
        sentinel.write_text("keep")
        alias = self.base / "alias"
        alias.symlink_to(existing)
        broken = self.base / "broken"
        broken.symlink_to(self.base / "missing")
        for item in (existing, sentinel, alias, broken, self.base / "missing/child"):
            with self.subTest(item=item):
                self.assertNotEqual(self.generate(item).returncode, 0)
        self.assertEqual(sentinel.read_text(), "keep")
        self.assertEqual(list(existing.iterdir()), [sentinel])
        self.assertTrue(alias.is_symlink() and broken.is_symlink())
        self.assertFalse((self.base / "missing").exists())


if __name__ == "__main__":
    unittest.main()
