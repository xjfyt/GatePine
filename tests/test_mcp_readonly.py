"""Exercise the stdio connector as a client with only fresh local fixtures."""
import contextlib
import http.server
import json
import os
from pathlib import Path
import queue
import socket
import subprocess
import sys
import tempfile
import threading
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.smoke import LOCAL, TIMEOUT, fixture_ports, gateway, random_password, running_server

SCRIPT = ROOT / "scripts" / "mcp_readonly.py"
BINARY = os.environ.get("GATEPINE_TEST_BINARY")
TEST_KEY = "gp_t_" + "a" * 64
PRIVATE = "internal-only-marker"
METRICS = "/admin/v1/metrics"
OVERVIEW, TRAFFIC = "gatepine_overview", "gatepine_traffic"
LLM, PLUGINS = "gatepine_llm", "gatepine_plugins"
INIT = {"protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": "test", "version": "1"}}


def launch(origin, key, **options):
    # Never inherit any user credentials, gateway settings, or proxy variables.
    env = {"PATH": os.defpath, "PYTHONUTF8": "1", **options}
    if key is not None:
        env["GATEPINE_ACCESS_KEY"] = key
    return subprocess.Popen([sys.executable, "-B", str(SCRIPT), "--admin", origin],
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, env=env)


class Client:
    """Only the client controls when input closes. Any stray output fails the test."""

    def __init__(self, case, port, key=TEST_KEY, **env):
        self.case, self.key, self.seq = case, key, 0
        self.proc = launch(f"http://{LOCAL}:{port}", key, **env)
        self.lines = queue.Queue()
        self.reader = threading.Thread(target=self.pump, daemon=True)
        self.reader.start()
        case.addCleanup(self.close)

    def pump(self):
        for line in self.proc.stdout:
            self.lines.put(line)
        self.lines.put(None)

    def check_public(self, raw):
        # A failure message must not include the response body or access key.
        if self.key.encode() in raw or PRIVATE.encode() in raw:
            self.case.fail("connector disclosed a private field")

    def close(self):
        with self.proc:
            self.proc.stdin.close()
            try:
                self.proc.wait(timeout=TIMEOUT)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                raise
            self.reader.join(timeout=TIMEOUT)
            self.case.assertFalse(self.reader.is_alive())
            self.check_public(self.proc.stderr.read())
            self.case.assertEqual(self.proc.returncode, 0)
            self.case.assertTrue(self.lines.get_nowait() is None, "extra stdout after EOF")

    def send(self, data):
        raw = data if isinstance(data, bytes) else json.dumps(data).encode()
        self.proc.stdin.write(raw + b"\n")
        self.proc.stdin.flush()

    def read(self, ident):
        line = self.lines.get(timeout=TIMEOUT)
        self.case.assertTrue(line and line.endswith(b"\n"), "unexpected EOF on stdout")
        self.check_public(line)
        reply = json.loads(line.decode("utf-8"))
        self.case.assertEqual(reply["jsonrpc"], "2.0")
        self.case.assertEqual(reply["id"], ident)
        self.case.assertNotEqual("error" in reply, "result" in reply)
        return reply

    def request(self, method, params=None, error=None):
        self.seq += 1
        self.send(dict(jsonrpc="2.0", id=self.seq, method=method,
                       **({"params": params} if params is not None else {})))
        reply = self.read(self.seq)
        if error is not None:
            self.case.assertEqual(reply["error"]["code"], error)
        else:
            return reply["result"]

    def notify(self, method, **params):
        self.send(dict(jsonrpc="2.0", method=method, params=params))

    def ready(self):
        self.request("initialize", INIT)
        self.notify("notifications/initialized")
        return self

    def call(self, name, failure=None, **arguments):
        result = self.request("tools/call", dict(name=name, arguments=arguments))
        self.case.assertIs(result["isError"], failure is not None)
        self.case.assertEqual(len(result["content"]), 1)
        item = result["content"][0]
        self.case.assertEqual(item["type"], "text")
        if failure:
            self.case.assertEqual(item["text"], failure)
            self.case.assertNotIn("structuredContent", result)
        else:
            data = result["structuredContent"]
            self.case.assertEqual(json.loads(item["text"]), data)
            return data


class Metrics(http.server.BaseHTTPRequestHandler):
    """Record method and path, never retain the supplied Authorization header."""
    def log_message(self, *_):
        pass

    def do_GET(self):
        server = self.server
        server.calls.append((self.command, self.path,
                             self.headers.get("Authorization") == "Bearer " + TEST_KEY))
        closed = server.wait_for_disconnect
        server.started.set()
        if closed is not None:
            self.connection.settimeout(TIMEOUT)
            try:
                if not self.connection.recv(1):
                    closed.set()
            except ConnectionResetError:
                closed.set()
            except socket.timeout:
                pass
            return
        server.release.wait(TIMEOUT)
        body = server.body
        if not isinstance(body, bytes):
            body = json.dumps(body).encode()
        try:
            self.send_response(server.status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            if server.status == 302:
                self.send_header("Location", f"http://{LOCAL}:{server.server_port}/ignored")
            self.end_headers()
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            pass  # Expected on cancellation or early rejection of a large body.

    do_POST = do_PUT = do_PATCH = do_DELETE = do_GET


def metrics():
    return dict(revision=12, ready=True, requests=100, errors=3, active=2, bytesIn=300,
                bytesOut=3600, uptimeSeconds=200, rps=1.5, rssBytes=4096, cpuPercent=1.25,
                connections=dict(active=4, limit=256, upstream=PRIVATE),
                http=dict(samples=90, p95Ms=18.5, detail=PRIVATE),
                routes=[dict(id=PRIVATE)], logs=[dict(requestId=PRIVATE)],
                services=[dict(name=PRIVATE)], extra=PRIVATE)


class Connector(unittest.TestCase):
    def setUp(self):
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        self.server = running_server(stack, http.server.ThreadingHTTPServer, Metrics)
        self.server.calls = []
        self.server.body = metrics()
        self.server.status = 200
        self.server.release.set()
        self.server.started = threading.Event()
        self.server.wait_for_disconnect = None
        self.port = self.server.server_port

    def test_initialize_list_ping_and_invalid_method(self):
        c = Client(self, self.port)
        self.assertEqual(c.request("ping"), {})
        c.request("tools/list", error=-32002)
        result = c.request("initialize", dict(INIT, protocolVersion="2000-01-01"))
        self.assertEqual(result["protocolVersion"], INIT["protocolVersion"])
        self.assertIn("tools", result["capabilities"])
        c.request("tools/list", error=-32002)
        c.notify("notifications/initialized")
        tools = c.request("tools/list")["tools"]
        self.assertCountEqual([t["name"] for t in tools], [OVERVIEW, TRAFFIC, LLM, PLUGINS])
        for tool in tools:
            self.assertTrue(tool["annotations"]["readOnlyHint"])
            self.assertFalse(tool["annotations"]["destructiveHint"])
            schema = tool["inputSchema"]
            self.assertFalse(schema["additionalProperties"])
            self.assertEqual(set(schema.get("properties", {})),
                             {"minutes"} if tool["name"] == TRAFFIC else set())
        c.notify("notifications/unknown")
        c.request("resources/list", error=-32601)
        self.assertEqual(self.server.calls, [])

    def test_wire_bounds_bad_requests_and_next_message(self):
        c = Client(self, self.port).ready()
        for data in (b"", b"\xff", b"{", b'{"x":1,"x":2}', b'{"x":NaN}'):
            c.send(data)
            self.assertEqual(c.read(None)["error"]["code"], -32700)
        for data in (b"[]", b"x" * (65536 + 1)):
            c.send(data)
            self.assertEqual(c.read(None)["error"]["code"], -32600)
        c.send(b'{"jsonrpc":"2.0","id":"ok","method":"ping"}'.ljust(65536))
        self.assertEqual(c.read("ok")["result"], {})
        self.assertEqual(self.server.calls, [])

    def test_no_arbitrary_methods_targets_headers_or_paths(self):
        c = Client(self, self.port).ready()
        for invalid in ({"name": "gatepine_publish"}, {"name": OVERVIEW, "arguments": []},
                        {"name": OVERVIEW, "method": "POST"}):
            c.request("tools/call", invalid, error=-32602)
        for key in ("host", "path", "headers", "key", "method", "url", "minutes"):
            c.call(OVERVIEW, "invalid_arguments", **{key: PRIVATE})
        for minutes in (0, 61, "1", True, None, 1.5):
            c.call(TRAFFIC, "invalid_arguments", minutes=minutes)
        c.call(TRAFFIC, "invalid_arguments", minutes=5, path=PRIVATE)
        self.assertEqual(self.server.calls, [])

    def test_overview_and_window_are_aggregate_only(self):
        c = Client(self, self.port, http_proxy=f"http://{LOCAL}:{self.port}").ready()
        self.assertEqual(c.call(OVERVIEW), dict(
            revision=12, ready=True, requests=100, errors=3, active=2, bytesIn=300,
            bytesOut=3600, uptimeSeconds=200, rps=1.5, rssBytes=4096, cpuPercent=1.25,
            connectionsActive=4, connectionsLimit=256, httpSamples=90, httpP95Ms=18.5))
        self.server.body.update(rssBytes=0, cpuPercent=None, http=dict(samples=0, p95Ms=0))
        overview = c.call(OVERVIEW)
        for key in ("rssBytes", "cpuPercent", "httpP95Ms"):
            self.assertIsNone(overview[key])
        self.server.body["series"] = [
            dict(time=PRIVATE, requests=n, errors=1, bytesIn=3, bytesOut=4) for n in range(1, 61)]
        for minutes, args in ((5, {}), (1, {"minutes": 1}), (60, {"minutes": 60})):
            self.assertEqual(c.call(TRAFFIC, **args), dict(
                revision=12, ready=True, minutes=minutes, requests=sum(range(61 - minutes, 61)),
                errors=minutes, bytesIn=3 * minutes, bytesOut=4 * minutes))
        self.assertEqual(self.server.calls, [("GET", METRICS, True)] * 5)

    def test_llm_and_plugin_ids_are_never_returned(self):
        c = Client(self, self.port).ready()
        self.assertEqual(c.call(LLM), dict(revision=12, ready=True, observed=False))
        summary = dict(requests=2, errors=0, activeStreams=1, peakStreams=3, completedStreams=2,
                       cancelledStreams=0, failedStreams=0, inputTokens=0, outputTokens=0,
                       usageSamples=1, usageUnknown=1, usageCoverage=0.5,
                       firstContentSamples=0, firstContentP95Ms=None)
        self.server.body["llm"] = dict(summary, services=[{"id": PRIVATE}])
        self.assertEqual(c.call(LLM), dict(summary, revision=12, ready=True, observed=True))
        idle = dict(configured=True, sampled=False, inFlight=0, reportPending=0, reportFailed=0)
        self.server.body = dict(revision=13, enabled=True, capacity=512, evictions=4, rows=[
            dict(id="current", **idle), dict(id=PRIVATE, configured=False, sampled=True,
                                            inFlight=1, reportPending=3, reportFailed=2)])
        self.assertEqual(c.call(PLUGINS), dict(
            revision=13, enabled=True, evictions=4, configuredIds=1, sampledIds=1,
            inFlight=1, reportPending=3, reportFailed=2, removedWithPending=1))
        self.assertEqual(self.server.calls, [("GET", METRICS, True)] * 2 +
                         [("GET", METRICS + "/plugins", True)])

    def test_incomplete_window_and_invalid_plugin_totals_are_not_conflated_with_zero(self):
        c = Client(self, self.port).ready()
        self.server.body["series"] = [{}] * 59
        c.call(TRAFFIC, "incompatible_response")
        row = dict(configured=False, sampled=True, inFlight=0, reportPending=0, reportFailed=0)
        self.server.body = dict(revision=13, enabled=True, capacity=512, evictions=1)
        for rows in ([row] * 513, [dict(row, configured=True, sampled=False)] * 4097,
                     [dict(row, configured=True, sampled=False, reportPending=1)]):
            self.server.body["rows"] = rows
            c.call(PLUGINS, "incompatible_response")

    def test_no_retry_redirect_error_echo_or_non_numeric_values(self):
        c = Client(self, self.port).ready()
        for status, failure in ((401, "unauthorized"), (403, "forbidden"),
                                (404, "incompatible_response"), (302, "unavailable"),
                                (429, "unavailable"), (503, "unavailable")):
            self.server.status = status
            c.call(OVERVIEW, failure)
        self.server.status = 200
        for body in (PRIVATE.encode(), {}, dict(metrics(), cpuPercent=PRIVATE),
                     dict(metrics(), requests=True), dict(metrics(), revision=-1)):
            self.server.body = body
            c.call(OVERVIEW, "incompatible_response")
        self.server.body = b"x" * (4 * 1024 * 1024 + 1)
        c.call(OVERVIEW, "response_too_large")
        self.server.body = metrics()
        self.assertEqual(c.call(OVERVIEW)["requests"], 100)
        self.assertEqual(self.server.calls, [("GET", METRICS, True)] * 13)

    def test_cancelled_call_is_silent_and_second_call_is_bounded(self):
        # Keep the first HTTP request pending until the connector closes it.
        closed = self.server.wait_for_disconnect = threading.Event()
        c = Client(self, self.port).ready()
        c.send(dict(jsonrpc="2.0", id="held", method="tools/call",
                    params=dict(name=OVERVIEW, arguments={})))
        self.assertTrue(self.server.started.wait(TIMEOUT))
        c.call(OVERVIEW, "busy")
        c.notify("notifications/cancelled", requestId="held")
        self.assertEqual(c.request("ping"), {})
        self.assertTrue(closed.wait(TIMEOUT))
        self.assertEqual(self.server.calls, [("GET", METRICS, True)])
        self.server.wait_for_disconnect = None
        self.assertEqual(c.call(OVERVIEW)["revision"], 12)

    def test_eof_after_dispatch_still_returns_the_single_pending_result(self):
        self.server.release.clear()
        c = Client(self, self.port).ready()
        c.send(dict(jsonrpc="2.0", id=0, method="tools/call",
                    params=dict(name=OVERVIEW, arguments={})))
        try:
            self.assertTrue(self.server.started.wait(TIMEOUT))
            c.proc.stdin.close()
        finally:
            self.server.release.set()
        self.assertEqual(c.read(0)["result"]["structuredContent"]["revision"], 12)
        self.assertEqual(self.server.calls, [("GET", METRICS, True)])

    def test_invalid_startup_stays_offline(self):
        origin = f"http://{LOCAL}:{self.port}"
        for url, key in ((origin, None), (origin, PRIVATE), (origin + "/config", TEST_KEY),
                         (f"http://{PRIVATE}@{LOCAL}:{self.port}", TEST_KEY)):
            with launch(url, key) as proc:
                stdout, stderr = proc.communicate(timeout=TIMEOUT)
                self.assertEqual(proc.returncode, 2)
                self.assertFalse(stdout)
                self.assertFalse(PRIVATE.encode() in stderr or TEST_KEY.encode() in stderr)
        self.assertEqual(self.server.calls, [])


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for the temporary gateway")
class ScopedKey(unittest.TestCase):
    def test_only_metrics_role_counts_rotation_and_revocation(self):
        with contextlib.ExitStack() as stack:
            data = stack.enter_context(tempfile.TemporaryDirectory())
            guest = stack.enter_context(gateway(BINARY, data, fixture_ports()["admin"], False))
            admin = guest.session("mcp-test", random_password(), "admin", bootstrap=True)

            def issue(scope):
                return admin.call("/tokens", dict(name="isolated", kind="mcp", ttlDays=1,
                                                  role="viewer", scopes=[scope]))

            limited = Client(self, guest.port, issue("config:read")["token"]).ready()
            limited.call(OVERVIEW, "forbidden")
            issued = issue("metrics:read")
            c = Client(self, guest.port, issued["token"]).ready()
            self.assertEqual(c.call(OVERVIEW)["revision"], 0)
            self.assertEqual(c.call(TRAFFIC)["requests"], 0)
            self.assertFalse(c.call(LLM)["observed"])
            self.assertFalse(c.call(PLUGINS)["enabled"])
            key = next(t for t in admin.call("/tokens") if t["id"] == issued["id"])
            self.assertEqual(key["useCount"], 4)
            self.assertTrue(key["lastUsedAt"])
            self.assertEqual(key["scopes"], ["metrics:read"])
            path = "/tokens/" + issued["id"]
            rotated = admin.call(path + "/rotate", {})
            c.call(OVERVIEW, "unauthorized")
            current = Client(self, guest.port, rotated["token"]).ready()
            self.assertEqual(current.call(OVERVIEW)["revision"], 0)
            admin.call(path, method="DELETE")
            current.call(OVERVIEW, "unauthorized")
            events = [e["action"] for e in admin.call("/audit") if issued["id"] in e["detail"]]
            self.assertCountEqual(events, ["token.create", "token.rotate", "token.revoke"])
            self.assertEqual(admin.call("/config")["revision"], 0)


if __name__ == "__main__":
    unittest.main()
