#!/usr/bin/env python3
"""Create a local Rust plugin using the same source as the SDK's Cargo example."""
import argparse
import json
import os
from pathlib import Path


SDK = Path(__file__).resolve().parents[1] / "plugins" / "sdk"
SAMPLE = SDK / "examples" / "starter"


def create(directory: Path) -> None:
    if not directory.name or directory.name == "..":
        raise ValueError("choose a new directory")
    target = directory.parent.resolve(strict=True) / directory.name
    sdk_path = os.path.relpath(SDK, target)
    if not sdk_path.isprintable():
        raise ValueError("use a printable path")
    manifest = f'''[package]
name = "team-plugin"
version = "0.1.0"
edition = "2024"
publish = false

[workspace]

[dependencies]
gatepine-plugin-sdk = {{ path = {json.dumps(sdk_path, ensure_ascii=False)} }}
tokio = {{ version = "1", features = ["macros", "rt", "signal", "time"] }}
'''
    files = {
        "Cargo.toml": manifest.encode(),
        ".gitignore": b"/target/\n*.sock\n",
    }
    for source in ("main.rs", "company.rs", "tests.rs"):
        files["src/" + source] = (SAMPLE / source).read_bytes()

    # Reserve the destination once. Never merge into an existing project.
    target.mkdir(mode=0o700)
    (target / "src").mkdir(mode=0o700)
    for name, content in files.items():
        with (target / name).open("xb") as output:
            output.write(content)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="new project under an existing directory")
    args = parser.parse_args()
    try:
        create(args.directory)
    except FileExistsError:
        parser.error("destination already exists, choose a new directory")
    except (OSError, RuntimeError, ValueError) as error:
        parser.error(f"cannot create plugin project: {error}")
    print("Created team-plugin. Run cargo test in the new directory.")


if __name__ == "__main__":
    main()
