#!/usr/bin/env python3
"""Run GP-12 against disposable local containers only. No host ports or mounts."""

import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import signal
import subprocess
import sys
import tempfile
import time

from protocols import Case, ENTRY, PORTS, require


RUNTIMES = ("rust:1.97-bookworm", "rust:trixie")
POSTGRES = ("postgres:17-alpine", "postgres:16-alpine")
IMAGES = {"mysql": "mysql:8.4", "redis": "redis:7-alpine",
          "ssh": "gatepine-client-openssh:alpine3.23"}
LABEL = "org.gatepine.gp12"
EXPIRE = 4


class CommandError(RuntimeError):
    """Deliberately exclude argv, environment, raw stdout and stderr from errors."""


def arguments(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--binary", type=Path, required=True, help="local GatePine Linux ELF")
    parser.add_argument("--runtime-image", choices=RUNTIMES, default=RUNTIMES[0])
    parser.add_argument("--postgres-image", choices=POSTGRES, default=POSTGRES[0])
    parser.add_argument("--protocol", choices=["all", *PORTS], default="all")
    parser.add_argument("--hold-seconds", type=int, default=2, help="idle hold before publish (1–600)")
    parser.add_argument("--cutover-idle-seconds", type=int,
                        help="extra quiet time on drained A with B's short timeout (postgres only, 10–1800)")
    args = parser.parse_args(argv)
    if not 1 <= args.hold_seconds <= 600:
        parser.error("--hold-seconds must be 1–600")
    if args.cutover_idle_seconds is not None and (
            args.protocol != "postgres" or not 10 <= args.cutover_idle_seconds <= 1800):
        parser.error("--cutover-idle-seconds requires --protocol postgres and 10–1800 seconds")
    return args


def run(argv, *, data=None, env=None, timeout=20):
    options = {"stdin": data} if hasattr(data, "fileno") else {"input": (data or "").encode()}
    try:
        proc = subprocess.run(argv, **options, env=env, capture_output=True, timeout=timeout)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise CommandError(type(error).__name__) from None
    if proc.returncode:
        raise CommandError(f"command exited {proc.returncode}")
    return proc.stdout.decode()


class Docker:
    def __init__(self, directory):
        host = os.environ.get("DOCKER_HOST")
        if not host or os.environ.get("DOCKER_CONTEXT"):
            host = run(["docker", "context", "inspect", "--format",
                        "{{.Endpoints.docker.Host}}"]).strip()
        require(host.startswith("unix:///"), "only a local Docker Unix socket is supported")
        # Ignore host registry logins and proxy defaults when creating test containers.
        self.prefix = ["docker", "--config", directory, "--host", host]
        self.env = {k: v for k, v in os.environ.items() if k not in ("DOCKER_CONTEXT", "DOCKER_HOST")}

    def __call__(self, *args, data=None, extra=None, timeout=20):
        return run([*self.prefix, *args], data=data, env={**self.env, **(extra or {})}, timeout=timeout)

    def image(self, tag):
        try:
            digest = self("image", "inspect", "--format", "{{.Id}}", tag).strip()
        except CommandError:
            raise RuntimeError("local image required: " + tag) from None
        require(re.fullmatch(r"sha256:[0-9a-f]{64}", digest), "invalid image ID")
        return digest


def config(protocol, live, idle):
    require(live in ("a", "b"), "unknown node")
    nodes = [{"host": "node-" + n, "port": PORTS[protocol], "weight": 1, "drain": n != live}
             for n in "ab"]
    return {
        "listeners": [{"id": "entry", "protocol": "tcp", "bind": "0.0.0.0",
                       "port": ENTRY, "maxConnections": 16}],
        "services": [{"id": "pool", "protocol": "tcp", "timeoutMs": 5000, "endpoints": nodes}],
        "routes": [{"id": "probe", "listenerId": "entry", "action": "proxy",
                    "serviceId": "pool", "idleSeconds": idle}],
    }


def matches(metrics, protocol, revision, live, a, b):
    health = {row["endpoint"]: (row["drain"], row["inFlight"]) for row in metrics["health"]
              if row["service"] == "pool"}
    expected = {f"node-{n}:{PORTS[protocol]}": (n != live, count)
                for n, count in (("a", a), ("b", b))}
    return (metrics["ready"] and metrics["revision"] == revision and health == expected
            and metrics["active"] == metrics["connections"]["active"] == a + b)


def duration(events, protocol, node, revision, status, minimum):
    # A second expiration must not be satisfied by the first one's log entry.
    rows = [event["durationMs"] for event in events
            if event["method"] == "TCP" and event["service"] == "pool" and event["route"] == "probe"
            and event["upstream"] == f"node-{node}:{PORTS[protocol]}" and event["revision"] == revision
            and event["status"] == status and event["durationMs"] >= minimum * 1000]
    require(len(rows) == 1, f"expected one TCP {status} on {node} at revision {revision}")
    return round(rows[0], 3)


class Lab:
    def __init__(self, docker, images, protocol):
        self.docker, self.images, self.protocol = docker, images, protocol
        self.tag = "gp12-" + secrets.token_hex(8)
        self.label = LABEL + "=" + self.tag
        self.cleanup = contextlib.ExitStack()
        self.ids = {}
        self.token, self.live, self.revision = None, None, 0
        self.stage = "network"

    def resource(self, raw, *remove):
        identifier = raw.strip()
        require(re.fullmatch(r"[0-9a-f]{64}", identifier), "unexpected Docker resource ID")
        self.cleanup.callback(self.docker, *remove, identifier, timeout=45)
        return identifier

    def network(self):
        network = self.docker("network", "create", "--internal", "--label", self.label, self.tag)
        self.net = self.resource(network, "network", "rm")
        require(self.docker("network", "inspect", "--format", "{{.Internal}}",
                            self.net).strip() == "true", "internal network required")

    def create(self, role, options, args, env):
        runtime = role == "gateway"
        digest = self.images["runtime" if runtime else self.protocol]
        tmpfs = "/tmp:size=192m,mode=1777,exec" if runtime else "/tmp:size=64m,mode=1777"
        memory = "1g" if self.protocol == "mysql" and role.startswith("node-") else "448m"
        raw = self.docker(
            "create", "--pull=never", "--init", "--name", self.tag + "-" + role,
            "--network", self.net, "--network-alias", role, "--label", self.label,
            "--log-driver=none", "--pids-limit=256", "--cpus=1", "--memory", memory,
            "--security-opt=no-new-privileges", "--tmpfs", tmpfs,
            *("--env=" + name for name in env), *options, digest, *args, extra=env)
        self.ids[role] = self.resource(raw, "rm", "-fv")
        self.docker("start", self.ids[role], timeout=45)

    def execute(self, role, command, data=None):
        try:
            return self.docker("exec", "-i", self.ids[role], *command, data=data, timeout=30)
        except CommandError as error:
            raise CommandError(f"{role} {command[0]}: {error}") from None

    @staticmethod
    def until(check, activity, timeout=15):
        deadline = time.monotonic() + timeout
        while True:
            try:
                if check():
                    return
            except CommandError:
                pass
            if time.monotonic() >= deadline:
                raise RuntimeError("timeout waiting for " + activity)
            time.sleep(0.25)

    def admin(self, path, body=None):
        settings = ['header = "Content-Type: application/json"']
        if self.token:
            settings.append("header = " + json.dumps("Authorization: Bearer " + self.token))
        if body is not None:
            settings.append("data = " + json.dumps(json.dumps(body)))
        command = ["curl", "-qfsS", "--noproxy", "*", "--max-time", "10", "--config", "-",
                   "http://127.0.0.1:9080/admin/v1/" + path]
        return json.loads(self.execute("gateway", command, "\n".join(settings) + "\n"))

    def gateway(self, binary):
        self.stage = "gateway startup"
        self.create("gateway", ["--read-only", "--user=10001:10001", "--cap-drop=ALL",
                                "--entrypoint", "/bin/sh"],
                    ["-ec", "while [ ! -x /tmp/gatepine ]; do sleep 0.1; done; "
                     "exec /tmp/gatepine --admin 127.0.0.1:9080 --data-dir /tmp/gp12"], {})
        binary.seek(0)
        self.execute("gateway", ["sh", "-ec", "umask 077; cat >/tmp/bin; "
                                  "chmod 500 /tmp/bin; mv /tmp/bin /tmp/gatepine"], binary)
        self.until(lambda: self.admin("status")["initialized"] is False, "new gateway")
        login = self.admin("bootstrap", {"username": "labadmin",
                                         "password": secrets.token_urlsafe(24) + "aA8!"})
        require(login["role"] == "admin" and login["token"], "bootstrap failed")
        self.token = login["token"]
        require(self.admin("config")["revision"] == 0, "non-empty gateway")

    def publish(self, live, idle):
        result = self.admin("publish", {"baseRevision": self.revision,
                                       "config": config(self.protocol, live, idle),
                                       "reason": "GP-12 temporary TCP clients"})
        require(result["ready"] and result["revision"] == self.revision + 1, "publish failed")
        self.live, self.revision = live, result["revision"]

    def expect(self, a, b):
        self.until(lambda: matches(self.admin("metrics"), self.protocol,
                                   self.revision, self.live, a, b), f"active A={a}, B={b}")

    @contextlib.contextmanager
    def session(self, case, node):
        command, head, tail = case.held(node)
        argv = [*self.docker.prefix, "exec", "-i", self.ids["client"], *command]
        with subprocess.Popen(argv, env=self.docker.env, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
            try:
                child.stdin.write(head.encode())
                child.stdin.flush()
                self.until(lambda: case.active(node), "open " + node + " transaction or terminal")
                require(child.poll() is None, "client exited before switch")

                def finish(interrupted=False):
                    try:
                        out, _ = child.communicate(tail.encode(), timeout=15)
                    except subprocess.TimeoutExpired:
                        raise RuntimeError("client did not close") from None
                    lines = out.decode().splitlines()
                    if interrupted:
                        require(lines != case.expected(node, 2), "interrupted session completed")
                        if self.protocol == "redis":
                            require("2" not in lines, "interrupted EXEC committed")
                        require(child.returncode != 0 or self.protocol == "redis",
                                "client did not report disconnection")
                    else:
                        require(child.returncode == 0 and lines == case.expected(node),
                                "session changed node or transaction result")
                yield finish
            finally:
                if child.poll() is None:
                    child.kill()

    def expire(self, case, node, active, released):
        with self.session(case, node) as expired:
            self.expect(*active)
            self.expect(*released)
            elapsed = duration(self.admin("metrics")["logs"], self.protocol, node, self.revision, 408, EXPIRE)
            expired(interrupted=True)
        self.expect(*released)
        return elapsed

    def quiet(self, case, identity, seconds):
        def sample():
            metrics = self.admin("metrics")
            require(matches(metrics, self.protocol, self.revision, "b", 1, 0),
                    "drained connection or published configuration changed")
            require(case.idle_transaction("a") == identity, "old transaction changed or closed")
            return tuple(metrics[key] for key in ("bytesIn", "bytesOut", "requests", "errors"))

        baseline = sample()
        start, checks = time.monotonic(), 1
        while True:
            remaining = start + seconds - time.monotonic()
            if remaining > 0:
                time.sleep(min(30, remaining))
            elapsed = time.monotonic() - start
            require(sample() == baseline, "data plane was not quiet")
            checks += 1
            if elapsed >= seconds:
                return {"plannedSeconds": seconds, "observedSeconds": round(elapsed, 3), "checks": checks}

    def exercise(self, hold, cutover=0):
        case = Case(self, self.protocol)
        summary = {}
        self.stage = "client and server startup"
        case.start()
        self.stage = "handshake"
        self.publish("a", hold + cutover + 120)
        first = self.revision
        case.verify("a", 0)
        self.expect(0, 0)
        self.stage = "A idle and drain"
        with self.session(case, "a") as finish_a:
            self.expect(1, 0)
            if cutover:
                identity = case.idle_transaction("a")
                require(identity is not None, "missing original A transaction")
            time.sleep(hold)
            self.publish("b", hold + 120)
            self.expect(1, 0)
            self.stage = "A and B concurrent sessions"
            case.verify("b", 0)
            with self.session(case, "b") as finish_b:
                self.expect(1, 1)
                if self.protocol == "ssh":
                    self.stage = "SSH file round trip"
                    case.transfer()
                self.stage = "commit B"
                finish_b()
            self.expect(1, 0)
            if cutover:
                self.stage = "B expires with A drained"
                self.publish("b", EXPIRE)
                expired = self.expire(case, "b", (1, 1), (1, 0))
                self.until(lambda: case.idle_transaction("b") is None, "expired B transaction release")
                case.verify("b", 1)
                self.expect(1, 0)
                self.stage = "drained A idle under short B timeout"
                observed = self.quiet(case, identity, cutover)
                observed.update(timeoutRevision=self.revision, timeoutDurationMs=expired)
            self.stage = "commit drained A"
            finish_a()
        self.expect(0, 0)
        if cutover:
            elapsed = duration(self.admin("metrics")["logs"], self.protocol, "a", first, 200, hold + cutover)
            observed.update(commitRevision=first, commitDurationMs=elapsed)
            summary["cutoverIdle"] = observed
            self.publish("b", hold + 120)
        case.verify("b", 1)

        self.stage = "upstream disconnect"
        with self.session(case, "b") as broken:
            self.expect(0, 1)
            self.docker("stop", "--time", "3", self.ids["node-b"])
            broken(interrupted=True)
        self.expect(0, 0)
        self.stage = "reconnect to A"
        self.publish("a", hold + 120)
        case.verify("a", 1)
        self.expect(0, 0)

        self.stage = "idle timeout"
        self.publish("a", EXPIRE)
        self.expire(case, "a", (1, 0), (0, 0))
        self.stage = "downstream cancellation"
        self.publish("a", hold + 120)
        case.verify("a", 1)
        with self.session(case, "a") as cancelled:
            self.expect(1, 0)
            self.docker("kill", self.ids["client"])
            cancelled(interrupted=True)
        self.expect(0, 0)
        if cutover:
            self.stage = "reconnect after client cancellation"
            self.until(lambda: case.idle_transaction("a") is None, "cancelled A transaction release")
            self.docker("start", self.ids["client"], timeout=45)
            case.verify("a", 1)
            self.expect(0, 0)
        elif self.protocol != "ssh":
            self.until(lambda: not case.active("a"), "cancelled transaction release")
        self.stage = "cleanup"
        return summary


def execute(args, binary, directory):
    require(binary.read(4) == b"\x7fELF", "expected a Linux GatePine binary")
    binary.seek(0)
    digest = hashlib.sha256()
    for block in iter(lambda: binary.read(1048576), b""):
        digest.update(block)
    docker = Docker(directory)
    protocols = list(PORTS) if args.protocol == "all" else [args.protocol]
    tags = {**IMAGES, "postgres": args.postgres_image, "runtime": args.runtime_image}
    images = {key: docker.image(tags[key]) for key in ["runtime", *protocols]}
    for protocol in protocols:
        lab = Lab(docker, images, protocol)
        print(f"{protocol} {lab.label}", file=sys.stderr, flush=True)
        try:
            with lab.cleanup:
                lab.network()
                lab.gateway(binary)
                summary = lab.exercise(args.hold_seconds, args.cutover_idle_seconds or 0)
        except Exception:
            print(f"{protocol} failed during {lab.stage}", file=sys.stderr)
            raise
        print(json.dumps({"protocol": protocol, "passed": True, "binarySha256": digest.hexdigest(),
                          "images": {tags[key]: images[key] for key in ("runtime", protocol)},
                          "holdSeconds": args.hold_seconds, "idleTimeoutSeconds": EXPIRE,
                          "revisions": lab.revision, "sshRoundTripBytes": 65536 if protocol == "ssh" else 0,
                          "activeAfterCancellation": 0, **summary}), flush=True)


def main():
    args = arguments()
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        require(args.binary.is_file(), "local binary required")
        with args.binary.open("rb") as binary, tempfile.TemporaryDirectory(prefix="gp12-") as directory:
            execute(args, binary, directory)
    except KeyboardInterrupt:
        return 130
    except RuntimeError as error:
        print(str(error), file=sys.stderr)
        return 1
    except Exception as error:
        print(type(error).__name__, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
