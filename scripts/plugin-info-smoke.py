#!/usr/bin/env python3
"""Exercise read-only plugin declarations locally, without starting a gateway."""

import argparse
from contextlib import closing
import json
from pathlib import Path
import runpy
import socket
import sqlite3
import subprocess
import tempfile

from smoke import ROOT, TIMEOUT, check, passed, random_password


fixture = runpy.run_path(str(ROOT / "scripts/plugin-smoke.py"))
plugin = fixture["plugin"]
frame = fixture["frame"]
AUTH = {"credential": "bearer", "requiresConsumer": False, "report": "disabled"}
METER = {"credential": "none", "requiresConsumer": True, "report": "required"}
INFO = {"version": 1, "maxFrameBytes": 16384, "maxConcurrent": 64,
        "deadlineMs": 5000, "authorize": True, "capabilities": METER}


def verify(command, path, status, capabilities=None, service=None):
    with subprocess.Popen(command, env={}, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        try:
            if service:
                service()
            out, err = proc.communicate(timeout=TIMEOUT)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
    check(proc.returncode == status, "plugin info exit status")
    check(str(path.parent).encode() not in out + err and b"private-test-value" not in out + err,
          "plugin info must not echo paths or unexpected data")
    if status:
        check(not out and err and len(err.splitlines()) == 1, "fixed error on stderr only")
    else:
        check(not err and len(out.splitlines()) == 1, "one line of JSON only")
        check(json.loads(out) == dict(INFO, capabilities=capabilities), "unexpected declaration")


def ledger_state(path, sql):
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        return db.execute(sql).fetchall()


def processes(root, binaries, checker):
    path = root / "current.sock"
    command = [checker, "info", path]
    with plugin(binaries / "gatepine-auth", path, GATEPINE_DEMO_BEARER=random_password()):
        verify(command, path, 0, AUTH)
        alias = root / "alias.sock"
        alias.symlink_to(path)
        verify([checker, "info", alias], path, 3)
        root.chmod(0o750)
        try:
            verify(command, path, 3)
        finally:
            root.chmod(0o700)
    verify(command, path, 3)
    verify([checker, "unknown", path], path, 2)
    verify([checker, "info", "relative.sock"], path, 3)
    passed("authorization declaration, private socket and argument checks")

    usage = root / "usage.sqlite"
    with plugin(binaries / "gatepine-meter", path, usage):
        query = "SELECT count(*) FROM events"
        check(ledger_state(usage, query) == [(0,)], "fresh meter")
        verify(command, path, 0, METER)
        verify(command, path, 0, METER)
        check(ledger_state(usage, query) == [(0,)], "inspection created an event")

    ledger = root / "ledger.sqlite"
    credits = binaries / "gatepine-credits"
    subprocess.run([credits, "init", ledger, "keys", "desk", "4", "60"],
                   check=True, env={}, timeout=TIMEOUT)
    with plugin(credits, path, ledger):
        query = "SELECT quota,(SELECT count(*) FROM calls) FROM account"
        check(ledger_state(ledger, query) == [(4, 0)], "fresh ledger")
        verify(command, path, 0, METER)
        verify(command, path, 0, METER)
        check(ledger_state(ledger, query) == [(4, 0)], "inspection changed quota or calls")
    passed("meter and points declarations without usage reports or reservations")


def edge_cases(root, checker):
    path = root / "other.sock"
    command = [checker, "info", path]

    def respond(payload):
        client, _ = listener.accept()
        with client, client.makefile("rb") as reader:
            client.settimeout(TIMEOUT)
            raw = frame(reader)
            check(raw[4:] == b'{"kind":"describe","version":1}', "unexpected control frame")
            if payload == "close":  # Old SDKs close on an unknown message kind.
                return
            if payload == "stall":
                check(not reader.read(1), "client sent more data instead of timing out")
                return
            if isinstance(payload, bytes):
                client.sendall(payload)
            else:
                data = json.dumps(payload).encode()
                client.sendall(len(data).to_bytes(4, "big") + data)

    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
        listener.settimeout(TIMEOUT)
        listener.bind(str(path))
        listener.listen()
        duplicate = b'{"version": 1, ' + json.dumps(INFO)[1:].encode()
        for response in [
            "close", b"\0\0\0\0", b"\0\0\x40\x01", b"\0\0\0\x08{}",
            len(duplicate).to_bytes(4, "big") + duplicate,
            {"version": 1, "action": "allow"},
            dict(INFO, version=2), dict(INFO, maxFrameBytes=16385),
            dict(INFO, deadlineMs=0), dict(INFO, maxConcurrent=0),
            dict(INFO, authorize=False), dict(INFO, note="private-test-value"),
            dict(INFO, capabilities=dict(METER, report="private-test-value")),
            dict(INFO, capabilities=dict(METER, owner="private-test-value")),
            list(INFO.values()), dict(INFO, capabilities=list(METER.values())),
            dict(INFO, capabilities=dict(METER, credential={"none": None})),
            dict(INFO, capabilities=dict(METER, report={"required": None})),
        ]:
            verify(command, path, 5, service=lambda: respond(response))
        verify(command, path, 4, service=lambda: respond("stall"))
        verify(command, path, 0, METER, service=lambda: respond(INFO))
    passed("describe only, old peer, bounded invalid responses, timeout and recovery")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--plugin-dir", type=Path, default=ROOT / "plugins/target/debug")
    binaries = parser.parse_args().plugin_dir.resolve()
    checker = binaries / "gatepine-plugin"
    with tempfile.TemporaryDirectory(prefix="gp-info-", dir="/tmp") as location:
        root = Path(location).resolve()
        processes(root, binaries, checker)
        edge_cases(root, checker)


if __name__ == "__main__":
    main()
