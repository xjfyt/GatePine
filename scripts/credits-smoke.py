#!/usr/bin/env python3
"""Exercise the local Rust points demo with a fresh account, gateway and HTTP upstream."""

import argparse
import contextlib
import http.client
import http.server
import json
from pathlib import Path
import signal
import sqlite3
import subprocess
import tempfile
import time

from smoke import (HOST, LOCAL, ROOT, TIMEOUT, check, fetch, fixture_ports, gateway,
                   passed, random_password, running_server)

FIRST = b"data: first\n\n"
LAST = b"data: last\n\n"


def inspect(program, ledger, request_id):
    output = subprocess.run([program, "inspect", ledger, request_id], env={}, capture_output=True,
                            timeout=TIMEOUT, check=True)
    check(not output.stderr and request_id.encode() not in output.stdout, "inspect disclosure")
    info = json.loads(output.stdout)
    check(info["request"]["found"], "request missing during inspection")
    return info


def await_state(predicate, message):
    deadline = time.monotonic() + TIMEOUT
    while not predicate():
        if time.monotonic() >= deadline:
            raise TimeoutError(message)
        time.sleep(0.025)


@contextlib.contextmanager
def plugin(executable, path, file, *, crash=False):
    owner = None
    process = subprocess.Popen([executable, path, file], cwd=path.parent, env={})
    try:
        await_state(lambda: path.is_socket() or process.poll() is not None, "plugin startup")
        check(process.poll() is None, "plugin failed to start")
        owner = path.lstat()
        yield
    finally:
        if process.poll() is None:
            process.send_signal(signal.SIGKILL if crash else signal.SIGTERM)
        try:
            expected = -signal.SIGKILL if crash else 0
            check(process.wait(timeout=TIMEOUT) == expected, "plugin exit")
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
            raise
        if crash and owner and path.is_socket():
            # Only the confirmed, stopped child in this private fixture may
            # leave a socket. Never unlink a replacement socket.
            current = path.lstat()
            check((current.st_dev, current.st_ino) == (owner.st_dev, owner.st_ino), "socket replaced")
            path.unlink()
        check(not path.exists(), "plugin socket did not close")


class Origin(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_GET(self):
        self.server.calls.append(self.path)
        if "Authorization" in self.headers or "X-API-Key" in self.headers:
            self.server.leaked = True
        self.send_response(503 if self.path == "/fail" else 200)
        stream = self.path == "/hold"
        if stream:
            self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(FIRST + LAST)) if stream else "2")
        self.end_headers()
        self.wfile.write(FIRST if stream else b"o")
        if stream and not self.server.release.wait(TIMEOUT):
            self.close_connection = True
            return
        try:
            self.wfile.write(LAST if stream else b"k")
        except (ConnectionResetError, BrokenPipeError):
            self.close_connection = True


def config(port, origin):
    return {
        "listeners": [{"id": "web", "protocol": "http", "bind": LOCAL, "port": port}],
        "services": [{"id": "origin", "protocol": "http", "endpoints": [
            {"host": LOCAL, "port": origin.server_port}]}],
        "policies": [
            {"id": "keys", "consumers": [
                {"id": "team", "keyEnvs": ["GATEPINE_KEY_TEAM"]},
                {"id": "other", "keyEnvs": ["GATEPINE_KEY_OTHER"]}]},
            {"id": "points", "plugin": {"id": "credits", "report": True, "timeoutMs": 2000}},
        ],
        "routes": [{"id": "demo", "listenerId": "web", "host": HOST, "pathPrefix": "/",
                    "policyIds": ["keys", "points"], "action": "proxy", "serviceId": "origin",
                    "requestId": True}],
    }


def verify(file, request_id, state, status=None, revision=1):
    def matches():
        with contextlib.closing(sqlite3.connect(file.as_uri() + "?mode=ro", uri=True)) as db:
            row = db.execute("SELECT state,status,revision FROM calls WHERE request_id=?",
                             [request_id]).fetchone()
        return row == (state, status, str(revision))
    await_state(matches, f"missing {state} record")


def hold(stack, port, key):
    conn = stack.enter_context(contextlib.closing(http.client.HTTPConnection(LOCAL, port, timeout=TIMEOUT)))
    conn.request("GET", "/hold", headers={"Host": HOST, **key})
    response = stack.enter_context(conn.getresponse())
    check(response.status == 200 and response.getheader("Content-Type") == "text/event-stream"
          and response.read(len(FIRST)) == FIRST, "first SSE event")
    return response, response.headers["X-Request-Id"]


def exercise(binary, program):
    with contextlib.ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory(dir="/tmp", prefix="gc-"))).resolve()
        run, state, data = root / "run", root / "state", root / "data"
        for d in (run, state, data):
            d.mkdir(mode=0o700)
        ledger, short = state / "demo.sqlite", state / "short.sqlite"
        for db, seconds in [(ledger, "60"), (short, "1")]:
            subprocess.run([program, "init", db, "keys", "team", "1", seconds],
                           cwd=root, env={}, timeout=TIMEOUT, check=True)
        ports = fixture_ports()
        port = ports["web"]
        team, other = random_password(), random_password()
        key = {"X-API-Key": team}
        guest = stack.enter_context(gateway(binary, data, ports["admin"], False, extra_env={
            "GATEPINE_KEY_TEAM": team, "GATEPINE_KEY_OTHER": other, "GATEPINE_PLUGIN_DIR": str(run),
        }))
        admin = guest.session("admin", random_password(), "admin", bootstrap=True)
        origin = running_server(stack, http.server.ThreadingHTTPServer, Origin)
        origin.calls, origin.leaked = [], False
        stack.callback(origin.release.set)
        cfg = config(port, origin)

        def publish(base):
            admin.call("/publish", {"config": cfg, "baseRevision": base, "reason": "Points demo"})

        def drained(count):
            def check_metrics():
                stats = admin.call("/metrics")["plugins"]
                return (stats["reportPending"] == 0 and stats["reportAcknowledged"] == count
                        and stats["reportFailed"] == 0)
            await_state(check_metrics, "report delivery")

        path = run / "credits.sock"
        held = stack.enter_context(contextlib.ExitStack())
        with plugin(program, path, ledger, crash=True):
            publish(0)
            fetch(port, "/missing-key", 401)
            fetch(port, "/wrong-account", 403, headers={"X-API-Key": other})
            failed = fetch(port, "/fail", 503, headers=key)[0]["X-Request-Id"]
            verify(ledger, failed, "released", 503)
            drained(1)
            _, first = hold(held, port, key)
            verify(ledger, first, "held")
            fetch(port, "/busy", 429, headers=key)
            cfg["routes"][0]["note"] = "preserve the original version"
            publish(1)
        fetch(port, "/offline", 503, headers=key)
        stopped = inspect(program, ledger, first)
        check(stopped["available"] == 0 and stopped["request"]["state"] == "held", "offline hold")
        with plugin(program, path, ledger):
            fetch(port, "/still-busy", 429, headers=key)
            held.close()
            verify(ledger, first, "released", 499)
            origin.release.set()
            drained(2)
            info = inspect(program, ledger, first)
            check(info["reported499"] == 1 and info["available"] == 1
                  and info["request"]["deadlineMs"] == stopped["request"]["deadlineMs"]
                  and info["request"]["revision"] == "1", "cancel after restart")
            success = fetch(port, "/accepted", headers=key)[0]["X-Request-Id"]
            verify(ledger, success, "spent", 200, revision=2)
            drained(3)
        with plugin(program, path, ledger):
            fetch(port, "/exhausted", 429, headers=key)
        check(origin.calls == ["/fail", "/hold", "/accepted"], "unexpected forwarding")
        passed("HTTP reservation, concurrent rejection, revision change, forced exit, restart and cancellation")

        origin.release.clear()
        with plugin(program, run / "short.sock", short), contextlib.ExitStack() as pending:
            cfg["policies"][1]["plugin"]["id"] = "short"
            publish(2)
            response, late = hold(pending, port, key)
            verify(short, late, "expired", revision=3)
            check(inspect(program, short, late)["expiredWithoutReport"] == 1, "expired without report")
            origin.release.set()
            check(response.read() == LAST, "delayed SSE completion")
            verify(short, late, "expired", 200, revision=3)
            drained(4)
            info = inspect(program, short, late)
            check(info["expired2xx"] == 1 and info["available"] == 1
                  and info["expiredWithoutReport"] == 0, "late completion should not spend")
            second = fetch(port, "/final", headers=key)[0]["X-Request-Id"]
            verify(short, second, "spent", 200, revision=3)
            drained(5)
        check(not origin.leaked, "unexpected forwarded credential")
        passed("missing completion reclaims a point, late success stays expired, no double spend")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/gatepine")
    parser.add_argument("--plugin-dir", type=Path, default=ROOT / "plugins/target/debug")
    options = parser.parse_args()
    exercise(options.binary.resolve(), options.plugin_dir.resolve() / "gatepine-credits")
