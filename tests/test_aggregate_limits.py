# /// script
# requires-python = ">=3.9"
# dependencies = ["h2==4.3.0"]
# ///
"""Real loopback aggregation under saturation, cutover, timeouts and cancellation."""
from collections import Counter
import contextlib
import http.client
import http.server
import json
import socket
import threading
import time
import unittest

if __package__:
    from . import test_aggregate as fixture
else:
    import test_aggregate as fixture

try:
    from h2.config import H2Configuration
    from h2.connection import H2Connection
    from h2.errors import ErrorCodes
    from h2.events import ConnectionTerminated, DataReceived, ResponseReceived, StreamEnded, StreamReset
    from h2.settings import SettingCodes
except ModuleNotFoundError as error:
    if error.name != "h2":
        raise
    H2Connection = None


class Origin(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def log_message(self, *_):
        pass

    def do_GET(self):
        self.close_connection = True
        server = self.server
        mode = server.modes.get(self.path)
        data = json.dumps([self.path]).encode()
        if mode in ("drip", "large"):
            data = data.ljust(fixture.LIMIT)
        try:
            if mode == "headers":
                server.calls.append(self.path)
                server.release.wait(fixture.TIMEOUT)
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Connection", "close")
            self.end_headers()
            if mode in ("pause", "drip"):
                self.wfile.write(data[:1])
                server.calls.append(self.path)
                offset = 1
                if mode == "pause":
                    server.release.wait(fixture.TIMEOUT)
                else:
                    deadline = time.monotonic() + fixture.TIMEOUT
                    while time.monotonic() < deadline and not server.release.wait(.04):
                        self.wfile.write(data[offset:offset + 1])
                        offset += 1
                        server.ticks += 1
                data = data[offset:]
            elif mode != "headers":
                server.calls.append(self.path)
            self.wfile.write(data)
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            server.disconnected.set()


def result(catalog="/catalog", **extra):
    data = {"catalog": [catalog], "notice": ["/notice"], **extra}
    return {"complete": True, "data": data, "errors": {}}


@unittest.skipUnless(fixture.BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class AggregateLimits(fixture.AggregateFixture, unittest.TestCase):
    def setUp(self):
        self.start(Origin, TOKIO_WORKER_THREADS="2")
        self.origin.modes, self.origin.calls = {}, []
        self.origin.ticks = 0
        self.origin.disconnected = threading.Event()
        self.route["aggregate"]["timeoutMs"] = 5000
        self.policy["consumers"] = [{"id": "reader", "keyEnvs": [self.policy.pop("apiKeyEnv")],
                                     "maxConcurrency": 32}]
        self.services.append(dict(self.services[0], id="plain", aggregatePaths=[]))
        for service in self.services:
            service["maxInFlight"] = 16
        self.config["routes"].append({"id": "plain", "listenerId": "web", "host": fixture.HOST,
                                      "pathPrefix": "/plain", "action": "proxy", "serviceId": "plain"})

    def begin(self, path="/home"):
        conn = self.stack.enter_context(contextlib.closing(
            http.client.HTTPConnection(fixture.LOCAL, self.port, timeout=fixture.TIMEOUT)))
        conn.request("GET", path, headers=self.headers)
        return conn

    def finish(self, conn):
        with conn.getresponse() as response:
            self.assertEqual(response.status, 200)
            return json.load(response)

    def get(self, path="/home", status=200):
        headers = None if path == "/plain" else self.headers
        return json.loads(fixture.fetch(self.port, path, status, headers=headers)[1])

    def wait(self, used=0, *, hits=None, ok=None, logged=None, handed_off=False, **flights):
        # Access logging, consumer, service, node and parent guards drop separately.
        expected = {service["id"]: flights.get(service["id"], 0) for service in self.services}
        deadline = time.monotonic() + 3
        while True:
            view = self.admin.call("/metrics")
            stats = view["aggregate"]
            self.assertEqual(stats["limit"], 16)
            loads = [{row["service"]: row["inFlight"] for row in view[key]}
                     for key in ("serviceLimits", "health")]
            active = view["active"], view["consumers"][0]["active"]
            if (stats["inUse"] == used and loads == [expected, expected]
                    and (handed_off or active == (used, used))
                    and (logged is None or len(view["logs"]) == logged)
                    and (ok is None or stats["sources"]["ok"] == ok)
                    and (hits is None or len(self.origin.calls) == hits)):
                return view
            if time.monotonic() >= deadline:
                self.fail(f"expected {used} parents and {expected}, saw {stats}, "
                          f"flights {loads}, active {active}, calls {Counter(self.origin.calls)}")
            time.sleep(.02)

    def accounting(self, view, *, complete=0, partial=0, failed=0, cancelled=0, rejected=0, **sources):
        stats = view["aggregate"]
        self.assertEqual([stats[key] for key in ("complete", "partial", "failed", "cancelled", "rejected")],
                         [complete, partial, failed, cancelled, rejected])
        self.assertEqual(stats["sources"], {k: sources.get(k, 0) for k in ("ok", *fixture.ERRORS)})

    def test_service_header_and_body_deadlines_expire_before_parent(self):
        self.origin.modes.update({"/catalog": "headers", "/notice": "pause"})
        self.services[0]["timeoutMs"] = 400
        self.services[1]["responseIdleMs"] = 250
        self.publish()
        start = time.monotonic()
        self.assertEqual(self.get(status=504), {"complete": False, "data": {},
                                               "errors": {"catalog": "timeout", "notice": "timeout"}})
        self.assertLess(time.monotonic() - start, 3)
        view = self.wait()
        self.accounting(view, failed=1, timeout=2)
        self.assertCountEqual(self.origin.calls, ["/catalog", "/notice"])
        self.assertEqual({r["service"]: r["idleTimeouts"] for r in view["serviceLimits"]},
                         {"catalog": 0, "notice": 1, "plain": 0})
        self.origin.release.set()
        self.assertEqual(self.get(), result())

    def test_drip_cannot_extend_parent_deadline(self):
        self.origin.modes["/catalog"] = "drip"
        self.services[0]["responseIdleMs"] = 400
        self.route["aggregate"]["timeoutMs"] = 850
        self.publish()
        start = time.monotonic()
        reply = self.get(status=504)
        elapsed = time.monotonic() - start
        self.assertGreaterEqual(elapsed, .74)
        self.assertLess(elapsed, 3)
        self.assertGreaterEqual(self.origin.ticks, 5)
        self.assertFalse(reply["complete"])
        self.assertEqual(reply["data"], {})
        # A delayed wakeup may consume the final 5 ms reserved for assembly.
        self.assertIn(reply["errors"], [{"catalog": "timeout"}, {"_gateway": "timeout"}])
        view = self.wait()
        self.accounting(view, failed=1, ok=1, timeout=1)
        self.assertEqual(sum(row["idleTimeouts"] for row in view["serviceLimits"]), 0)
        self.assertTrue(self.origin.disconnected.wait(2))
        self.assertCountEqual(self.origin.calls, ["/catalog", "/notice"])

    def test_service_busy_is_distinct_from_parent_saturation(self):
        self.origin.modes["/notice"] = "pause"
        self.services[1]["maxInFlight"] = 1
        self.config["routes"].append(dict(self.config["routes"][1], id="shared",
                                          pathPrefix="/shared", serviceId="notice"))
        self.publish()
        first = self.begin()
        self.wait(1, notice=1, hits=2)
        self.assertEqual(self.get(), {"complete": False, "data": {"catalog": ["/catalog"]},
                                      "errors": {"notice": "busy"}})
        fixture.fetch(self.port, "/shared", 503)
        self.assertEqual(self.get("/plain"), ["/plain"])
        self.sources[1]["required"] = True
        self.publish()
        self.assertEqual(self.get(status=503), {"complete": False, "data": {},
                                                "errors": {"notice": "busy"}})
        view = self.wait(1, notice=1)
        self.assertEqual(next(r for r in view["serviceLimits"] if r["service"] == "notice")["rejected"], 3)
        self.assertCountEqual(self.origin.calls, ["/catalog"] * 3 + ["/notice", "/plain"])
        self.origin.release.set()
        self.assertEqual(self.finish(first), result())
        self.assertEqual(self.get(), result())
        self.accounting(self.wait(), complete=2, partial=1, failed=1, ok=6, busy=2)

    def test_all_workers_routes_and_versions_share_sixteen_slots(self):
        for name in ("stock", "badge"):
            self.services.append(dict(self.services[0], id=name, aggregatePaths=["/" + name]))
            self.sources.append({"name": name, "serviceId": name, "path": "/" + name})
        paths = [item["path"] for item in self.sources]
        self.origin.modes = dict.fromkeys([*paths, "/replacement"], "pause")
        self.publish()
        old = [self.begin() for _ in range(8)]
        self.wait(8, hits=32, catalog=8, notice=8, stock=8, badge=8)
        self.route.update(id="next", pathPrefix="/next")
        self.services[0]["aggregatePaths"] = ["/replacement"]
        self.sources[0]["path"] = "/replacement"
        self.publish()
        new = [self.begin("/next") for _ in range(8)]
        full = dict(catalog=16, notice=16, stock=16, badge=16)
        view = self.wait(16, hits=64, **full)
        self.assertEqual(view["upstreamPools"]["reactors"], 2)
        self.assertCountEqual(self.origin.calls, paths * 8 + ["/replacement", *paths[1:]] * 8)
        for path in ("/next", "/home"):
            if path == "/home":
                self.rollback(1)
            self.assertEqual(self.get(path, 503), {"complete": False, "data": {},
                                                  "errors": {"_gateway": "busy"}})
            self.assertEqual(self.get("/plain"), ["/plain"])
        self.accounting(self.wait(16, hits=66, **full), failed=2, rejected=2)
        self.origin.release.set()
        extra = {"stock": ["/stock"], "badge": ["/badge"]}
        for clients, source in ((old, "/catalog"), (new, "/replacement")):
            for client in clients:
                self.assertEqual(self.finish(client), result(source, **extra))
        self.assertEqual(self.get(), result(**extra))
        view = self.wait(hits=70, logged=21)
        self.accounting(view, complete=17, rejected=2, failed=2, ok=68)
        self.assertEqual(view["consumers"][0]["requests"], 19)
        logs = Counter((r["route"], r["revision"], r["status"], r["reason"])
                       for r in view["logs"] if r["route"] != "plain")
        self.assertEqual(logs, {("home", 1, 200, "aggregate"): 8,
                                ("next", 2, 200, "aggregate"): 8,
                                ("next", 2, 503, "aggregate_busy"): 1,
                                ("home", 3, 503, "aggregate_busy"): 1,
                                ("home", 3, 200, "aggregate"): 1})

    def test_disconnect_after_one_source_reclaims_all_leases(self):
        self.origin.modes["/notice"] = "drip"
        self.services[1]["maxInFlight"] = self.policy["consumers"][0]["maxConcurrency"] = 1
        self.publish()
        client = self.begin()
        self.accounting(self.wait(1, hits=2, notice=1, ok=1), ok=1)
        client.close()
        view = self.wait(logged=1)
        self.accounting(view, cancelled=1, ok=1)
        self.assertEqual([(item["status"], item["reason"]) for item in view["logs"]], [(499, "cancelled")])
        self.assertTrue(self.origin.disconnected.wait(2))
        self.origin.release.set()
        self.assertEqual(self.get(), result())
        self.accounting(self.wait(), cancelled=1, complete=1, ok=3)

    def open_h2(self, *streams, pause=False):
        self.sock = self.stack.enter_context(socket.create_connection(
            (fixture.LOCAL, self.port), timeout=fixture.TIMEOUT))
        self.h2 = H2Connection(H2Configuration(client_side=True, header_encoding="ascii"))
        self.h2.initiate_connection()
        if pause:
            self.h2.update_settings({SettingCodes.INITIAL_WINDOW_SIZE: 0})
        for stream in streams:
            self.h2.send_headers(stream, [(":method", "GET"), (":scheme", "http"),
                                          (":authority", fixture.HOST), (":path", "/home"),
                                          ("x-api-key", self.key)], end_stream=True)
        self.sock.sendall(self.h2.data_to_send())

    def reset(self, stream):
        self.h2.reset_stream(stream, ErrorCodes.CANCEL)
        self.sock.sendall(self.h2.data_to_send())

    def receive(self, stream, *, headers_only=False):
        body, status = bytearray(), None
        while packet := self.sock.recv(65536):
            for event in self.h2.receive_data(packet):
                if isinstance(event, (ConnectionTerminated, StreamReset)):
                    self.fail(f"unexpected server event {event}")
                if isinstance(event, ResponseReceived):
                    self.assertEqual(event.stream_id, stream)
                    status = dict(event.headers)[":status"]
                    self.assertEqual(status, "200")
                    if headers_only:
                        return
                if isinstance(event, DataReceived):
                    self.assertEqual(event.stream_id, stream)
                    body.extend(event.data)
                    self.h2.acknowledge_received_data(event.flow_controlled_length, stream)
                if isinstance(event, StreamEnded):
                    self.assertEqual((event.stream_id, status), (stream, "200"))
                    return json.loads(body)
            self.sock.sendall(self.h2.data_to_send())
        self.fail("HTTP/2 connection closed before the expected stream event")

    @unittest.skipUnless(H2Connection, "install h2 to check individual stream cancellation")
    def test_http2_cancel_one_of_two_streams_keeps_the_other_running(self):
        self.origin.modes["/notice"] = "drip"
        self.publish()
        self.open_h2(1, 3)
        view = self.wait(2, hits=4, notice=2, ok=2)
        self.assertEqual(view["connections"]["active"], 1)
        self.accounting(view, ok=2)
        self.reset(1)
        self.accounting(self.wait(1, notice=1), cancelled=1, ok=2)
        self.assertTrue(self.origin.disconnected.wait(2))
        self.origin.release.set()
        self.assertEqual(self.receive(3), result())
        self.accounting(self.wait(), cancelled=1, complete=1, ok=3)

    @unittest.skipUnless(H2Connection, "install h2 to check a stalled download")
    def test_http2_zero_receive_window_holds_response_slot_until_reset(self):
        self.origin.modes["/catalog"] = "large"
        self.publish()
        self.open_h2(1, pause=True)
        self.receive(1, headers_only=True)
        self.accounting(self.wait(1, handed_off=True), complete=1, ok=2)
        self.assertEqual(self.get("/plain"), ["/plain"])
        self.accounting(self.wait(1, handed_off=True), complete=1, ok=2)
        self.reset(1)
        self.accounting(self.wait(), complete=1, ok=2)
        self.assertEqual(self.get(), result())
        self.accounting(self.wait(), complete=2, ok=4)


if __name__ == "__main__":
    unittest.main()
