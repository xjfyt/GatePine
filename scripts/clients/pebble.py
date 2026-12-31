#!/usr/bin/env python3
"""Exercise HTTP-01 with trusted local Linux images, an ELF gateway and no external network."""

import argparse
import contextlib
from pathlib import Path
import re
import secrets
import signal
import sys
import tempfile

from protocols import require
from run import Docker

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
try:
    from verify_compact import LIMITS, USER, command, contents, image
finally:
    sys.path.pop(0)

PEBBLE = "ghcr.io/letsencrypt/pebble@sha256:0c81f05db371f436c97fb894bd6d2ab8fc9c8e2ce40f8bef8a8e15941bcd75ef"
RESULT = b'{"ok":true,"revision":7,"phases":10}'
CHALLENGE = "/srv/web/.well-known/acme-challenge"
START = ("while [ ! -x /tmp/gatepine ]; do sleep 0.1; done; "
         "exec /tmp/gatepine --admin 127.0.0.1:9080 --data-dir /data")
INSTALL = 'umask 077; cat > "$1"; chmod 500 "$1"'


def arguments(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--binary", required=True, type=Path, help="local Linux GatePine executable")
    parser.add_argument("--runtime", type=image, default="rust:trixie")
    parser.add_argument("--certbot", type=image, default="certbot/certbot:v5.8.0")
    parser.add_argument("--pebble", type=image, default=PEBBLE)
    return parser.parse_args(argv)


def platform(elf):
    require(elf[:6] == b"\x7fELF\x02\x01" and len(elf) >= 20, "expected Linux ELF")
    result = {62: "linux/amd64", 183: "linux/arm64"}.get(int.from_bytes(elf[18:20], "little"))
    require(result, "unsupported architecture")
    return result


class Fixture:
    def __init__(self, docker):
        self.docker = docker
        self.tag = "gp14-" + secrets.token_hex(12)
        self.label = "org.gatepine.gp14=" + self.tag
        self.stage = "images"

    def cli(self, *args, **kwargs):
        return command([*self.docker.prefix, *args], self.docker.env, **kwargs)

    def containers(self):
        rows = self.docker("ps", "-a", "--no-trunc", "--filter", "label=" + self.label,
                           "--format", "{{.Names}} {{.ID}}").splitlines()
        return dict(row.split() for row in rows)

    def volumes(self):
        return set(self.docker("volume", "ls", "-q", "--filter", "label=" + self.label).split())

    def cleanup(self):
        # The label also finds a container left by an interrupted create/start.
        previous, self.stage = self.stage, "cleanup"
        containers, volumes = self.containers(), self.volumes()
        with contextlib.ExitStack() as stack:
            for suffix in ("-qa", "-http"):
                if self.tag + suffix in volumes:
                    stack.callback(self.docker, "volume", "rm", self.tag + suffix, timeout=45)
            for suffix in ("-source", "-gateway", "-guest"):
                cid = containers.get(self.tag + suffix)
                if cid and re.fullmatch("[0-9a-f]{64}", cid):
                    stack.callback(self.docker, "rm", "-fv", cid, timeout=45)
        require(not self.containers() and not self.volumes(), "fixture resources remain")
        self.stage = previous

    def volume(self, suffix, options):
        # Docker owns the RAM-backed mounts. No host paths, chown or root helper.
        name = self.tag + suffix
        self.docker("volume", "create", "--label", self.label, "--driver=local", "--opt=type=tmpfs",
                    "--opt=device=tmpfs", "--opt=o=uid=10001,gid=10001,mode=0700,nodev,nosuid," + options, name)
        require(name in self.volumes(), "volume ownership mismatch")
        return "type=volume,volume-nocopy,src=" + name + ",dst="

    def create(self, role, *args):
        cid = self.docker("create", *LIMITS, "--memory-swap=512m", "--init", "--user=" + USER,
                          "--label", self.label, "--name", self.tag + "-" + role,
                          "--env=HOME=/tmp", "--tmpfs=/tmp:rw,exec,nodev,nosuid,size=192m,mode=1777",
                          *args, timeout=45).strip()
        require(re.fullmatch("[0-9a-f]{64}", cid), "invalid container ID")
        return cid

    def run(self, args):
        require(args.binary.is_file(), "local executable required")
        # Docker receives the actual descriptor as stdin. Buffered read-ahead
        # can advance its underlying offset even after a logical seek(0).
        with args.binary.open("rb", buffering=0) as binary:
            target = platform(binary.read(20))
            binary.seek(0)
            runtime, certbot, pebble = [self.docker.image(tag) for tag in
                                        (args.runtime, args.certbot, args.pebble)]
            platforms = self.docker("image", "inspect", "--format", "{{.Os}}/{{.Architecture}}",
                                    runtime, certbot, pebble).splitlines()
            require(platforms == [target] * 3, "incompatible images")
            require(not self.containers() and not self.volumes(), "fixture label already in use")
            try:
                self.start(binary, target, runtime, certbot, pebble)
            finally:
                self.cleanup()

    def start(self, binary, target, runtime, certbot, pebble):
        self.stage = "source"
        source = self.create("source", "--network=none", pebble)
        # Read the static binary without starting the image or extracting its filesystem.
        executable = contents(self.cli("cp", source + ":/app", "-"), "/app")
        require(platform(executable) == target, "incompatible Pebble executable")
        self.stage = "volumes"
        qa = self.volume("-qa", "exec,size=64m") + "/qa"
        web = self.volume("-http", "noexec,size=4m")
        self.stage = "gateway"
        gateway = self.create(
            "gateway", "--network=none", "--add-host=portal.example.test:127.0.0.1",
            "--env=TOKIO_WORKER_THREADS=2", "--tmpfs=/data:rw,nodev,nosuid,size=96m,mode=1777",
            "--mount", qa, "--mount", web + "/data/sites/acme,readonly",
            "--entrypoint=/bin/sh", runtime, "-ec", START)
        self.docker("start", gateway, timeout=45)
        install = ["exec", "-i", gateway, "sh", "-ec", INSTALL, "install"]
        self.cli(*install, "/qa/pebble-cli", data=executable)
        for name in ("smoke.py", "renew.py", "clients/pebble_guest.py"):
            file = SCRIPTS / name
            require(file.is_file() and not file.is_symlink(), "missing fixture source")
            self.cli(*install, "/qa/" + file.name, data=file.read_bytes())
        self.docker(*install, "/tmp/gatepine", data=binary, timeout=60)

        self.stage = "guest"
        guest = self.create(
            "guest", "--network=container:" + gateway, "--env=GATEPINE_ACME_FIXTURE=1",
            "--env=PYTHONPATH=/qa", "--mount", qa + ",readonly", "--mount", web + CHALLENGE,
            "--entrypoint=python3", certbot, "-B", "/qa/pebble_guest.py")
        try:
            reply = self.cli("start", "-a", guest, timeout=600)
        except RuntimeError as exc:
            marker = re.fullmatch(r"Docker operation failed at ([a-z-]{1,40}) \(exit -?\d+\)", str(exc))
            if marker:
                self.stage = marker[1]
            raise
        require(reply.splitlines() == [RESULT], "unexpected guest result")


def main():
    args = arguments()
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    job = None
    try:
        with tempfile.TemporaryDirectory(prefix="gp14-") as config:
            job = Fixture(Docker(config))
            job.run(args)
    except KeyboardInterrupt:
        print("CHECK interrupted", file=sys.stderr)
        return 130
    except Exception:
        print("CHECK", job.stage if job else "docker", file=sys.stderr)
        return 1
    print(RESULT.decode())
    return 0


if __name__ == "__main__":
    sys.exit(main())
