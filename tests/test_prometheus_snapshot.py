"""Compare the bounded Prometheus scrape to a quiet loopback gateway's JSON."""
import contextlib
import http.client
import http.server
import os
from pathlib import Path
import re
import socket
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (CHUNK, HOST, LOCAL, TAIL, TIMEOUT, HttpOrigin, fetch,
                           fixture_ports, gateway, random_password, running_server)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
PATH = "/admin/v1/metrics/prometheus"
SERVICE = '{service="orders"}'
NODE = '{service="orders",node="0"}'


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class PrometheusSnapshot(unittest.TestCase):
    def setUp(self):
        self.stack = contextlib.ExitStack()
        self.addCleanup(self.stack.close)
        self.origin = running_server(self.stack, http.server.ThreadingHTTPServer, HttpOrigin)
        self.ports = fixture_ports()
        self.revision = 0
        self.secret = random_password()

    def start(self, **env):
        folder = self.stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-prom-"))
        self.guest = self.stack.enter_context(gateway(
            BINARY, folder, self.ports["admin"], False, extra_env=env))
        self.admin = self.guest.session("privateuser", random_password(), "admin", bootstrap=True)

    def config(self):
        return {
            "listeners": [{"id": "edge", "protocol": "http", "bind": LOCAL, "port": self.ports["web"]}],
            "services": [{"id": "orders", "protocol": "http", "maxInFlight": 1,
                          "note": "private-note", "responseIdleMs": 11250,
                          "endpoints": [{"host": LOCAL, "port": self.origin.server_port}]}],
            "routes": [{"id": "stream", "listenerId": "edge", "host": HOST, "requestId": True,
                        "pathPrefix": "/", "action": "proxy", "serviceId": "orders"}],
        }

    def publish(self, config):
        result = self.admin.call("/publish", {"baseRevision": self.revision, "config": config,
                                              "reason": "Loopback Prometheus comparison"})
        self.revision += 1
        self.assertEqual(result["revision"], self.revision)

    def scrape(self, token=None):
        headers, body = fetch(self.ports["admin"], PATH, headers={
            "Authorization": "Bearer " + (token or self.admin.token)})
        self.assertEqual(headers["Content-Type"], "text/plain; version=0.0.4; charset=utf-8")
        self.assertTrue(body.endswith(b"\n"))
        text = body.decode()
        for private in (LOCAL, HOST, self.secret, "private-note", "privateuser", "private-url",
                        "private-rid", "hidden-plugin", "192.0.2.10", self.admin.token, token):
            if private:
                self.assertFalse(private in text, "private value in exposition")
        samples, types = {}, {}
        family = None
        for line in text.splitlines():
            if line.startswith("# TYPE "):
                _, _, family, kind = line.split()
                self.assertNotIn(family, types)
                self.assertRegex(family, r"^gatepine_[a-z0-9_]+$")
                self.assertIn(kind, ("histogram", "counter", "gauge"))
                if kind != "histogram":
                    self.assertEqual(kind, "counter" if family.endswith("_total") else "gauge")
                types[family] = kind
                continue
            key, number = line.split()
            name = key.partition("{")[0]
            self.assertIsNotNone(family)
            if types[family] == "histogram":
                self.assertIn(name, (family + "_bucket", family + "_sum", family + "_count"))
            else:
                self.assertEqual(name, family)
            self.assertTrue(key not in samples, "duplicate series")
            samples[key.removeprefix("gatepine_")] = float(number)
        return samples

    def compare(self, token=None):
        view = self.admin.call("/metrics")
        samples = self.scrape(token)
        self.assertEqual(samples["config_revision"], view["revision"])
        self.assertEqual(samples["ready"], view["ready"])
        self.assertEqual(samples["plugin_enabled"], int("plugins" in view))
        for prefix, data in (("connections", view["connections"]),
                             ("upstream_pool", view["upstreamPools"]),
                             ("plugin", view.get("plugins", {}))):
            for key, value in data.items():
                suffix = re.sub(r"([A-Z])", r"_\1", key).lower()
                if key in ("created", "evicted", "allowed", "denied", "busy", "unavailable",
                           "reportAcknowledged", "reportFailed", "reportRetries"):
                    suffix += "_total"
                self.assertEqual(samples[f"{prefix}_{suffix}"], value, key)
        limits = view["serviceLimits"][:256]
        nodes = view["health"][:1024]
        omitted = 0
        for row in limits:
            if row["service"] == "192.0.2.10":
                omitted += 1
                continue
            labels = '{service="%s"}' % row["service"]
            for name, key in (("max_in_flight", "maxInFlight"), ("in_flight", "inFlight"),
                              ("rejected_total", "rejected"), ("idle_timeouts_total", "idleTimeouts")):
                self.assertEqual(samples["service_" + name + labels], row[key])
            self.assertEqual(samples["service_response_idle_seconds" + labels], row["responseIdleMs"] / 1000)
        self.assertEqual(samples["service_limits_omitted"], len(view["serviceLimits"]) - len(limits) + omitted)
        self.assertEqual(sum(k.startswith("service_") and "{" in k for k in samples),
                         5 * (len(limits) - omitted))
        indices = {}
        for row in nodes:
            service = row["service"]
            if service == "192.0.2.10":
                continue
            index = indices.get(service, 0)
            indices[service] = index + 1
            labels = '{service="%s",node="%d"}' % (service, index)
            for name, key in (("healthy", "healthy"), ("drain", "drain"), ("in_flight", "inFlight")):
                self.assertEqual(samples["node_" + name + labels], row[key])
        self.assertEqual(samples["nodes_omitted"], len(view["health"]) - sum(indices.values()))
        self.assertEqual(sum(k.startswith("node_") for k in samples), 3 * sum(indices.values()))
        return samples

    def stream(self):
        client = self.stack.enter_context(contextlib.closing(
            http.client.HTTPConnection(LOCAL, self.ports["web"], timeout=TIMEOUT)))
        client.request("GET", "/events", headers={
            "Host": HOST, "X-Request-ID": "private-rid", "Connection": "close"})
        body = self.stack.enter_context(client.getresponse())
        self.assertEqual(body.status, 200)
        self.assertEqual(body.read(len(CHUNK)), CHUNK)
        return body

    def wait_connections(self, expected=0):
        deadline = time.monotonic() + 4
        while self.admin.call("/metrics")["connections"]["active"] != expected:
            self.assertLess(time.monotonic(), deadline, "business connection not released")
            time.sleep(0.01)

    def test_empty_scope_and_fixed_idle_capacity(self):
        self.start(GATEPINE_POOL_KEYS="7", GATEPINE_POOL_IDLE="6", GATEPINE_MAX_CONNECTIONS="12")
        fetch(self.ports["admin"], PATH, 401)
        for scope in ("config:read", "metrics:read"):
            token = self.admin.call("/tokens", {
                "name": scope.split(":")[0], "role": "viewer", "scopes": [scope]})["token"]
            if scope == "config:read":
                fetch(self.ports["admin"], PATH, 403, headers={"Authorization": "Bearer " + token})
                continue
            samples = self.compare(token)
            self.assertEqual(samples["config_revision"], 0)
            self.assertEqual(samples["connections_limit"], 12)
            self.assertEqual(samples["upstream_pool_capacity"], 7)
            self.assertEqual(samples["upstream_pool_idle_limit"], 6)
            self.assertEqual(samples["upstream_pool_reserve_capacity"], 0)
            self.assertEqual(samples["plugin_enabled"], 0)
            self.assertEqual([k for k in samples if k.startswith("plugin_")], ["plugin_enabled"])

    def test_live_admission_drain_reload_retirement_and_reuse(self):
        self.start()
        config = self.config()
        self.publish(config)
        body = self.stream()
        fetch(self.ports["web"], "/private-url?value=1", 503, headers={"Authorization": "Bearer " + self.secret})
        self.wait_connections(1)
        live = self.compare()
        self.assertEqual(live["service_in_flight" + SERVICE], 1)
        self.assertEqual(live["service_rejected_total" + SERVICE], 1)
        self.assertEqual(live["node_in_flight" + NODE], 1)
        self.assertGreater(live["upstream_pool_created_total"], 0)
        orders = config["services"][0]
        orders["maxInFlight"] = 2
        self.publish(config)
        self.assertEqual(self.compare()["service_rejected_total" + SERVICE], 1)
        orders["endpoints"][0]["drain"] = True
        self.publish(config)
        draining = self.compare()
        self.assertEqual(draining["node_drain" + NODE], 1)
        self.assertEqual(draining["node_in_flight" + NODE], 1)
        self.assertEqual(draining["service_max_in_flight" + SERVICE], 2)
        self.origin.release.set()
        self.assertEqual(body.read(), TAIL)
        self.wait_connections()
        self.assertEqual(self.compare()["node_in_flight" + NODE], 0)
        orders.update(maxInFlight=0, responseIdleMs=0)
        self.publish(config)
        self.assertNotIn("service_in_flight" + SERVICE, self.compare())
        orders["maxInFlight"] = 1
        self.publish(config)
        self.assertEqual(self.compare()["service_rejected_total" + SERVICE], 1)
        self.publish({})
        retired = self.compare()
        self.assertNotIn("node_healthy" + NODE, retired)
        self.assertEqual(retired["route_requests_total{route=\"stream\"}"], 2)
        self.publish(self.config())
        self.assertEqual(self.compare()["service_rejected_total" + SERVICE], 0)

    def test_body_idle_timeout_and_unhealthy_target(self):
        self.start()
        config = self.config()
        orders = config["services"][0]
        orders.update(maxInFlight=0, responseIdleMs=250)
        self.publish(config)
        self.stream()
        self.wait_connections()
        self.origin.release.set()
        idle = self.compare()
        self.assertEqual(idle["service_idle_timeouts_total" + SERVICE], 1)
        self.assertEqual(idle["node_healthy" + NODE], 1)
        reserved = self.stack.enter_context(socket.socket())
        reserved.bind((LOCAL, 0))
        orders["endpoints"][0]["port"] = reserved.getsockname()[1]
        self.publish(config)
        for _ in range(3):
            fetch(self.ports["web"], "/private-url", 502)
        self.wait_connections()
        unhealthy = self.compare()
        self.assertEqual(unhealthy["node_healthy" + NODE], 0)
        self.assertEqual(unhealthy["service_idle_timeouts_total" + SERVICE], 1)

    @unittest.skipUnless(os.name == "posix", "plugin directory needs Unix sockets")
    def test_plugin_totals_without_a_plugin_process(self):
        root = self.stack.enter_context(tempfile.TemporaryDirectory(prefix="gp-", dir="/tmp"))
        self.start(GATEPINE_PLUGIN_DIR=root)
        config = self.config()
        config["policies"] = [{"id": "login", "plugin": {"id": "hidden-plugin", "credential": "bearer"}}]
        config["routes"][0]["policyIds"] = ["login"]
        self.publish(config)
        fetch(self.ports["web"], "/private-url", 401)
        fetch(self.ports["web"], "/private-url", 503, headers={"Authorization": "Bearer " + self.secret})
        self.wait_connections()
        samples = self.compare()
        self.assertEqual(samples["plugin_denied_total"], 1)
        self.assertEqual(samples["plugin_unavailable_total"], 1)

    def test_exact_budgets_then_truncation_inside_a_service(self):
        self.start()
        services = [{"id": f"svc-{i:03d}", "protocol": "http", "maxInFlight": i + 1,
                     "endpoints": [{"host": LOCAL, "port": 9000 + j} for j in range(4)]}
                    for i in range(256)]
        self.publish({"services": services})
        exact = self.compare()
        self.assertEqual((exact["service_limits_omitted"], exact["nodes_omitted"]), (0, 0))
        services[0]["endpoints"].append({"host": LOCAL, "port": 9010})
        services.append({"id": "last", "protocol": "http", "responseIdleMs": 100,
                         "endpoints": [{"host": LOCAL, "port": 9020}]})
        self.publish({"services": services})
        bounded = self.compare()
        self.assertEqual((bounded["service_limits_omitted"], bounded["nodes_omitted"]), (1, 2))
        self.assertFalse(any("svc-255" in k and 'node="3"' in k for k in bounded))
        self.assertFalse(any("last" in k for k in bounded))
        services[0]["maxInFlight"] = 0
        self.publish({"services": services})
        sparse = self.compare()
        self.assertEqual((sparse["service_limits_omitted"], sparse["nodes_omitted"]), (0, 2))
        self.assertEqual(sparse['service_response_idle_seconds{service="last"}'], 0.1)

    def test_literal_address_ids_are_not_labels(self):
        self.start()
        config = self.config()
        config["routes"][0].update(id="192.0.2.10", serviceId="192.0.2.10")
        config["services"][0]["id"] = "192.0.2.10"
        self.publish(config)
        fetch(self.ports["web"], "/private-url")
        self.wait_connections()
        samples = self.compare()
        for key in ("routes_omitted", "nodes_omitted", "service_limits_omitted", "requests_total"):
            self.assertEqual(samples[key], 1)
