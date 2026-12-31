#!/usr/bin/env python3
"""Run the optional plugin lab using existing local images, then remove only this project."""
import argparse
import json
import os
from pathlib import Path
import re
import secrets
import signal
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
FILES = ("scripts/smoke.py", "scripts/plugin-smoke.py", "deploy/plugins/check.py")


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(command, stage, *, env=None, data=None, timeout=40):
    # Never echo unfiltered Compose output, HTTP responses or credentials.
    try:
        result = subprocess.run(command, env=env, input=data or b"", capture_output=True, timeout=timeout)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise RuntimeError(f"{stage}: {type(error).__name__}") from None
    if result.returncode:
        diagnostic = re.findall(rb"^CHECK ([a-z][a-z0-9-]{0,50})$", result.stderr, re.MULTILINE)
        at = " at " + diagnostic[-1].decode() if diagnostic else ""
        raise RuntimeError(f"{stage}{at}: exit {result.returncode}")
    return result.stdout.decode().strip()


def image(value):
    if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_./:@-]{0,255}", value):
        raise argparse.ArgumentTypeError("expected a local image tag or digest")
    return value


def endpoint():
    host = os.environ.get("DOCKER_HOST")
    if not host or os.environ.get("DOCKER_CONTEXT"):
        host = run(["docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}"],
                   "read local Docker context")
    require(host.startswith("unix:///"), "only a local Docker Unix socket is supported")
    return host


class Lab:
    def __init__(self, args, temp):
        self.project = "gpplugins" + secrets.token_hex(10)
        self.docker = ["docker", "--host", endpoint()]
        self.env = {k: os.environ[k] for k in ("HOME", "PATH", "DOCKER_CONFIG") if k in os.environ}
        self.values = dict(password=secrets.token_urlsafe(30) + "aA8!",
                           token=secrets.token_urlsafe(32), team=secrets.token_urlsafe(32))
        self.compose_env = dict(self.env, GP_GATEWAY_IMAGE=args.gateway_image,
                                GP_PLUGIN_IMAGE=args.plugin_image, GP_PLUGIN_NEXT_IMAGE=args.plugin_image,
                                GATEPINE_DEMO_BEARER=self.values["token"], GATEPINE_KEY_TEAM=self.values["team"])
        empty = Path(temp) / "empty.env"
        empty.touch()
        self.compose = [*self.docker, "compose", "-p", self.project, "-f", str(HERE / "compose.yaml"),
                        "--env-file", str(empty), "--profile", "upgrade"]
        self.runtime = args.runtime_image
        self.ids = {}

    def cli(self, stage, *args, **kwargs):
        return run([*self.docker, *args], stage, env=self.env, **kwargs)

    def stack(self, stage, *args, **kwargs):
        return run([*self.compose, *args], stage, env=self.compose_env, **kwargs)

    def preflight(self):
        for name in (self.runtime, self.compose_env["GP_GATEWAY_IMAGE"], self.compose_env["GP_PLUGIN_IMAGE"]):
            self.cli("check local image " + name, "image", "inspect", "--format", "{{.Id}}", name)
        self.stack("validate Compose", "config", "--quiet")
        self.check_empty()

    def check_empty(self):
        label = "label=com.docker.compose.project=" + self.project
        require(not self.cli("check project", "ps", "-aq", "--filter", label), "project containers present")
        require(not self.cli("check volumes", "volume", "ls", "-q", "--filter", "name=" + self.project),
                "project volumes present")

    def inspect(self, service, writable, readonly=()):
        cid = self.stack("find " + service, "ps", "-q", service)
        require(re.fullmatch(r"[0-9a-f]{64}", cid), "unexpected container for " + service)
        fields = ["{{.Config.User}}", "{{.HostConfig.NetworkMode}}", "{{.HostConfig.ReadonlyRootfs}}",
                  '{{index .Config.Labels "com.docker.compose.project"}}',
                  "{{json .HostConfig.PortBindings}}", "{{json .Mounts}}"]
        state = self.cli("inspect " + service, "inspect", "--type", "container",
                         "--format", "\n".join(fields), cid).splitlines()
        require(len(state) == len(fields) and state[:4] == ["10001:10001", "none", "true", self.project]
                and not json.loads(state[4]), "unexpected process isolation for " + service)
        mounts = json.loads(state[5])
        names = {v["Name"] for v in mounts if v["Type"] == "volume" and v["RW"]}
        expected = {self.project + "_" + name for name in writable}
        read = {v["Name"] for v in mounts if v["Type"] == "volume" and not v["RW"]}
        require(names == expected and read == {self.project + "_" + name for name in readonly}
                and len(mounts) == len(names) + len(read), "unexpected mount for " + service)
        self.ids[service] = cid

    def check(self, phase):
        # Only selected source files and this project's ledgers enter the checker.
        name = self.project + "-check-" + phase
        options = ["run", "--pull=never", "--init", "--rm", "-i", "--name", name,
                   "--label", "org.gatepine.plugin-check=" + self.project,
                   "--network", "container:" + self.ids["gateway"], "--read-only",
                   "--user", "10001:10001", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
                   "--pids-limit", "64", "--memory", "192m", "--log-driver=none"]
        for rel in FILES:
            path = ROOT / rel
            require(path.is_file() and not path.is_symlink() and "," not in str(path), "check source path")
            options.extend(("--mount", f"type=bind,src={path},dst=/repo/{rel},readonly"))
        for version in ("v1", "v2"):
            volume = self.project + "_ledger_" + version
            options.extend(("--mount", f"type=volume,src={volume},dst=/ledger/{version},readonly,volume-nocopy"))
        result = self.cli("verify " + phase, *options, "--entrypoint", "python3", self.runtime,
                          "-I", "-B", "/repo/deploy/plugins/check.py", phase,
                          data=json.dumps(self.values).encode(), timeout=90)
        require(result == "PASS " + phase, "unexpected checker output")
        print(result, flush=True)

    def cleanup(self):
        # An interrupted Docker client may leave its --rm checker alive. It
        # shares the gateway network and ledgers, so stop that checker first.
        try:
            owned = self.cli("check attached fixtures", "ps", "-aq", "--no-trunc", "--filter",
                             "label=org.gatepine.plugin-check=" + self.project).split()
            for cid in owned:
                require(re.fullmatch(r"[0-9a-f]{64}", cid), "invalid fixture ID")
                self.cli("remove interrupted fixture", "rm", "-f", cid)
        finally:
            self.stack("remove private stack", "down", "--volumes", "--timeout", "10", timeout=65)
        self.check_empty()

    def exercise(self):
        self.preflight()
        print("Disposable project " + self.project, flush=True)
        try:
            self.stack("start private stack", "up", "-d", "--wait", "--wait-timeout", "45",
                       "--no-build", "--pull", "never", timeout=75)
            self.inspect("gateway", ("gateway_data",), ("sockets",))
            self.inspect("auth", ("sockets",))
            self.inspect("meter-v1", ("sockets", "ledger_v1"))
            self.inspect("meter-v2", ("sockets", "ledger_v2"))
            self.check("switch")
            self.cli("stop old plugins", "stop", "--time", "8", self.ids["auth"], self.ids["meter-v1"])
            self.check("offline")
        finally:
            self.cleanup()
        print("PASS cleanup", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--gateway-image", type=image, default="gatepine:local")
    parser.add_argument("--plugin-image", type=image, default="gatepine-plugins:local")
    parser.add_argument("--runtime-image", choices=("rust:1.97-bookworm", "rust:trixie"),
                        default="rust:1.97-bookworm")
    args = parser.parse_args()
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        with tempfile.TemporaryDirectory(prefix="gpplugins-") as temp:
            Lab(args, temp).exercise()
    except KeyboardInterrupt:
        return 130
    except RuntimeError as error:
        print(str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
