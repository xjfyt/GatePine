"""Exercise authenticated JSON aggregation on a disposable loopback gateway."""
import contextlib
import http.client
import http.server
import json
import os
import socketserver
import sys
import tempfile
import threading
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (HOST, LOCAL, TIMEOUT, fetch, fixture_ports, gateway,
                           random_password, running_server)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
KEY_ENV = "GATEPINE_KEY_AGGREGATE"
PORTAL = "https://shop.example.org"
LIMIT = 64 * 1024
ERRORS = ("timeout", "busy", "unavailable", "upstream", "invalid_json", "too_large")


def config(port, origin_port):
    names = ("catalog", "notice")
    sources = [{"name": name, "serviceId": name, "path": "/" + name,
                "required": name == "catalog"} for name in names]
    return {
        "listeners": [{"id": "web", "protocol": "http", "bind": LOCAL, "port": port}],
        "services": [{"id": name, "protocol": "http", "aggregatePaths": ["/" + name],
                      "endpoints": [{"host": LOCAL, "port": origin_port}]} for name in names],
        "policies": [{"id": "read", "apiKeyEnv": KEY_ENV}],
        "routes": [{"id": "home", "listenerId": "web", "host": HOST, "methods": ["GET"],
                    "pathPrefix": "/home", "exactPath": True, "policyIds": ["read"],
                    "action": "aggregate", "requestId": True,
                    "aggregate": {"sources": sources, "timeoutMs": 1000}}],
    }


class OriginServer(http.server.ThreadingHTTPServer):
    request_queue_size = 100


class AggregateFixture:
    """Shared setup for the functional and saturation suites."""

    def start(self, handler, *, binary=BINARY, server=OriginServer, **env):
        self.stack = stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        self.origin = running_server(stack, server, handler)
        ports = fixture_ports()
        self.port, self.control = ports["web"], ports["admin"]
        self.key = random_password()
        self.headers = {"Host": HOST, "X-API-Key": self.key}
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gp-aggregate-"))
        guest = stack.enter_context(gateway(binary, folder, self.control, False,
                                            extra_env={**env, KEY_ENV: self.key}))
        stack.callback(self.origin.release.set)
        self.admin = guest.session("local", random_password(), "admin", bootstrap=True)
        self.revision = 0
        self.config = config(self.port, self.origin.server_port)
        self.policy, self.route = self.config["policies"][0], self.config["routes"][0]
        self.sources, self.services = self.route["aggregate"]["sources"], self.config["services"]

    def change(self, endpoint, **body):
        result = self.admin.call(endpoint, {"baseRevision": self.revision,
                                            "reason": "Aggregate loopback test", **body})
        self.revision += 1
        self.assertEqual(result["revision"], self.revision)
        return result

    def publish(self):
        return self.change("/publish", config=self.config)

    def rollback(self, revision):
        return self.change("/rollback", revision=revision)


def reply(body=b'{"id":2}', *, status=200, mime="application/json", extra="", framing=None):
    """Allow repeated headers, exact framing and premature EOF on the wire."""
    content = "" if mime is None else f"Content-Type: {mime}\r\n"
    if framing is None:
        framing = f"Content-Length: {len(body)}"
    return (f"HTTP/1.1 {status} private-origin\r\nConnection: close\r\n"
            f"X-Private: origin\r\nSet-Cookie: origin=1\r\nCache-Control: public\r\n"
            f"X-Request-ID: from-origin\r\n{content}{extra}{framing}\r\n\r\n").encode() + body


def chunks(*parts, end=b"0\r\n\r\n", **kwargs):
    wire = b"".join(b"%x\r\n" % len(part) + part + b"\r\n" for part in parts) + end
    return reply(wire, framing="Transfer-Encoding: chunked", **kwargs)


class Origin(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def do_GET(self):
        self.close_connection = True
        # Record header names only, except for the three permitted values.
        fields = ("Host", "Accept", "Accept-Encoding")
        self.server.hits.append((self.command, self.path, sorted(h.lower() for h in self.headers),
                                 tuple(self.headers.get(h) for h in fields)))
        action = self.server.replies.get(self.path, reply(status=404))
        try:
            if callable(action):
                action(self)
            else:
                self.wfile.write(action)
        except (BrokenPipeError, ConnectionResetError):
            pass  # Early rejection can close a response before the last chunk.

    do_POST = do_HEAD = do_OPTIONS = do_GET


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class Aggregate(AggregateFixture, unittest.TestCase):
    def boot(self, **env):
        self.start(Origin, **env)
        self.origin.hits = []
        self.origin.replies = {"/catalog": reply(b'{"id":1}'), "/notice": reply()}

    def result(self, data, errors=None, status=200, **headers):
        fields, raw = fetch(self.port, "/home", status, headers={**self.headers, **headers})
        self.assertEqual(fields.get_all("Content-Type"), ["application/json"])
        self.assertEqual(fields.get_all("Cache-Control"), ["no-store"])
        self.assertNotIn(fields["X-Request-ID"], (None, "from-origin", "from-client"))
        for key in ("Set-Cookie", "X-Private", "Location", "Content-Encoding", "Trailer"):
            self.assertNotIn(key, fields)
        self.assertFalse(self.key.encode() in raw or self.key in str(fields))
        body = json.loads(raw)
        self.assertIs(body["complete"], not errors)
        self.assertEqual(body, {"complete": not errors, "data": data, "errors": errors or {}})
        self.assertEqual(list(body["data"]), list(data))
        self.assertEqual(list(body["errors"]), list(errors or {}))
        return fields, raw

    def metrics(self, ready):
        end = time.monotonic() + 3
        while True:
            view = self.admin.call("/metrics")
            if ready(view):
                return view
            if time.monotonic() >= end:
                self.fail(f"unexpected aggregate state {view.get('aggregate')}, health {view['health']}")
            time.sleep(.02)

    def counts(self, complete=0, partial=0, failed=0, **sources):
        view = self.metrics(lambda m: m["active"] == m["aggregate"]["inUse"] == 0)
        self.assertEqual(view["aggregate"], {
            "limit": 16, "inUse": 0, "complete": complete, "partial": partial, "failed": failed,
            "cancelled": 0, "rejected": 0, "sources": {**dict.fromkeys(("ok", *ERRORS), 0), **sources},
        })
        return view

    def test_parallel_sources_keep_config_order_and_private_headers(self):
        self.boot()
        second = running_server(self.stack, OriginServer, Origin)
        second.hits, second.replies = [], {}
        self.services[1]["endpoints"][0]["port"] = second.server_port
        self.sources.reverse()  # Make the expected wire order differ from alphabetical order.
        self.route["aggregate"]["timeoutMs"] = 5000
        self.policy.update(corsOrigins=[PORTAL], responseHeaders={"X-Parent": "home"})
        self.publish()
        packets = {"catalog": b' { "id": 18446744073709551616, "value": 2.300e+01 } ',
                   "notice": b'{"id":2}'}
        expected = {name: json.loads(packets[name]) for name in ("notice", "catalog")}
        inbound = {"Cookie": "session=private", "Authorization": "Bearer " + random_password(),
                   "Origin": PORTAL, "X-Request-ID": "from-client", "X-Private": "client",
                   "X-Forwarded-For": "192.0.2.17", "Accept-Encoding": "gzip", "User-Agent": "client"}
        ids, size = set(), 0
        for delayed in packets:
            # Neither response starts until both requests arrive. Release the
            # second only once GatePine has finished reading the first.
            both, release = threading.Barrier(2, timeout=3), threading.Event()

            def serve(request):
                name = request.path[1:]
                try:
                    both.wait()
                except threading.BrokenBarrierError:
                    return
                if name == delayed:
                    release.wait(TIMEOUT)
                request.wfile.write(reply(packets[name]))

            self.origin.replies["/catalog"] = second.replies["/notice"] = serve
            with ThreadPoolExecutor(1) as client:
                response = client.submit(self.result, expected, **inbound)
                try:
                    self.metrics(lambda m: m["aggregate"]["sources"]["ok"] == 2 * len(ids) + 1
                                 and [n["service"] for n in m["health"] if n["inFlight"]] == [delayed])
                    self.assertFalse(response.done())
                finally:
                    release.set()
                fields, raw = response.result()
            for packet in packets.values():
                self.assertIn(packet, raw)
            self.assertEqual(fields["Access-Control-Allow-Origin"], PORTAL)
            self.assertEqual(fields["X-Parent"], "home")
            ids.add(fields["X-Request-ID"])
            size += len(raw)
        for node, path in ((self.origin, "/catalog"), (second, "/notice")):
            self.assertEqual(node.hits, [("GET", path, ["accept", "accept-encoding", "host"],
                                         (f"{LOCAL}:{node.server_port}", "application/json", "identity"))] * 2)
        view = self.counts(complete=2, ok=4)
        self.assertEqual((len(ids), view["requests"], view["bytesOut"]), (2, 2, size))
        self.assertEqual(view["services"], [])
        self.assertCountEqual([row["requestId"] for row in view["logs"]], ids)
        for row in view["logs"]:
            self.assertEqual((row["route"], row["service"], row["upstream"], row["reason"],
                              row["revision"], row["status"]), ("home", "", "", "aggregate", 1, 200))

    def test_only_plain_authenticated_empty_get_can_start_a_read(self):
        self.boot()
        self.publish()
        for path in ("/home?", "/home?source=/notice", "/home?x=1&x=2"):
            fetch(self.port, path, 400, headers=self.headers)
        for field in ("Range", "If-Match", "If-None-Match", "If-Modified-Since", "If-Range",
                      "iF-Custom", "Upgrade", "Trailer"):
            with self.subTest(field=field):
                fetch(self.port, "/home", 400, headers={**self.headers, field: "value"})
        for body, headers in ((b"x", {}), (b"0\r\n\r\n", {"Transfer-Encoding": "chunked"})):
            with contextlib.closing(http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)) as c:
                c.request("GET", "/home", body, {**self.headers, **headers})
                with c.getresponse() as response:
                    self.assertEqual(response.status, 400)
                    response.read()
        for method in ("POST", "HEAD", "OPTIONS"):
            fetch(self.port, "/home", 404, method, headers=self.headers)
        fetch(self.port, "/home/other", 404, headers=self.headers)
        fetch(self.port, "/home", 404, headers={**self.headers, "Host": "other.example.org"})
        fetch(self.port, "/home", 401)
        fetch(self.port, "/home", 401, headers={"X-API-Key": random_password()})
        self.counts()
        self.assertFalse(self.origin.hits)
        self.result({"catalog": {"id": 1}, "notice": {"id": 2}}, **{"Content-Length": "0"})
        self.counts(complete=1, ok=2)

    def test_optional_acl_uses_resolved_peer_and_preflight_stays_local(self):
        self.boot()
        self.config["listeners"][0]["trustedProxies"] = [LOCAL]
        self.services[1]["denyIps"] = ["192.0.2.0/24"]
        self.policy.update(corsOrigins=[PORTAL], corsHeaders=["x-api-key"], corsMaxAge=120)
        self.publish()
        allowed = {"X-Forwarded-For": "198.51.100.3"}
        denied = {"X-Forwarded-For": "192.0.2.42"}
        fetch(self.port, "/home", 400, headers=self.headers)
        fetch(self.port, "/home", 403, headers={**self.headers, **denied})
        preflight = {**allowed, "Origin": PORTAL, "Access-Control-Request-Method": "GET",
                     "Access-Control-Request-Headers": "X-API-Key"}
        fields, raw = fetch(self.port, "/home?", 204, "OPTIONS", headers=preflight)
        self.assertEqual((fields["Access-Control-Allow-Origin"], fields["Access-Control-Max-Age"], raw),
                         (PORTAL, "120", b""))
        fetch(self.port, "/home", 403, "OPTIONS", headers={**preflight, "Origin": "https://other.test"})
        self.counts()
        self.assertFalse(self.origin.hits)
        self.result({"catalog": {"id": 1}, "notice": {"id": 2}}, **allowed)
        self.counts(complete=1, ok=2)

    def test_reject_upstream_status_metadata_trailers_and_short_reads(self):
        self.boot()
        self.publish()
        cases = {
            "redirect": reply(status=302, extra="Location: /follow\r\n"),
            "partial": reply(status=206),
            "real 503": reply(status=503),
            "bad media type": reply(mime="application/problem+json"),
            "real 504": reply(status=504),
            "no media type": reply(mime=None),
            "duplicate media type": reply(extra="Content-Type: application/json\r\n"),
            "charset": reply(mime="application/json; charset=latin1"),
            "extra parameter": reply(mime="application/json; charset=utf-8; profile=x"),
            "encoding": reply(extra="Content-Encoding: gzip\r\n"),
            "hop field": reply(extra="Connection: Content-Encoding\r\nContent-Encoding: gzip\r\n"),
            "declared trailer": chunks(b"[]", extra="Trailer: X-End\r\n"),
            "actual trailer": chunks(b"[]", end=b"0\r\nX-End: private\r\n\r\n"),
            "truncated": reply(b"[]", framing="Content-Length: 9"),
            "unfinished chunks": chunks(b"[]", end=b""),
        }
        for case, packet in cases.items():
            with self.subTest(case=case):
                self.origin.replies["/notice"] = packet
                self.result({"catalog": {"id": 1}}, {"notice": "upstream"})
        self.assertCountEqual([row[1] for row in self.origin.hits], ["/catalog", "/notice"] * len(cases))
        view = self.counts(partial=len(cases), ok=len(cases), upstream=len(cases))
        self.assertEqual({row["reason"] for row in view["logs"]}, {"aggregate_partial"})

    def test_optional_drain_and_body_stall_keep_the_required_result(self):
        self.boot()
        service = self.services[1]
        service["endpoints"][0]["drain"] = True
        self.publish()
        self.result({"catalog": {"id": 1}}, {"notice": "unavailable"})
        self.assertEqual([row[1] for row in self.origin.hits], ["/catalog"])

        def stall(request):
            request.wfile.write(reply(b"[", framing="Content-Length: 2"))
            request.server.release.wait(TIMEOUT)

        self.origin.replies["/notice"] = stall
        service["endpoints"][0]["drain"] = False
        service["responseIdleMs"] = 200
        self.publish()
        self.result({"catalog": {"id": 1}}, {"notice": "timeout"})
        view = self.counts(partial=2, ok=2, unavailable=1, timeout=1)
        self.assertEqual(view["serviceLimits"][0]["idleTimeouts"], 1)

    def test_json_boundaries_are_checked_before_raw_bytes_are_grouped(self):
        self.boot()
        self.publish()
        depth = b"[" * 32 + b"0" + b"]" * 32
        values = b"[" + b"0," * 4094 + b"0]"
        valid = [depth, values, ' [{"松":"🌲"},{"松":2}]\n'.encode()]
        for packet in valid:
            self.origin.replies["/notice"] = chunks(packet[:1], packet[1:], mime='Application/JSON; charset="UTF-8"')
            _, raw = self.result({"catalog": {"id": 1}, "notice": json.loads(packet)})
            self.assertIn(packet, raw)
        invalid = [b"", b"true", b"42", b'"abc"', b'["\xff"]', br'["\ud800"]', b"[]{}", b"[] xyz",
                   b'{"n":1e400}', b'{"a":0,"a":1}', br'[{"a":0,"\u0061":1}]',
                   b"[" + depth + b"]", b"[0," + values[1:]]
        for body in invalid:
            with self.subTest(prefix=body[:32]):
                self.origin.replies["/notice"] = reply(body)
                self.result({"catalog": {"id": 1}}, {"notice": "invalid_json"})
        view = self.counts(complete=len(valid), partial=len(invalid), invalid_json=len(invalid),
                           ok=2 * len(valid) + len(invalid))
        self.assertTrue(all(row["healthy"] for row in view["health"]))

    def test_four_full_sources_and_early_rejection_one_byte_over(self):
        self.boot()
        for service in self.services:
            name = service["id"] + "_more"
            service["aggregatePaths"].append("/" + name)
            self.sources.append({"name": name, "serviceId": service["id"], "path": "/" + name})
        self.publish()
        full = b"[]".ljust(LIMIT)
        for source in self.sources:
            self.origin.replies[source["path"]] = reply(full)
        self.origin.replies["/notice"] = chunks(full[:7], full[7:])
        data = {s["name"]: [] for s in self.sources}
        _, raw = self.result(data)
        self.assertEqual(raw.count(full), 4)
        self.assertLessEqual(len(raw), 258 * 1024)
        del data["notice"]
        for packet in (reply(b"", framing=f"Content-Length: {LIMIT + 1}"), chunks(full, b" ", end=b"")):
            # Both replies stay open. Waiting for the rest would return timeout.
            def unfinished(request, wire=packet):
                request.wfile.write(wire)
                request.server.release.wait(TIMEOUT)

            self.origin.replies["/notice"] = unfinished
            self.result(data, {"notice": "too_large"})
        self.counts(complete=1, partial=2, ok=10, too_large=2)

    def test_only_required_errors_determine_status_and_no_success_data_escapes(self):
        self.boot()
        self.services[1]["endpoints"][0]["drain"] = True
        self.services.append(dict(self.services[0], id="slow", aggregatePaths=["/slow"], timeoutMs=200))
        self.services[0]["aggregatePaths"].append("/kept")
        self.sources.insert(0, {"name": "slow", "serviceId": "slow", "path": "/slow", "required": False})
        self.sources.append({"name": "kept", "serviceId": "catalog", "path": "/kept"})
        self.origin.replies.update({"/slow": lambda req: req.server.release.wait(TIMEOUT),
                                    "/catalog": reply(b"not-json"), "/kept": reply(b'["private"]')})
        errors = {"slow": "timeout", "catalog": "invalid_json", "notice": "unavailable"}
        for index, status in ((1, 502), (2, 503), (0, 504)):
            self.sources[index]["required"] = True
            self.publish()
            self.result({}, errors, status)
        view = self.counts(failed=3, ok=3, unavailable=3, timeout=3, invalid_json=3)
        self.assertCountEqual([row[1] for row in self.origin.hits], ["/catalog", "/kept", "/slow"] * 3)
        self.assertCountEqual([(r["revision"], r["reason"]) for r in view["logs"]],
                              [(1, "aggregate_failed"), (2, "aggregate_failed"), (3, "aggregate_timeout")])

    def reject_config(self, config):
        change = {"config": config, "baseRevision": self.revision, "reason": "Invalid aggregate"}
        for endpoint in ("/preview", "/publish"):
            self.admin.call(endpoint, change, expected=(422,))

    @unittest.skipUnless(os.name == "posix", "plugin transport needs Unix sockets")
    def test_one_consumer_admission_and_plugin_receipt_per_parent(self):
        if __package__:
            from .test_plugin_drain import Peer
        else:
            from test_plugin_drain import Peer

        folder = tempfile.TemporaryDirectory(prefix="gp-ag-", dir="/tmp")
        self.addCleanup(folder.cleanup)
        self.boot(GATEPINE_PLUGIN_DIR=folder.name)
        peer = self.stack.enter_context(socketserver.UnixStreamServer(folder.name + "/meter.sock", Peer))
        peer.events, peer.hold, peer.finish, peer.authorize = [], None, "ack", "forbidden"
        worker = threading.Thread(target=peer.serve_forever, args=(.05,), daemon=True)
        worker.start()
        self.stack.callback(worker.join)
        self.stack.callback(peer.shutdown)
        self.policy["consumers"] = [{"id": "buyer", "keyEnvs": [self.policy.pop("apiKeyEnv")], "rpm": 5}]
        self.policy.update(plugin={"id": "meter", "report": True}, corsOrigins=[PORTAL])
        self.route["aggregate"]["timeoutMs"] = 500
        self.reject_config(self.config)  # The default plugin timeout is also 500 ms.
        self.route["aggregate"]["timeoutMs"] = 2000
        self.services[1]["denyIps"] = [LOCAL]
        self.publish()
        fetch(self.port, "/home", 403, headers=self.headers)
        del self.services[1]["denyIps"]
        self.publish()
        fetch(self.port, "/home", 204, "OPTIONS", headers={
            "Origin": PORTAL, "Access-Control-Request-Method": "GET", **self.headers})
        fetch(self.port, "/home", 401)
        fetch(self.port, "/home?", 400, headers=self.headers)
        self.assertFalse(peer.events)
        for action, status in (("forbidden", 403), (None, 503)):
            peer.authorize = action
            fetch(self.port, "/home", status, headers=self.headers)
        self.assertFalse(self.origin.hits)
        self.assertEqual([event["kind"] for event in peer.events], ["authorize", "authorize"])
        self.counts()

        peer.authorize = "allow"
        attempts = [({"catalog": {"id": 1}, "notice": {"id": 2}}, {}, 200),
                    ({"catalog": {"id": 1}}, {"notice": "upstream"}, 200),
                    ({}, {"catalog": "upstream"}, 502)]
        for number, (data, errors, status) in enumerate(attempts, 1):
            self.origin.replies["/catalog"] = reply(b'{"id":1}', status=400 if number == 3 else 200)
            self.origin.replies["/notice"] = reply(status=503 if number == 2 else 200)
            headers, raw = self.result(data, errors, status, Origin=PORTAL)
            self.assertEqual(headers["Access-Control-Allow-Origin"], PORTAL)
            self.metrics(lambda m: m["plugins"]["reportAcknowledged"] == number)
            context = {"policy": "read", "route": "home", "revision": 2, "version": 1,
                       "requestId": headers["X-Request-ID"], "consumerPolicy": "read", "consumer": "buyer"}
            self.assertEqual(peer.events[-2:], [
                dict(context, kind="authorize", method="GET", report=True),
                dict(context, kind="finish", status=status, bytesIn=0, bytesOut=len(raw)),
            ])
        fetch(self.port, "/home", 429, headers=self.headers)
        self.assertEqual((len(peer.events), len(self.origin.hits)), (8, 6))
        view = self.counts(complete=1, partial=1, failed=1, ok=4, upstream=2)
        row, = view["consumers"]
        self.assertEqual((row["requests"], row["rejected"], row["active"]), (5, 1, 0))
        self.assertFalse(self.key in json.dumps(view))

    def test_publication_defaults_rejections_and_legacy_round_trip(self):
        self.boot()
        plain = dict(self.route, action="proxy", serviceId="catalog")
        del plain["aggregate"]
        legacy = dict(self.config, routes=[plain], services=[dict(self.services[0], aggregatePaths=[])])
        old = self.change("/publish", config=legacy)["config"]
        self.assertNotIn("aggregate", old["routes"][0])
        self.assertNotIn("aggregatePaths", old["services"][0])
        self.assertNotIn("aggregate", self.admin.call("/metrics"))
        del self.route["aggregate"]["timeoutMs"], self.sources[0]["required"]
        current = self.publish()
        plan = current["config"]["routes"][0]["aggregate"]
        self.assertEqual(plan, {"sources": [dict(self.sources[0], required=True), self.sources[1]],
                                "timeoutMs": 1000})
        self.counts()
        first, second = self.sources
        invalid_routes = [
            {"action": "proxy", "serviceId": "catalog"}, {"policyIds": []}, {"host": "*"},
            {"methods": ["GET", "POST"]}, {"exactPath": False}, {"query": {"a": "b"}},
            {"rewritePrefix": "/elsewhere"}, {"aggregate": dict(plan, timeoutMs=5001)},
            {"aggregate": {"sources": [first, dict(second, name=first["name"])]}},
            {"aggregate": {"sources": [first, dict(first, name=second["name"])]}},
            {"aggregate": {"sources": [dict(first, required=False), second]}},
        ]
        for patch in invalid_routes:
            with self.subTest(route=patch):
                self.reject_config(dict(self.config, routes=[dict(self.route, **patch)]))
        for patch in ({"requestHeaders": {"X-App": "admin"}}, {"removeRequestHeaders": ["X-App"]},
                      {"responseHeaders": {"cAcHe-ContRoL": "public"}}, {"removeResponseHeaders": ["Content-Type"]}):
            with self.subTest(policy=patch):
                self.reject_config(dict(self.config, policies=[dict(self.policy, **patch)]))
        self.reject_config(dict(self.config, services=self.services[:1]))
        for patch in ({"aggregatePaths": []}, {"aggregatePaths": ["/notice", "/v1/../private"]},
                      {"preserveHost": True}, {"retries": 1}, {"llm": True},
                      {"endpoints": [{"host": "127.0.0.2", "port": self.control}]},
                      {"endpoints": [{"host": "127.0.0.2", "port": self.port}]}):
            with self.subTest(service=patch):
                services = [self.services[0], dict(self.services[1], **patch)]
                self.reject_config(dict(self.config, services=services))
        self.assertEqual(self.admin.call("/config"), current)
        self.assertFalse(self.origin.hits)
        self.result({"catalog": {"id": 1}, "notice": {"id": 2}})
        self.assertEqual(self.rollback(1)["config"], old)
        self.counts(complete=1, ok=2)


if __name__ == "__main__":
    unittest.main()
