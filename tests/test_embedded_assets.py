"""A cached console asset table must not read a different checkout."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
RUSTC = shutil.which("rustc")


@unittest.skipUnless(RUSTC and (ROOT / "build.rs").is_file(), "requires build.rs and rustc")
class EmbeddedAssets(unittest.TestCase):
    def test_cached_table_follows_compiling_package(self):
        def run(command, cwd, **params):
            subprocess.run(command, cwd=cwd, timeout=45, check=True, stdout=subprocess.PIPE,
                           env={**os.environ, **params})

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            first, other = root / "old tree", root / "new tree"
            builder = root / "embed"
            runner = root / "verify"
            for directory, data in [(first, b"old"), (other, b"current")]:
                assets = directory / "web/dist/assets"
                assets.mkdir(parents=True)
                (assets / "main.js").write_bytes(data)

            run([RUSTC, "--edition=2024", str(ROOT / "build.rs"), "-o", builder], root)
            run([builder], first, OUT_DIR=str(root))
            self.assertNotIn(str(first.resolve()), (root / "assets.rs").read_text())
            shutil.rmtree(first)
            (root / "test.rs").write_text('''
                include!("assets.rs");
                fn main() {
                    assert_eq!(asset("assets/main.js").unwrap(), b"current");
                    assert!(asset("main.js").is_none());
                }
            ''')
            run([RUSTC, "--edition=2024", "test.rs", "-o", runner], root,
                CARGO_MANIFEST_DIR=str(other))
            run([runner], other)
