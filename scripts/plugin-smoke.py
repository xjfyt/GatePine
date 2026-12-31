#!/usr/bin/env python3
"""Exercise compiled Rust plugins and GatePine with temporary loopback data."""
import argparse
import contextlib
import http.client
import http.server
import json
from pathlib import Path
import socket
import socketserver
import sqlite3
import subprocess
import tempfile
import threading
import time

from smoke import (HOST, LOCAL, ROOT, TIMEOUT, check, fetch, fixture_ports, gateway,
                   passed, random_password, running_server)


def wait_until(predicate, description):
    end = time.monotonic() + TIMEOUT
    while not predicate():
        if time.monotonic() >= end:
            raise TimeoutError(description)
        time.sleep(0.02)


@contextlib.contextmanager
def plugin(executable, path, *args, **env):
    process = subprocess.Popen([executable, path, *args], cwd=path.parent, env=env)
    try:
        wait_until(lambda: path.is_socket() or process.poll() is not None, "plugin socket")
        check(process.poll() is None, "plugin failed to start")
        yield process
    finally:
        if process.poll() is None:
            process.terminate()
        try:
            check(process.wait(timeout=TIMEOUT) == 0, "plugin abnormal exit")
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
            raise
        check(not path.exists(), "plugin left its socket behind")


def frame(reader):
    header = reader.read(4)
    size = int.from_bytes(header, "big")
    check(len(header) == 4 and 0 < size <= 16384, "unexpected plugin frame size")
    body = reader.read(size)
    check(len(body) == size, "short plugin frame")
    return header + body


class LoseFirstAck(socketserver.StreamRequestHandler):
    """Commit to the real example database, then drop its first ack to force a retry."""
    timeout = TIMEOUT

    def handle(self):
        request = frame(self.rfile)
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as meter:
            meter.settimeout(TIMEOUT)
            meter.connect(str(self.server.meter_socket))
            meter.sendall(request)
            with meter.makefile("rb") as reader:
                reply = frame(reader)
        if json.loads(reply[4:])["action"] == "ack":
            self.server.acks.append(json.loads(request[4:])["requestId"])
            if len(self.server.acks) == 1:
                return
        self.wfile.write(reply)


def relay(stack, path, target):
    server = stack.enter_context(socketserver.UnixStreamServer(str(path), LoseFirstAck))
    server.meter_socket, server.acks = target, []
    thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
    thread.start()
    stack.callback(thread.join)
    stack.callback(server.shutdown)
    return server


class Origin(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def observe(self):
        self.server.calls.append(self.path)
        if "Authorization" in self.headers or "X-API-Key" in self.headers:
            self.server.leaked = True

    def do_GET(self):
        self.observe()
        body = b'{"usage":{"prompt_tokens":0,"completion_tokens":0}}'
        if self.path == "/meter/empty":
            body = b""
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        self.observe()
        self.rfile.read(int(self.headers["Content-Length"]))
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        first = b'data: {"choices":[{"index":0,"delta":{"content":"hello"}}]}\n\n'
        last = (b'data: {"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":3}}\n\n'
                b'data: [DONE]\n\n')
        try:
            for chunk in (first, last):
                self.wfile.write(b"%x\r\n" % len(chunk) + chunk + b"\r\n")
                self.wfile.flush()
                if not self.server.release.wait(TIMEOUT):
                    self.close_connection = True
                    return
            self.wfile.write(b"0\r\n\r\n")
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True


def config(port, origin):
    base = {"host": HOST, "listenerId": "http", "requestId": True}
    proxy = {**base, "action": "proxy", "serviceId": "origin"}
    return {
        "listeners": [{"id": "http", "bind": LOCAL, "protocol": "http", "port": port}],
        "services": [{"id": "origin", "protocol": "http", "llm": True,
                      "endpoints": [{"host": LOCAL, "port": origin.server_port}]}],
        "policies": [
            {"id": "login", "plugin": {"id": "auth-v1", "credential": "bearer"}},
            {"id": "keys", "consumers": [{"id": "team", "keyEnvs": ["GATEPINE_KEY_TEAM"]}]},
            {"id": "usage", "plugin": {"id": "meter-v1", "report": True}},
        ],
        "routes": [
            {**proxy, "id": "auth", "pathPrefix": "/auth", "policyIds": ["login"]},
            {**proxy, "id": "meter", "pathPrefix": "/meter", "policyIds": ["keys", "usage"]},
            {**base, "id": "ai", "action": "ai", "pathPrefix": "/ai",
             "policyIds": ["keys", "usage"]},
        ],
        "aiTargets": [{"id": "local-chat", "alias": "demo", "provider": "openai",
                       "routeId": "ai", "model": "private", "serviceId": "origin"}],
    }


def chat(port, key, before_cancel=None):
    body = {"model": "demo", "stream": True, "messages": [{"role": "user", "content": "ping"}]}
    headers = {"Host": HOST, "Content-Type": "application/json", "Authorization": "Bearer " + key}
    with contextlib.closing(http.client.HTTPConnection(LOCAL, port, timeout=TIMEOUT)) as conn:
        conn.request("POST", "/ai/v1/chat/completions", json.dumps(body), headers)
        with conn.getresponse() as response:
            check(response.status == 200 and b"hello" in response.readline(), "stream first event")
            if before_cancel:
                before_cancel()
            else:
                check(b"data: [DONE]" in response.read(), "stream did not finish")
            return response.headers["X-Request-Id"]


def exercise(args):
    with contextlib.ExitStack() as stack:
        base = Path(stack.enter_context(tempfile.TemporaryDirectory(dir="/tmp", prefix="gp-"))).resolve()
        run, state, data = base / "run", base / "state", base / "data"
        for directory in (run, state, data):
            directory.mkdir(mode=0o700)
        token, team = random_password(), random_password()
        auth = stack.enter_context(plugin(args.plugin_dir / "gatepine-auth", run / "auth-v1.sock",
                                          GATEPINE_DEMO_BEARER=token))
        db = state / "usage.sqlite"
        stack.enter_context(plugin(args.plugin_dir / "gatepine-meter", run / "sdk.sock", db))
        link = relay(stack, run / "meter-v1.sock", run / "sdk.sock")
        origin = running_server(stack, http.server.ThreadingHTTPServer, Origin)
        origin.calls, origin.leaked = [], False
        origin.release.set()
        ports = fixture_ports()
        web = ports["web"]
        guest = stack.enter_context(gateway(
            args.binary, data, ports["admin"], False,
            extra_env={"GATEPINE_PLUGIN_DIR": str(run), "GATEPINE_KEY_TEAM": team}))
        admin = guest.session("local", random_password(), "admin", bootstrap=True)
        draft = config(web, origin)
        if args.starter:
            stack.enter_context(plugin(args.starter.resolve(), run / "team-v1.sock"))
            draft["policies"].append({"id": "team-access", "plugin": {
                "id": "team-v1", "credential": "bearer", "report": True, "timeoutMs": 500}})
            draft["routes"].append({**draft["routes"][0], "id": "starter",
                                    "pathPrefix": "/starter", "policyIds": ["team-access"]})
        admin.call("/publish", {"baseRevision": 0, "config": draft, "reason": "Plugin smoke"})
        if args.starter:
            fetch(web, "/starter", 401)
            fetch(web, "/starter", 503, headers={"Authorization": "Bearer " + random_password()})
            rows = admin.call("/metrics/plugins")["rows"]
            row, = [r for r in rows if r["id"] == "team-v1"]
            check(row["unavailable"] == 1 and row["allowed"] == row["reportPending"] == 0
                  and row["reportAcknowledged"] == 0 and not origin.calls,
                  "unconfigured starter must not forward or settle")
            passed("generated Rust starter rejects missing credentials and unconfigured accounts")
        fetch(web, "/auth", 401)
        fetch(web, "/auth", 401, headers={"Authorization": "Bearer " + random_password()})
        valid = {"Authorization": "Bearer " + token}
        fetch(web, "/auth", headers=valid)
        auth.terminate()
        check(auth.wait(timeout=TIMEOUT) == 0, "authentication plugin shutdown")
        fetch(web, "/auth", 503, headers=valid)
        check(origin.calls == ["/auth"] and not origin.leaked, "unexpected auth forwarding")
        passed("Rust authentication plugin, explicit credential consumption and offline denial")

        def delivered(count):
            stats = admin.call("/metrics")["plugins"]
            return stats["reportAcknowledged"] == count and stats["reportPending"] == 0

        headers = {"X-API-Key": team}
        empty = fetch(web, "/meter/empty", headers=headers)[0]["X-Request-Id"]
        wait_until(lambda: delivered(1), "first report retry")
        check(link.acks == [empty, empty], "lost completion ack did not preserve request ID")
        zero = fetch(web, "/meter/zero", headers=headers)[0]["X-Request-Id"]
        completed = chat(web, team)
        wait_until(lambda: delivered(3), "HTTP and AI report delivery")

        def republish():
            draft["routes"][-1]["note"] = "next revision"
            admin.call("/publish", {"baseRevision": 1, "config": draft, "reason": "In-flight SSE"})

        origin.release.clear()
        try:
            cancelled = chat(web, team, republish)
            wait_until(lambda: delivered(4), "cancelled SSE report")
        finally:
            origin.release.set()

        with contextlib.closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as ledger:
            rows = ledger.execute(
                "SELECT request_id,revision,policy,consumer_policy,consumer,route,status,"
                "input_tokens,output_tokens FROM events").fetchall()
        expected = {
            empty: ("meter", 200, None, None), zero: ("meter", 200, "0", "0"),
            completed: ("ai", 200, "7", "3"), cancelled: ("ai", 499, None, None),
        }
        check(len(rows) == 4 and {row[0]: row[5:] for row in rows} == expected,
              "missing, duplicated or misattributed observations")
        check(all(row[1:5] == ("1", "usage", "keys", "team") for row in rows),
              "incorrect revision or authenticated consumer scope")
        stats = admin.call("/metrics")["plugins"]
        check(stats["reportRetries"] == 1 and stats["reportFailed"] == 0 and not origin.leaked,
              "unexpected retries, delivery failures or forwarded credentials")
        passed("durable duplicate suppression, zero vs missing usage, SSE completion and cancellation")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/gatepine")
    parser.add_argument("--plugin-dir", type=Path, default=ROOT / "plugins/target/debug")
    parser.add_argument("--starter", type=Path, help="also check a fresh scripts/new-plugin.py binary")
    options = parser.parse_args()
    options.plugin_dir = options.plugin_dir.resolve()
    exercise(options)
