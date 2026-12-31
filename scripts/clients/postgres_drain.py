#!/usr/bin/env python3
"""Use temporary GP-12 containers to exercise PostgreSQL across TCP shutdown."""

import argparse
import hashlib
import json
from pathlib import Path
import secrets
import signal
import subprocess
import sys
import tempfile

from protocols import Case, ENTRY, require
from run import Docker, Lab, POSTGRES, RUNTIMES


COMMIT, EXPIRE = 10, 3
# A new psql connection in a transaction can be idle between BEGIN and UPDATE.
# Wait for the table lock to ensure the mutation precedes the stop signal.
HELD = """
SELECT count(*) FROM pg_stat_activity a
WHERE a.datname='gp' AND a.state='idle in transaction'
AND EXISTS (SELECT 1 FROM pg_locks l WHERE l.pid=a.pid AND l.granted
            AND l.relation='gp_node'::regclass AND l.mode='RowExclusiveLock');
"""
IDLE = "SELECT count(*) FROM pg_stat_activity WHERE datname='gp' AND state='idle in transaction';"
# These two listeners are explicitly IPv4. The fixture has one network namespace
# for all three processes, so the replacement must bind the same socket addresses.
RELEASED = ["awk", '$4=="0A" && ($2=="00000000:%04X" || $2=="0100007F:2378") '
            '{ busy=1 } END { print busy ? "busy" : "released" }' % ENTRY, "/proc/net/tcp"]

# Keep the container alive while the gateway exits. The child is identified by
# its own process handle; the signal goes neither to Docker init nor the caller.
SUPERVISE = """
import subprocess, sys, time
name, seconds = sys.argv[1:]
cmd = ['/tmp/gatepine', '--admin', '127.0.0.1:9080', '--data-dir', '/tmp/' + name]
if seconds != '0':
    cmd += ['--tcp-drain-seconds', seconds]
with subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                      stderr=subprocess.DEVNULL) as child:
    try:
        if sys.stdin.readline().strip() != 'stop' or child.poll() is not None:
            sys.exit(1)
        start = time.monotonic()
        child.terminate()
        if child.wait(timeout=15) != 0:
            sys.exit(1)
        print(time.monotonic() - start)
    finally:
        if child.poll() is None:
            child.kill()
"""


def arguments(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--runtime-image", choices=RUNTIMES, default=RUNTIMES[0])
    parser.add_argument("--postgres-image", choices=POSTGRES, default=POSTGRES[0])
    return parser.parse_args(argv)


def closed(child, timeout=False):
    out, _ = child.communicate(timeout=20)
    require(child.returncode == 0, "gateway did not exit cleanly")
    elapsed = float(out)
    if timeout:
        require(EXPIRE - 0.05 <= elapsed < EXPIRE + 2, "deadline outside expected window")
    else:
        require(0 <= elapsed < COMMIT, "process did not finish before the deadline")
    return round(elapsed, 3)


class PostgresLab(Lab):
    def prepare(self, binary):
        self.create("gateway", ["--read-only", "--user=10001:10001", "--cap-drop=ALL",
                                "--entrypoint", "/bin/sh"], ["-ec", "exec sleep 600"], {})
        binary.seek(0)
        self.execute("gateway", ["sh", "-ec", "umask 077; cat >/tmp/gatepine; "
                                 "chmod 500 /tmp/gatepine"], binary)

    def start(self, name, seconds):
        self.stage = name + " startup"
        cmd = [*self.docker.prefix, "exec", "-i", self.ids["gateway"],
               "python3", "-Bc", SUPERVISE, name, str(seconds)]
        child = self.cleanup.enter_context(subprocess.Popen(
            cmd, env=self.docker.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL))
        self.cleanup.callback(lambda: child.kill() if child.poll() is None else None)
        self.token, self.live, self.revision = None, None, 0
        self.until(lambda: self.admin("status")["initialized"] is False, "fresh " + name)
        login = self.admin("bootstrap", {"username": "labadmin",
                                         "password": secrets.token_urlsafe(24) + "aA8!"})
        require(login["role"] == "admin" and login["token"], "bootstrap failed")
        self.token = login["token"]
        self.publish("a", 120)
        self.expect(0, 0)
        return child

    def stop(self, child, case=None):
        if case:
            self.expect(1, 0)
            self.until(lambda: case.local("a", HELD).strip() == "1", "held update on A")
        child.stdin.write(b"stop\n")
        child.stdin.flush()
        self.until(lambda: self.execute("gateway", RELEASED).strip() == "released",
                   "release of both listeners")

    def transactions(self, case):
        first = self.start("commit", COMMIT)
        case.verify("a", 0)
        self.expect(0, 0)
        self.stage = "first update"
        with self.session(case, "a") as finish:
            self.stop(first, case)
            second = self.start("expiry", EXPIRE)
            self.stage = "commit on the original session"
            case.verify("a", 0)
            self.expect(0, 0)
            require(case.local("a", HELD).strip() == "1", "old transaction not held during handoff")
            finish()
        committed = closed(first)
        case.verify("a", 1)
        self.expect(0, 0)

        self.stage = "expiry with pending update"
        with self.session(case, "a") as interrupted:
            self.stop(second, case)
            expired = closed(second, timeout=True)
            interrupted(interrupted=True)
        self.until(lambda: case.local("a", IDLE).strip() == "0", "old transaction release")
        last = self.start("reconnect", 0)
        self.stage = "reconnect to the original business port"
        case.verify("a", 1)
        self.expect(0, 0)
        self.stop(last)
        closed(last)
        return {"commitExitSeconds": committed, "timeoutExitSeconds": expired,
                "beforeCommit": 0, "afterCommit": 1, "afterTimeout": 1, "activeAfterReconnect": 0}


def execute(args, binary, directory):
    require(binary.read(4) == b"\x7fELF", "expected a Linux GatePine ELF binary")
    binary.seek(0)
    digest = hashlib.sha256()
    for block in iter(lambda: binary.read(1048576), b""):
        digest.update(block)
    docker = Docker(directory)
    tags = {"runtime": args.runtime_image, "postgres": args.postgres_image}
    images = {key: docker.image(tag) for key, tag in tags.items()}
    lab = PostgresLab(docker, images, "postgres")
    print("postgres-drain", lab.label, file=sys.stderr, flush=True)
    try:
        with lab.cleanup:
            lab.network()
            lab.stage = "gateway container"
            lab.prepare(binary)
            lab.stage = "client and server startup"
            case = Case(lab, "postgres")
            case.start()
            result = lab.transactions(case)
            lab.stage = "cleanup"
    except Exception:
        print("postgres-drain failed during", lab.stage, file=sys.stderr)
        raise
    print(json.dumps({"protocol": "postgres-drain", "passed": True, "port": ENTRY,
                      "binarySha256": digest.hexdigest(), "commitGraceSeconds": COMMIT,
                      "timeoutGraceSeconds": EXPIRE, "images": {tags[k]: v for k, v in images.items()},
                      **result}), flush=True)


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
