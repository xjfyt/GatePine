#!/usr/bin/env python3
"""Check two trusted local GatePine images using a private volume and loopback."""

import argparse
import contextlib
import hashlib
import http.server
import io
import json
import os
from pathlib import Path
import re
import secrets
import signal
import socket
import socketserver
import ssl
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
import time

SCRIPTS = Path(__file__).resolve().parent
LABEL = "org.gatepine.compact-test"
PATHS = ("/usr/local/bin/gatepine", "/etc/ssl/certs/ca-certificates.crt")
MANIFEST = "/usr/share/doc/gatepine/runtime-packages"
USER = "10001:10001"
ORIGIN = "origin.gatepine.test"
LIMITS = ("--pull=never", "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges",
          "--memory=512m", "--pids-limit=128", "--cpus=1", "--log-driver=none")


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def image(value):
    if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9./_:@-]{0,255}", value):
        raise argparse.ArgumentTypeError("expected local image tag or digest")
    return value


def command(args, env=None, data=b"", timeout=35):
    try:
        result = subprocess.run(args, env=env, input=data, capture_output=True, timeout=timeout)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise RuntimeError(f"Docker operation failed ({type(exc).__name__})") from None
    if result.returncode:
        # Never echo Docker, API or generated credential contents.
        marker = re.findall(rb"^CHECK ([a-z-]{1,40})$", result.stderr, re.MULTILINE)
        where = " at " + marker[-1].decode() if marker else ""
        raise RuntimeError(f"Docker operation failed{where} (exit {result.returncode})")
    return result.stdout


def endpoint():
    host = os.getenv("DOCKER_HOST")
    if not host or os.getenv("DOCKER_CONTEXT"):
        host = command(["docker", "context", "inspect", "--format",
                        "{{.Endpoints.docker.Host}}"]).decode().strip()
    require(host.startswith("unix:///"), "expected a local Docker Unix socket")
    return host


def contract(item):
    cfg = item["Config"]
    require(item["Os"] == "linux" and item["Architecture"] in ("arm64", "amd64"), "unsupported platform")
    require(cfg.get("Entrypoint") == [PATHS[0]] and not cfg.get("Cmd"), "unexpected startup command")
    require(cfg.get("User") == USER and cfg.get("WorkingDir") == "/data", "unexpected user or work directory")
    require(set(cfg.get("Volumes") or ()) == {"/data"}, "unexpected data mount")
    require(set(cfg.get("ExposedPorts") or ()) == {"9080/tcp", "8080/tcp", "8443/tcp", "9000/tcp", "9000/udp"},
            "unexpected exposed ports")
    require({"GATEPINE_ADMIN=0.0.0.0:9080", "GATEPINE_DATA_DIR=/data"} <= set(cfg.get("Env") or ()),
            "unexpected gateway defaults")


def contents(archive, name):
    # Docker cp writes a tar stream. Never unpack image paths into the workspace.
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:") as stream:
        entries = stream.getmembers()
        require(len(entries) == 1 and entries[0].isfile()
                and entries[0].name == Path(name).name and entries[0].size, "missing image file")
        return stream.extractfile(entries[0]).read()


def manifest(payload, architecture):
    # Debian appends the architecture for Multi-Arch: same binary packages.
    packages = set()
    for row in payload.decode("ascii").splitlines():
        fields = row.split()
        require(len(fields) == 2, "unexpected manifest row")
        package, separator, suffix = fields[0].partition(":")
        require(not separator or suffix == architecture, "unexpected package architecture")
        packages.add(package)
    require({"base-files", "libc6", "libgcc-s1", "ca-certificates", "tzdata"} <= packages,
            "incomplete manifest")


class Lab:
    def __init__(self, dns_probe=False):
        self.dns_probe = dns_probe
        self.tag = "gpcompact" + secrets.token_hex(12)
        self.docker = ["docker", "--host", endpoint()]
        self.env = {k: os.environ[k] for k in ("PATH", "HOME", "DOCKER_CONFIG") if k in os.environ}

    def cli(self, *args, **kwargs):
        return command([*self.docker, *args], self.env, **kwargs)

    def resources(self, volume=False):
        cmd = ["volume", "ls", "-q"] if volume else ["ps", "-aq", "--no-trunc"]
        return self.cli(*cmd, "--filter", f"label={LABEL}={self.tag}").decode().split()

    def cleanup(self):
        for cid in self.resources():
            self.cli("rm", "-f", cid)
        if self.tag in self.resources(volume=True):
            self.cli("volume", "rm", self.tag)
        require(not self.resources() and not self.resources(volume=True), "test resources remain")

    def probe(self, cid, phase, helper, password):
        # Mount two individual test sources, never the repository or user data.
        mounts = []
        for script in ("smoke.py", "verify_compact.py"):
            path = SCRIPTS / script
            require(path.is_file() and not path.is_symlink() and "," not in str(path),
                    "test file missing or unsupported workspace path")
            mounts.extend(["--mount", f"type=bind,src={path},dst=/qa/{script},readonly"])
        self.cli("run", "--rm", "-i", *LIMITS, "--label", f"{LABEL}={self.tag}",
                 "--network=container:" + cid, "--user=" + USER, *mounts,
                 "--mount", f"type=volume,src={self.tag},dst=/data" + ("" if phase == "first" else ",readonly"),
                 "--tmpfs=/tmp:rw,nosuid,nodev,size=32m", "--entrypoint=python3", helper,
                 "-I", "-B", "/qa/verify_compact.py", "--guest", phase,
                 *(["--dns-probe"] if self.dns_probe else []), data=password, timeout=90)

    def launch(self, entry, phase, helper, password):
        print("CHECK", phase, flush=True)
        resolver = ("--dns=127.0.0.1",) if self.dns_probe else ("--add-host", ORIGIN + ":127.0.0.1")
        cid = self.cli("create", *LIMITS, "--label", f"{LABEL}={self.tag}", "--network=none",
                       *resolver,
                       "--mount", f"type=volume,src={self.tag},dst=/data", entry["Id"]).decode().strip()
        require(re.fullmatch("[0-9a-f]{64}", cid), "unexpected container id")

        def read(name):
            return contents(self.cli("cp", f"{cid}:{name}", "-"), name)

        digest = [hashlib.sha256(read(path)).hexdigest() for path in PATHS]
        if phase == "first":
            manifest(read(MANIFEST), entry["Architecture"])
        self.cli("start", cid)
        self.probe(cid, phase, helper, password)
        self.cli("stop", "--time", "20", cid)
        require(self.cli("inspect", "--format", "{{.State.ExitCode}}", cid).strip() == b"0",
                "gateway did not exit cleanly")
        self.cli("rm", cid)
        return digest

    def exercise(self, args):
        standard, compact, helper = json.loads(self.cli("image", "inspect", args.standard, args.compact, args.helper))
        for entry in (standard, compact):
            contract(entry)
        require(len({(e["Os"], e["Architecture"]) for e in (standard, compact, helper)}) == 1,
                "use the same platform for all images")
        require(0 < compact["Size"] < standard["Size"], "compact image size did not improve")
        password = secrets.token_urlsafe(28).encode() + b"aA8!"
        print("Disposable Docker label " + LABEL + "=" + self.tag, flush=True)
        require(not self.resources() and not self.resources(volume=True), "label already in use")
        try:
            self.cli("volume", "create", "--label", f"{LABEL}={self.tag}", self.tag)
            require(self.resources(volume=True) == [self.tag], "unexpected test volume")
            first = self.launch(compact, "first", helper["Id"], password)
            require(self.launch(compact, "recreate", helper["Id"], password) == first, "unstable compact files")
            require(self.launch(standard, "fallback", helper["Id"], password) == first,
                    "binary or CA bundle differs")
        finally:
            self.cleanup()
        return {"status": "passed", "resolver": "dns" if self.dns_probe else "hosts",
                "architecture": compact["Architecture"], "standardBytes": standard["Size"],
                "compactBytes": compact["Size"], "binarySha256": first[0], "caBundleSha256": first[1]}


class FixtureDNS(socketserver.BaseRequestHandler):
    """One isolated A record, with an empty answer for a parallel IPv6 lookup."""
    name = b"".join(bytes([len(s)]) + s.encode() for s in ORIGIN.split(".")) + b"\0"

    def handle(self):
        packet, sock = self.request
        end = 12 + len(self.name)
        if (len(packet) < end + 4 or packet[2] & 0x80 or packet[4:6] != b"\x00\x01"
                or packet[12:end].lower() != self.name):
            return
        kind, family = struct.unpack_from("!HH", packet, end)
        if family != 1 or kind not in (1, 28):
            return
        answer = b""
        if kind == 1:
            self.server.queried.set()
            answer = struct.pack("!HHHIH4s", 0xc00c, 1, 1, 30, 4, socket.inet_aton("127.0.0.1"))
        header = packet[:2] + struct.pack("!HHHHH", 0x8180, 1, int(bool(answer)), 0, 0)
        sock.sendto(header + packet[12:end + 4] + answer, self.client_address)


def serve(cleanup, server):
    thread = threading.Thread(target=server.serve_forever, args=(.05,), daemon=True)
    thread.start()
    cleanup.callback(thread.join)
    cleanup.callback(server.shutdown)


def guest(phase, dns_probe):
    """Run in the isolated helper, sharing only the test gateway's loopback and volume."""
    sys.path.insert(0, str(SCRIPTS))
    import smoke

    def mark(name):
        print("CHECK", name, file=sys.stderr, flush=True)

    mark("isolation")
    require(sys.platform == "linux" and os.geteuid() == os.getegid() == 10001
            and {name for _, name in socket.if_nameindex()} == {"lo"}, "expected isolated Linux helper")
    first = phase == "first"
    password = sys.stdin.buffer.read(128).decode()
    require(20 <= len(password) <= 64, "test password missing")
    root = Path("/data")
    for folder in (root, root / "sites", root / "certs"):
        info = folder.lstat()
        require(stat.S_ISDIR(info.st_mode) and info.st_uid == info.st_gid == 10001
                and stat.S_IMODE(info.st_mode) == 0o700, "unexpected data ownership")
    mark("management")
    client = smoke.Admin(9080)
    for _ in range(100):
        try:
            require(client.call("/status")["initialized"] is not first, "initialization state")
            break
        except OSError:
            time.sleep(.1)
    else:
        raise RuntimeError("management endpoint unavailable")
    require(b"GatePine" in smoke.fetch(9080, "/")[1], "embedded console missing")
    admin = client.session("imagecheck", password, "admin", bootstrap=first)
    with contextlib.ExitStack() as cleanup:
        if dns_probe:
            mark("dns-bind")
            dns = cleanup.enter_context(socketserver.UDPServer((smoke.LOCAL, 53), FixtureDNS))
            dns.queried = threading.Event()
            serve(cleanup, dns)
        server = cleanup.enter_context(http.server.ThreadingHTTPServer((smoke.LOCAL, 19090), smoke.HttpOrigin))
        server.release = threading.Event()
        serve(cleanup, server)
        cleanup.callback(server.release.set)
        if first:
            mark("certificate")
            with tempfile.TemporaryDirectory() as temp:
                _, _, pem = smoke.make_cert(Path(temp), "openssl")
                (root / "fixture.ca").write_bytes((Path(temp) / "root.ca").read_bytes())
            cert = admin.call("/certificates/import", pem)
            assets = root / "sites/app/assets"
            assets.mkdir(parents=True)
            (assets.parent / "index.html").write_bytes(smoke.PAGE)
            (assets / "app.js").write_bytes(b"asset")
            mark("publish")
            ports = dict(web=18080, secure=18443, stream=19000, tunnel=19443)
            config = smoke.make_config(ports, {"origin": server}, cert)
            config["services"][0]["endpoints"][0]["host"] = ORIGIN
            config["listeners"] = [x for x in config["listeners"] if x["id"] in ("web", "secure")]
            config["routes"] = [x for x in config["routes"] if x["listenerId"] in ("web", "secure")]
            smoke.publish(admin, config)
        mark("reload")
        require(admin.call("/config")["revision"] == 1, "unexpected revision")
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        tls.load_verify_locations(cafile=str(root / "fixture.ca"))
        require(smoke.fetch(18443, "/", tls=tls)[1] == smoke.PAGE, "TLS page mismatch")
        mark("site")
        smoke.verify_site(18080, server)
        if dns_probe:
            mark("dns-query")
            require(dns.queried.is_set(), "no isolated DNS lookup")


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--standard", type=image, default="gatepine:local")
    parser.add_argument("--compact", type=image, default="gatepine:compact")
    parser.add_argument("--helper", type=image, default="rust:1.97-bookworm")
    parser.add_argument("--dns-probe", action="store_true", help="use an isolated loopback DNS fixture")
    parser.add_argument("--guest", choices=("first", "recreate", "fallback"), help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.guest:
        guest(args.guest, args.dns_probe)
        return
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    print(json.dumps(Lab(args.dns_probe).exercise(args)))


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, KeyboardInterrupt) as error:
        sys.exit(str(error) or "verification interrupted")
