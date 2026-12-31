"""Loopback verification of business credentials, shared quotas and model grants."""
import contextlib
import copy
import http.client
import http.server
import json
import tempfile
import threading
import time
import unittest
from concurrent.futures import ThreadPoolExecutor

if __package__:
    from . import test_ai_gateway as fixture
else:
    import test_ai_gateway as fixture

from scripts.smoke import (HOST, LOCAL, TIMEOUT, fetch, fixture_ports, gateway,
                           random_password, running_server)

CATALOG = fixture.API + "/models"
A, A_NEXT, B = ("GATEPINE_KEY_" + name for name in ("ALICE", "ALICE_NEXT", "BOB"))
OTHER = "GATEPINE_KEY_OTHER"
SAME_VALUE = "GATEPINE_KEY_DUPLICATE"


class Origin(fixture.Provider):
    def do_GET(self):
        self.server.calls.append((self.path, self.headers, None))
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.finish_json({"ok": True})


@unittest.skipUnless(fixture.BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class Consumers(unittest.TestCase):
    def setUp(self):
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        self.origin = running_server(stack, http.server.ThreadingHTTPServer, Origin)
        self.origin.status = {}
        self.origin.calls = []
        self.targets = [fixture.target(p) for p in ("openai", "anthropic")]
        self.secrets = {ref: random_password() for ref in (A, A_NEXT, B, OTHER)}
        self.secrets[SAME_VALUE] = self.secrets[A]
        env = {}
        for t in self.targets:
            self.secrets[t["keyEnv"]] = random_password()
            env[t["keyEnv"] + "_ORIGIN"] = f"http://{LOCAL}:{self.origin.server_port}"
        ports = fixture_ports()
        self.port = ports["web"]
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-consumers-"))
        self.guest = stack.enter_context(gateway(
            fixture.BINARY, folder, ports["admin"], False, extra_env={**env, **self.secrets}))
        self.admin = self.guest.session("local", random_password(), "admin", bootstrap=True)
        self.alice = {"id": "alice", "note": "业务甲", "keyEnvs": [A],
                      "models": ["chat-openai"], "rpm": 0}
        self.bob = {"id": "bob", "keyEnvs": [B]}
        self.policy = {"id": "shared", "consumers": [self.alice, self.bob]}
        base = {"listenerId": "web", "host": HOST, "policyIds": ["shared"]}
        self.config = {
            "listeners": [{"id": "web", "bind": LOCAL, "port": self.port, "protocol": "http"}],
            "policies": [self.policy], "aiTargets": self.targets,
            "services": [{"id": t["serviceId"], "protocol": "http",
                          "endpoints": [{"host": LOCAL, "port": self.origin.server_port}]}
                         for t in self.targets],
            "routes": [{**base, "id": "ai", "action": "ai", "pathPrefix": "/ai"},
                       {**base, "id": "web-api", "action": "proxy", "pathPrefix": "/api",
                        "serviceId": "openai"}],
        }
        self.version = 0

    def publish(self):
        change = {"baseRevision": self.version, "config": self.config,
                  "reason": "Loopback business access test"}
        self.version = self.admin.call("/publish", change)["revision"]

    def headers(self, key, bearer=False):
        if bearer:
            return {"Authorization": "Bearer " + self.secrets[key]}
        return {"X-API-Key": self.secrets[key]}

    def get(self, key, path="/api", expected=200, bearer=False):
        return fetch(self.port, path, expected, headers=self.headers(key, bearer))

    def aliases(self, key):
        _, body = self.get(key, CATALOG, bearer=True)
        return [model["id"] for model in json.loads(body)["data"]]

    def invoke(self, key, alias, expected=200, path=fixture.CHAT):
        body = {"model": alias, "messages": fixture.MESSAGES, "max_tokens": 32}
        if path != fixture.CHAT:
            body = {"model": alias, "input": "loopback"}
        headers = {"Host": HOST, "Content-Type": "application/json",
                   **self.headers(key, bearer=True)}
        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)) as c:
            c.request("POST", path, json.dumps(body), headers)
            with c.getresponse() as response:
                self.assertEqual(response.status, expected)
                raw = response.read()
        self.check_private(raw.decode())
        return json.loads(raw) if raw else None

    def check_private(self, text):
        for value in self.secrets.values():
            self.assertFalse(value in text, "gateway exposed a credential")

    def counts(self, consumer="alice", policy="shared"):
        rows = self.admin.call("/metrics")["consumers"]
        matches = [r for r in rows if (r["policy"], r["consumer"]) == (policy, consumer)]
        self.assertEqual(len(matches), 1)
        return tuple(matches[0][field] for field in ("rpm", "windowRequests", "requests", "rejected"))

    def test_policy_preflight_and_business_key_consumption(self):
        self.alice["rpm"] = 1
        self.policy["corsOrigins"] = ["https://portal.test"]
        self.publish()
        fetch(self.port, "/api", 204, "OPTIONS", headers={
            "Origin": "https://portal.test", "Access-Control-Request-Method": "GET",
            "Access-Control-Request-Headers": "X-API-Key", **self.headers(A),
        })
        fetch(self.port, "/api", 401)
        self.get(A, expected=401, bearer=True)
        fetch(self.port, CATALOG, 401, headers={**self.headers(A), **self.headers(A, bearer=True)})
        self.assertEqual(self.counts(), (1, 0, 0, 0))
        self.assertFalse(self.origin.calls)
        fetch(self.port, "/api", headers={**self.headers(A), "Authorization": "Basic upstream"})
        self.assertEqual(len(self.origin.calls), 1)
        _, headers, _ = self.origin.calls[0]
        self.assertNotIn("X-API-Key", headers)
        self.assertEqual(headers["Authorization"], "Basic upstream")
        self.check_private(str(headers))
        reply, _ = self.get(A, CATALOG, 429)
        self.assertTrue(1 <= int(reply["Retry-After"]) <= 60)
        self.assertEqual(self.counts(), (1, 1, 1, 1))

    def test_stream_is_one_concurrent_call_across_rotation_and_cancellation(self):
        self.alice.update(maxConcurrency=1, tpm=100)
        self.publish()
        self.origin.release = threading.Event()
        self.origin.interrupt = False
        self.addCleanup(self.origin.release.set)
        headers = {"Host": HOST, "Content-Type": "application/json", **self.headers(A, bearer=True)}
        payload = {"model": "chat-openai", "messages": fixture.MESSAGES,
                   "max_tokens": 32, "stream": True}
        def usage():
            return next(r for r in self.admin.call("/metrics")["consumers"]
                        if r["policy"] == "shared" and r["consumer"] == "alice")
        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)) as c:
            c.request("POST", fixture.CHAT, json.dumps(payload), headers)
            with c.getresponse() as response:
                self.assertEqual(response.status, 200)
                self.assertTrue(response.readline().startswith(b"data:"))
                self.assertEqual(usage()["active"], 1)
                self.alice.update(keyEnvs=[A_NEXT])
                self.publish()
                self.get(A, expected=401)
                retry, _ = self.get(A_NEXT, expected=429)
                self.assertEqual(retry["Retry-After"], "1")
                self.get(B)
                self.assertEqual(usage()["concurrencyRejected"], 1)
        until = time.monotonic() + 3
        while usage()["active"] and time.monotonic() < until:
            time.sleep(.02)
        self.assertEqual(usage()["active"], 0)
        self.assertEqual(usage()["windowTokens"], 0)
        self.origin.release.set()
        self.invoke(A_NEXT, "chat-openai")
        self.assertEqual(usage()["windowTokens"], 8)

    def test_known_tokens_throttle_only_the_matching_identity_and_ai_routes(self):
        self.alice.update(tpm=8)
        self.publish()
        self.invoke(A, "chat-openai")
        self.invoke(A, "chat-openai", expected=429)
        self.get(A)
        self.invoke(B, "chat-openai")
        self.assertEqual(len(self.origin.calls), 3)
        self.assertEqual(self.counts(), (0, 2, 2, 1))
        self.alice.update(tpm=16)
        self.publish()
        self.invoke(A, "chat-openai")
        self.invoke(A, "chat-openai", expected=429)
        rows = self.admin.call("/metrics")["consumers"]
        self.assertEqual([(r["consumer"],r["windowTokens"],r["tokenRejected"]) for r in rows],
                         [("alice",16,2), ("bob",8,0)])

    def test_rotation_preserves_window_and_isolates_other_consumers(self):
        self.alice["rpm"] = 3
        self.publish()
        self.get(A)
        self.alice.update(keyEnvs=[A, A_NEXT], note="轮换中")
        self.publish()
        self.get(A_NEXT, CATALOG)
        self.alice["keyEnvs"] = [A_NEXT]
        self.publish()
        self.get(A, expected=401)
        self.invoke(A_NEXT, "chat-openai")
        self.get(A_NEXT, expected=429)
        self.get(A_NEXT, CATALOG, 429, bearer=True)
        self.invoke(B, "chat-openai")
        self.assertEqual(self.counts(), (3, 3, 3, 2))
        self.assertEqual(self.counts("bob"), (0, 1, 1, 0))
        self.assertEqual(len(self.origin.calls), 3)

    def test_keepalive_rechecks_grants_across_reorder_and_rollback(self):
        self.alice["rpm"] = 3
        self.publish()
        conn = http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)
        self.addCleanup(conn.close)

        def catalog(key, expected=200):
            conn.request("GET", CATALOG, headers={"Host": HOST, **self.headers(key)})
            with conn.getresponse() as response:
                self.assertEqual(response.status, expected)
                data = response.read()
                if expected == 200:
                    return [m["id"] for m in json.loads(data)["data"]]

        self.assertEqual(catalog(A), ["chat-openai"])
        socket = conn.sock
        self.assertIsNotNone(socket)
        self.alice.update(keyEnvs=[A_NEXT], models=["chat-anthropic"])
        self.policy["consumers"].reverse()
        self.publish()
        catalog(A, 401)
        self.assertEqual(catalog(A_NEXT), ["chat-anthropic"])
        self.admin.call("/rollback", {"baseRevision": self.version, "revision": 1,
                                      "reason": "Roll back model grants"})
        catalog(A_NEXT, 401)
        self.assertEqual(catalog(A), ["chat-openai"])
        catalog(A, 429)
        self.assertIs(conn.sock, socket)
        self.assertEqual(self.counts(), (3, 3, 3, 1))
        self.assertEqual(self.counts("bob"), (0, 0, 0, 0))

    def test_catalog_and_inference_apply_same_grants_and_service_acl(self):
        self.publish()
        self.assertEqual(self.aliases(A), ["chat-openai"])
        self.assertCountEqual(self.aliases(B), ["chat-openai", "chat-anthropic"])
        for suffix in ("/chat/completions", "/embeddings", "/responses"):
            response = self.invoke(A, "chat-anthropic", 403, fixture.API + suffix)
            self.assertEqual(response["error"]["code"], "model_forbidden")
        self.assertFalse(self.origin.calls)
        self.invoke(B, "chat-anthropic")
        self.config["services"][0]["denyIps"] = [LOCAL]
        self.publish()
        self.assertEqual(self.aliases(A), [])
        self.assertEqual(self.aliases(B), ["chat-anthropic"])
        self.invoke(A, "chat-openai", 403)
        self.assertEqual(len(self.origin.calls), 1)

    def test_backoff_charges_one_call_and_two_provider_attempts(self):
        self.alice["rpm"] = 1
        self.targets[1].update(alias="chat-openai", priority=1)
        self.origin.status["private-openai"] = 429
        self.publish()
        reply = self.invoke(A, "chat-openai")
        self.assertEqual(reply["model"], "chat-openai")
        self.assertEqual([p for p, _, _ in self.origin.calls],
                         ["/compat/v1/chat/completions", "/v1/messages"])
        for _, headers, _ in self.origin.calls:
            self.assertFalse(self.secrets[A] in str(headers), "client key reached provider")
        self.assertEqual(self.counts(), (1, 1, 1, 0))
        targets = self.admin.call("/metrics")["ai"]["targets"]
        self.assertEqual({t["id"]: t["requests"] for t in targets}, {"openai": 1, "anthropic": 1})
        self.get(A, expected=429)
        self.assertEqual(len(self.origin.calls), 2)

    def test_same_name_in_two_policies_does_not_share_grants_or_quota(self):
        self.alice["rpm"] = 1
        self.config["policies"].append({"id": "other", "consumers": [
            {"id": "alice", "keyEnvs": [OTHER], "rpm": 1}]})
        self.config["routes"][1]["policyIds"] = ["other"]
        self.publish()
        self.get(A, expected=401)
        self.get(OTHER, CATALOG, 401)
        self.get(A, CATALOG)
        self.get(A, CATALOG, 429)
        self.get(OTHER)
        self.assertEqual(self.counts(), (1, 1, 1, 1))
        self.assertEqual(self.counts(policy="other"), (1, 1, 1, 0))

    def test_concurrent_requests_respect_one_shared_counter(self):
        self.alice.update(rpm=3, keyEnvs=[A, A_NEXT])
        self.publish()

        def attempt(i):
            headers = {"Host": HOST, **self.headers(A if i % 2 else A_NEXT)}
            conn = http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)
            with contextlib.closing(conn):
                conn.request("GET", CATALOG, headers=headers)
                with conn.getresponse() as response:
                    response.read()
                    return response.status

        with ThreadPoolExecutor(max_workers=6) as workers:
            statuses = list(workers.map(attempt, range(12)))
        self.assertCountEqual(statuses, [200] * 3 + [429] * 9)
        self.assertEqual(self.counts(), (3, 3, 3, 9))

    def test_missing_and_ambiguous_bindings_do_not_pick_an_identity(self):
        self.bob["keyEnvs"].append(SAME_VALUE)
        self.publish()
        self.get(A, expected=503)
        self.get(B)
        self.assertEqual(self.counts(), (0, 0, 0, 0))
        self.assertEqual(self.counts("bob"), (0, 1, 1, 0))
        self.policy["consumers"] = [{"id": "pending", "keyEnvs": ["GATEPINE_KEY_PENDING"]}]
        self.publish()
        self.get(B, expected=503)
        self.assertEqual(len(self.origin.calls), 1)

    def test_read_only_management_never_exposes_key_values(self):
        self.publish()
        self.invoke(A, "chat-openai")
        password = random_password()
        self.admin.call("/users/reader", {"role": "viewer", "password": password}, method="PUT")
        reader = self.guest.session("reader", password, "viewer")
        for path in ("/config", "/revisions/1", "/metrics", "/audit"):
            self.check_private(json.dumps(reader.call(path)))
        self.assertEqual(reader.call("/config")["config"]["policies"][0]["consumers"][0]["keyEnvs"],
                         [A])

    def test_invalid_policy_combinations_do_not_change_active_rules(self):
        self.publish()
        for changes in ({"keyEnvs": []}, {"keyEnvs": [B]}, {"id": "bob"},
                        {"models": [""]}, {"rpm": 1_000_001}, {"note": "one\ntwo"}):
            config = copy.deepcopy(self.config)
            config["policies"][0]["consumers"][0].update(changes)
            with self.subTest(changes=changes):
                self.admin.call("/preview", {"baseRevision": self.version, "config": config},
                                expected=(422,))
        for auth in ({"apiKeyEnv": OTHER}, {"consumers": [{"id": "extra", "keyEnvs": [OTHER]}]}):
            config = copy.deepcopy(self.config)
            config["policies"].append({"id": "extra", **auth})
            config["routes"][0]["policyIds"].append("extra")
            self.admin.call("/preview", {"baseRevision": self.version, "config": config},
                            expected=(422,))
        self.assertEqual(self.admin.call("/config")["revision"], self.version)
        self.assertEqual(self.aliases(A), ["chat-openai"])
