"""Isolated AI gateway integration tests with protocol fixtures on loopback."""
import contextlib
import http.client
import http.server
import json
import os
import sys
import tempfile
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (HOST, LOCAL, TIMEOUT, fetch, fixture_ports, gateway,
                           random_password, running_server)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
PROVIDERS = ("openai", "anthropic", "gemini")
API = "/ai/v1"
CHAT = API + "/chat/completions"
MESSAGES = [{"role": "system", "content": "be brief"},
            {"role": "user", "content": "private fixture prompt"}]
USAGE = {"prompt_tokens": 6, "completion_tokens": 2, "total_tokens": 8}
ANSWER = "星河"
# Keep this above the 64 KiB passive observation cap. AI responses already
# decoded for translation should still account for the reported usage.
VECTOR = [0.25] * 16384


def wire(value):
    return json.dumps(value, ensure_ascii=False).encode()


def event(value, kind=None):
    label = b"event: " + kind.encode() + b"\r\n" if kind else b""
    return label + b"data: " + wire(value) + b"\r\n\r\n"


def text_part(text):
    return {"type": "text", "text": text}


def candidate(text, final=True):
    answer = {"index": 0, "content": {"role": "model", "parts": [{"text": text}]}}
    reply = {"candidates": [answer]}
    if final:
        answer["finishReason"] = "STOP"
        reply["usageMetadata"] = {"promptTokenCount": 6, "candidatesTokenCount": 2,
                                  "totalTokenCount": 8}
    return reply


def message(model, stream=False):
    return {"id": "msg_1", "type": "message", "role": "assistant", "model": model,
            "content": [] if stream else [text_part(ANSWER)],
            "stop_reason": None if stream else "end_turn",
            "usage": {"input_tokens": 6, "output_tokens": 0 if stream else 2}}


def stream_parts(provider, model):
    """Return enough for the first visible delta, then the completion and usage."""
    if provider == "anthropic":
        def frame(kind, **extra):
            return event({"type": kind, **extra}, kind)

        def delta(text):
            return frame("content_block_delta", index=0,
                         delta={"type": "text_delta", "text": text})

        head = (frame("message_start", message=message(model, True))
                + frame("content_block_start", index=0, content_block=text_part(""))
                + delta(ANSWER[0]))
        tail = (delta(ANSWER[1]) + frame("content_block_stop", index=0)
                + frame("message_delta", delta={"stop_reason": "end_turn"},
                        usage={"output_tokens": 2}) + frame("message_stop"))
        return head, tail
    if provider == "gemini":
        return event(candidate(ANSWER[0], False)), event(candidate(ANSWER[1]))

    def chunk(text, finish=None):
        return event({"id": "chat_1", "model": model, "object": "chat.completion.chunk",
                      "choices": [{"index": 0, "delta": {"content": text},
                                   "finish_reason": finish}]})

    return (chunk(ANSWER[0]), chunk(ANSWER[1], "stop")
            + event({"id": "chat_1", "model": model, "object": "chat.completion.chunk",
                     "choices": [], "usage": USAGE}) + b"data: [DONE]\r\n\r\n")


class Provider(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.calls.append((self.path, self.headers, body))
        model = body.get("model", "")
        status = self.server.status.get(model, 200)
        if status != 200:
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Location", f"http://{LOCAL}:{self.server.server_port}/elsewhere")
            self.send_header("Set-Cookie", "session=fixture")
            self.finish_json({"error": "private provider error"})
            return

        if "/models/" in self.path:
            provider, reply = "gemini", candidate(ANSWER)
        elif self.path.endswith("/messages"):
            provider, reply = "anthropic", message(model)
        else:
            provider = "openai"
            if self.path.endswith("/embeddings"):
                reply = {"object": "list", "model": model,
                         "data": [{"index": 0, "object": "embedding", "embedding": VECTOR}],
                         "usage": {"prompt_tokens": 6, "total_tokens": 6}}
            else:
                reply = {"id": "chat_1", "object": "chat.completion", "model": model,
                         "choices": [{"index": 0, "finish_reason": "stop",
                                      "message": {"role": "assistant", "content": ANSWER}}],
                         "usage": USAGE}
        self.send_response(200)
        if body.get("stream") or ":streamGenerateContent" in self.path:
            self.send_header("Content-Type", "text/event-stream; charset=utf-8")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            try:
                self.send_events(*stream_parts(provider, model))
            except (BrokenPipeError, ConnectionResetError):
                self.close_connection = True
        else:
            self.send_header("Content-Type", "application/json")
            self.finish_json(reply)

    def finish_json(self, value):
        packet = wire(value)
        self.send_header("Content-Length", str(len(packet)))
        self.end_headers()
        self.wfile.write(packet)

    def send_events(self, head, tail):
        # Split both a UTF-8 scalar and a CRLF event boundary across HTTP chunks.
        boundary = head.index(ANSWER[0].encode()) + 1
        for part in (head[:boundary], head[boundary:-1], head[-1:]):
            self.wfile.write(b"%x\r\n" % len(part) + part + b"\r\n")
            self.wfile.flush()
        if not self.server.release.wait(TIMEOUT):
            self.close_connection = True
            return
        if not self.server.interrupt:
            self.wfile.write(b"%x\r\n" % len(tail) + tail + b"\r\n")
        self.wfile.write(b"0\r\n\r\n")


def target(provider):
    return {"id": provider, "alias": "chat-" + provider, "provider": provider,
            "routeId": "ai", "model": "private-" + provider, "serviceId": provider,
            "maxConcurrency": 1, "keyEnv": "GATEPINE_AI_TEST_" + provider.upper(),
            "basePath": "/compat/v1" if provider == "openai" else ""}


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class AiGateway(unittest.TestCase):
    def setUp(self):
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        self.origin = running_server(stack, http.server.ThreadingHTTPServer, Provider)
        self.origin.status = {}
        self.origin.calls = []
        self.origin.interrupt = False
        ports = fixture_ports()
        self.port = ports["web"]
        self.key = random_password()
        self.bearer = {"Authorization": "Bearer " + self.key}
        self.targets = [target(p) for p in PROVIDERS]
        self.services = [{"id": p, "protocol": "http",
                          "endpoints": [{"host": LOCAL, "port": self.origin.server_port}]}
                         for p in PROVIDERS]
        self.route = {"id": "ai", "listenerId": "web", "host": HOST,
                      "action": "ai", "pathPrefix": "/ai", "policyIds": ["consumer"]}
        self.policy = {"id": "consumer", "apiKeyEnv": "GATEPINE_KEY_CONSUMER"}
        self.config = {
            "listeners": [{"id": "web", "bind": LOCAL, "port": self.port, "protocol": "http"}],
            "policies": [self.policy], "services": self.services, "aiTargets": self.targets,
            "routes": [self.route, {"id": "manual", "listenerId": "web", "host": HOST,
                                    "pathPrefix": "/help", "action": "redirect", "redirect": "/"}],
        }
        self.keys = {self.policy["apiKeyEnv"]: self.key, "GATEPINE_KEY_LOCAL_AI": random_password()}
        env = {"GATEPINE_AI_MAX_INFLIGHT": "2"}
        for item in self.targets:
            key = item["keyEnv"]
            self.keys[key] = random_password()
            env[key + "_ORIGIN"] = f"http://{LOCAL}:{self.origin.server_port}"
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-ai-"))
        guest = stack.enter_context(gateway(BINARY, folder, ports["admin"], False,
                                            extra_env={**self.keys, **env}))
        self.admin = guest.session("local", random_password(), "admin", bootstrap=True)
        self.version = 0
        self.publish()

    def publish(self):
        change = {"baseRevision": self.version, "config": self.config,
                  "reason": "Local AI integration"}
        self.version = self.admin.call("/publish", change)["revision"]

    def models(self):
        _, data = fetch(self.port, API + "/models", headers={"X-API-Key": self.key})
        listing = json.loads(data)
        self.assertEqual(listing["object"], "list")
        return [m["id"] for m in listing["data"]]

    @contextlib.contextmanager
    def request(self, path, payload, expected=200, headers=None):
        fields = {"Host": HOST, "Content-Type": "application/json", **self.bearer,
                  "Cookie": "not-for-the-provider", "X-Trace": "local-only", **(headers or {})}
        conn = http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)
        with contextlib.closing(conn):
            body = payload if isinstance(payload, bytes) else wire(payload)
            conn.request("POST", path, body, fields)
            with conn.getresponse() as response:
                self.assertEqual(response.status, expected)
                yield response

    def chat(self, alias="chat-openai", expected=200):
        with self.request(CHAT, {"model": alias, "messages": MESSAGES, "max_tokens": 42},
                          expected) as response:
            self.assertIsNone(response.getheader("Location"))
            self.assertIsNone(response.getheader("Set-Cookie"))
            data = response.read()
            self.assertNotIn(b"private provider error", data)
            return json.loads(data) if expected == 200 else None

    def stats(self):
        return {r["id"]: r for r in self.admin.call("/metrics")["ai"]["targets"]}

    def check_usage(self, streams):
        for row in self.stats().values():
            self.assertEqual((row["requests"], row["errors"], row["usageSamples"]), (1, 0, 1))
            self.assertEqual((row["inputTokens"], row["outputTokens"], row["active"]), (6, 2, 0))
        llm = self.admin.call("/metrics")["llm"]
        self.assertEqual((llm["requests"], llm["usageSamples"], llm["streams"]), (3, 3, streams))
        self.assertEqual((llm["inputTokens"], llm["outputTokens"]), (18, 6))

    def test_protocol_translation_and_identity_isolation(self):
        self.assertNotIn("llm", self.admin.call("/metrics"))
        for t in self.targets:
            with self.subTest(provider=t["provider"]):
                reply = self.chat(t["alias"])
                self.assertEqual(reply["model"], t["alias"])
                self.assertEqual(reply["choices"][0]["message"]["content"], ANSWER)
                self.assertEqual(reply["usage"]["total_tokens"], 8)
                path, headers, body = self.origin.calls[-1]
                for field in ("Cookie", "X-Trace", "X-Forwarded-For", "X-Forwarded-Proto",
                              "X-Forwarded-Host", "X-Real-IP", "Forwarded"):
                    self.assertNotIn(field, headers)
                self.assertFalse(self.key in str(headers), "downstream key forwarded")
                credential = self.keys[t["keyEnv"]]
                if t["provider"] == "openai":
                    self.assertEqual(path, "/compat/v1/chat/completions")
                    self.assertEqual(body["model"], t["model"])
                    self.assertEqual(body["messages"], MESSAGES)
                    self.assertTrue(headers["Authorization"] == "Bearer " + credential)
                elif t["provider"] == "anthropic":
                    self.assertEqual(path, "/v1/messages")
                    self.assertEqual(body["model"], t["model"])
                    self.assertIn("be brief", str(body["system"]))
                    self.assertEqual(body["max_tokens"], 42)
                    self.assertTrue(headers["x-api-key"] == credential)
                    self.assertEqual(headers["anthropic-version"], "2023-06-01")
                else:
                    self.assertEqual(path, "/v1beta/models/private-gemini:generateContent")
                    self.assertIn("be brief", str(body["systemInstruction"]))
                    self.assertEqual(body["generationConfig"]["maxOutputTokens"], 42)
                    self.assertTrue(headers["x-goog-api-key"] == credential)
        self.check_usage(0)
        for path in ("/config", "/revisions/1", "/audit", "/metrics"):
            content = json.dumps(self.admin.call(path), ensure_ascii=False)
            self.assertNotIn(MESSAGES[1]["content"], content)
            self.assertNotIn(ANSWER, content)
            for value in self.keys.values():
                self.assertFalse(value in content, f"secret in {path}")

    def test_models_auth_acl_and_embeddings(self):
        self.assertCountEqual(self.models(), [t["alias"] for t in self.targets])
        for headers in ({}, {"X-API-Key": random_password()},
                        {**self.bearer, "X-API-Key": self.key}):
            fetch(self.port, API + "/models", 401, headers=headers)
        self.services[1]["denyIps"] = ["127.0.0.0/8"]
        self.publish()
        self.assertCountEqual(self.models(), ["chat-openai", "chat-gemini"])
        self.chat("chat-anthropic", 403)
        self.chat("missing", 404)
        for alias, expected in (("chat-gemini", 400), ("chat-openai", 200)):
            with self.request(API + "/embeddings", {"model": alias, "input": "hello"},
                              expected) as response:
                if expected == 200:
                    reply = json.load(response)
                    self.assertEqual(reply["model"], alias)
                    self.assertEqual(reply["data"][0]["embedding"], VECTOR)
        self.assertEqual(len(self.origin.calls), 1)
        self.assertEqual(self.origin.calls[0][0], "/compat/v1/embeddings")
        self.assertEqual(self.origin.calls[0][2]["model"], "private-openai")
        row = self.stats()["openai"]
        self.assertEqual((row["inputTokens"], row["outputTokens"], row["usageSamples"]), (6, 0, 1))
        self.policy["denyIps"] = [LOCAL]
        self.publish()
        fetch(self.port, API + "/models", 403, headers=self.bearer)

    def test_root_mount_isolated_catalog_and_local_keyless_provider(self):
        self.config["policies"].append({"id": "local", "apiKeyEnv": "GATEPINE_KEY_LOCAL_AI"})
        self.config["routes"].append({**self.route, "id": "local", "pathPrefix": "/",
                                      "policyIds": ["local"]})
        self.targets.append({**self.targets[0], "id": "local", "routeId": "local",
                             "keyEnv": "", "basePath": "/", "model": "local-model"})
        self.publish()
        auth = {"Authorization": "Bearer " + self.keys["GATEPINE_KEY_LOCAL_AI"]}
        fetch(self.port, "/v1/models", 401, headers=self.bearer)
        fetch(self.port, API + "/models", 401, headers=auth)
        _, raw = fetch(self.port, "/v1/models", headers=auth)
        self.assertEqual([m["id"] for m in json.loads(raw)["data"]], ["chat-openai"])
        payload = {"model": "chat-openai", "messages": MESSAGES}
        with self.request("/v1/chat/completions", payload, headers=auth) as response:
            self.assertEqual(json.load(response)["model"], "chat-openai")
        path, headers, sent = self.origin.calls[0]
        self.assertEqual((path, sent["model"]), ("/chat/completions", "local-model"))
        self.assertNotIn("Authorization", headers)
        self.assertNotIn("X-API-Key", headers)
        for path, route_id in (("/v1/chat/completions", "local"), (CHAT, "ai")):
            result = self.admin.call("/simulate", {"config": self.config, "listenerId": "web",
                                                   "host": HOST, "path": path, "method": "POST"})
            self.assertEqual(result["routeId"], route_id)
            self.assertEqual(result["path"], "/v1/chat/completions")

    @contextlib.contextmanager
    def stream(self, alias="chat-openai"):
        payload = {"model": alias, "messages": MESSAGES, "stream": True, "max_tokens": 42}
        self.origin.release.clear()
        try:
            with self.request(CHAT, payload) as response:
                self.assertEqual(response.headers.get_content_type(), "text/event-stream")
                yield response
        finally:
            self.origin.release.set()

    def deltas(self, response, alias):
        for line in response:
            if not line.startswith(b"data:"):
                continue
            data = line[5:].strip()
            if data == b"[DONE]":
                yield "[DONE]"
                continue
            chunk = json.loads(data)
            self.assertEqual(chunk["model"], alias)
            for choice in chunk["choices"]:
                content = choice["delta"].get("content")
                if content:
                    yield content

    def test_incremental_sse_for_all_protocols(self):
        for t in self.targets:
            alias = t["alias"]
            with self.subTest(alias=alias), self.stream(alias) as response:
                chunks = self.deltas(response, alias)
                self.assertEqual(next(chunks), ANSWER[0])
                self.assertEqual(self.stats()[t["id"]]["active"], 1)
                self.origin.release.set()
                self.assertEqual(list(chunks), [ANSWER[1], "[DONE]"])
        self.assertEqual(self.origin.calls[2][0],
                         "/v1beta/models/private-gemini:streamGenerateContent?alt=sse")
        self.check_usage(3)

    def test_live_stream_during_reconfiguration_and_rollback(self):
        with self.stream() as response:
            chunks = self.deltas(response, "chat-openai")
            self.assertEqual(next(chunks), ANSWER[0])
            self.chat(expected=429)
            self.assertEqual(self.stats()["openai"]["limited"], 1)
            self.config["routes"].remove(self.route)
            self.config["aiTargets"] = []
            self.publish()
            fetch(self.port, API + "/models", 404, headers=self.bearer)
            fetch(self.port, "/help", 307)
            self.assertNotIn("ai", self.admin.call("/metrics"))
            self.origin.release.set()
            self.assertEqual(list(chunks), [ANSWER[1], "[DONE]"])
        self.admin.call("/rollback", {"baseRevision": self.version, "revision": 1,
                                      "reason": "Restore the AI entrypoint"})
        self.assertEqual(len(self.models()), 3)
        self.chat()
        self.assertEqual(len(self.origin.calls), 2)

    def test_cancel_stream_releases_concurrency(self):
        payload = {"model": "chat-openai", "messages": MESSAGES, "stream": True}
        self.origin.release.clear()
        try:
            with self.request(CHAT, payload) as response:
                self.assertEqual(next(self.deltas(response, "chat-openai")), ANSWER[0])
            deadline = time.monotonic() + 3
            while self.stats()["openai"]["active"] and time.monotonic() < deadline:
                time.sleep(0.02)
            row = self.stats()["openai"]
            self.assertEqual((row["active"], row["errors"], row["usageSamples"]), (0, 1, 0))
        finally:
            self.origin.release.set()
        self.chat()

    def test_global_limit_leaves_ordinary_http_available(self):
        with self.stream() as first, self.stream("chat-anthropic") as second:
            self.assertEqual(next(self.deltas(first, "chat-openai")), ANSWER[0])
            self.assertEqual(next(self.deltas(second, "chat-anthropic")), ANSWER[0])
            self.chat("chat-gemini", 429)
            self.assertEqual(len(self.origin.calls), 2)
            fetch(self.port, "/help", 307)
            self.origin.release.set()
            first.read()
            second.read()
        self.chat("chat-gemini")

    def test_interrupted_stream_never_replays(self):
        self.targets[1].update(alias="chat-openai", priority=1)
        self.publish()
        self.origin.interrupt = True
        with self.stream() as response:
            self.assertEqual(next(self.deltas(response, "chat-openai")), ANSWER[0])
            self.origin.release.set()
            with self.assertRaises((http.client.IncompleteRead, ConnectionResetError)):
                response.read()
        self.assertEqual(len(self.origin.calls), 1)
        row = self.stats()["openai"]
        self.assertEqual((row["active"], row["errors"], row["usageSamples"]), (0, 1, 0))

    def test_priority_failover_cooldown_and_usage(self):
        for n, t in enumerate(self.targets):
            t.update(alias="unified", priority=n)
        self.publish()
        self.assertEqual(self.models(), ["unified"])
        self.origin.status = {"private-openai": 429, "private-anthropic": 503}
        self.assertEqual(self.chat("unified")["model"], "unified")
        self.assertEqual(self.chat("unified")["model"], "unified")
        self.assertEqual([path for path, _, _ in self.origin.calls], [
            "/compat/v1/chat/completions", "/v1/messages",
            "/v1beta/models/private-gemini:generateContent",
            "/v1beta/models/private-gemini:generateContent"])
        stats = self.stats()
        for backend in ("openai", "anthropic"):
            self.assertEqual(stats[backend]["requests"], 1)
            self.assertEqual(stats[backend]["errors"], 1)
            self.assertGreater(stats[backend]["cooldownSeconds"], 0)
            self.assertEqual(stats[backend]["usageSamples"], 0)
        self.assertEqual(stats["gemini"]["usageSamples"], 2)

    def test_non_replayable_errors_and_attempt_bound(self):
        self.config["aiTargets"] = [
            {**self.targets[0], "id": f"primary-{n}", "priority": n, "model": f"model-{n}"}
            for n in range(4)]
        self.publish()
        for status, downstream in [(302, 502), (400, 400), (500, 500)]:
            self.origin.status = {"model-0": status}
            self.chat(expected=downstream)
            self.assertEqual(len(self.origin.calls), 1)
            self.origin.calls.clear()
        self.origin.status = {f"model-{n}": 429 for n in range(3)}
        self.chat(expected=429)
        self.assertEqual([body["model"] for _, _, body in self.origin.calls],
                         ["model-0", "model-1", "model-2"])

    def test_quota_and_destination_binding_survive_publish(self):
        self.targets[0]["rpm"] = 1
        self.publish()
        self.chat()
        self.targets[0]["weight"] = 4
        self.route["note"] = "still the same target"
        self.publish()
        self.chat(expected=429)
        row = self.stats()["openai"]
        self.assertEqual((row["requests"], row["limited"]), (1, 1))
        # The original credential is scoped to the first local listener.
        self.services[1]["endpoints"][0]["port"] = self.port
        self.targets[2]["keyEnv"] = "GATEPINE_AI_MISSING"
        self.publish()
        self.chat("chat-anthropic", 503)
        self.chat("chat-gemini", 503)
        self.assertEqual(len(self.origin.calls), 1)

    def test_invalid_input_stays_local(self):
        fetch(self.port, API + "/models?query=1", 400, headers=self.bearer)
        fetch(self.port, CHAT, 405, headers=self.bearer)
        fetch(self.port, API + "/other", 404, headers=self.bearer)
        for body, status in ((b"{", 400), ({"messages": MESSAGES}, 400),
                             ({"model": "chat-openai", "messages": []}, 400),
                             (b'"' + b"x" * (2 * 1024 * 1024) + b'"', 413),
                             (b"[" + b"0," * 65536 + b"0]", 413)):
            with self.request(CHAT, body, status):
                pass
        with self.request(CHAT, {}, 415, {"Content-Type": "text/plain"}):
            pass
        self.assertEqual(len(self.origin.calls), 0)
        self.assertNotIn("llm", self.admin.call("/metrics"))

    def test_browser_preflight_and_lower_route_limit(self):
        origin = "https://console.example.org"
        self.policy.update(maxBodyBytes=512, corsOrigins=[origin],
                           corsHeaders=["Authorization", "Content-Type"])
        self.publish()
        headers = {"Origin": origin, "Access-Control-Request-Method": "POST",
                   "Access-Control-Request-Headers": "authorization, content-type"}
        reply, _ = fetch(self.port, CHAT, 204, "OPTIONS", headers=headers)
        self.assertEqual(reply["Access-Control-Allow-Origin"], origin)
        self.assertEqual(reply["Access-Control-Allow-Methods"], "POST")
        payload = {"model": "chat-openai", "messages": MESSAGES}
        with self.request(CHAT, {**payload, "padding": "x" * 512}, 413, {"Origin": origin}) as res:
            self.assertEqual(res.getheader("Access-Control-Allow-Origin"), origin)
        self.assertEqual(len(self.origin.calls), 0)
        with self.request(CHAT, payload, headers={"Origin": origin}) as res:
            self.assertEqual(res.getheader("Access-Control-Allow-Origin"), origin)
            self.assertEqual(json.load(res)["model"], "chat-openai")
        self.assertNotIn("Origin", self.origin.calls[0][1])

    def test_invalid_changes_do_not_replace_the_live_revision(self):
        for collection, field, value in (("routes", "policyIds", []),
                                         ("routes", "serviceId", "openai"),
                                         ("aiTargets", "routeId", "manual"),
                                         ("aiTargets", "serviceId", "missing"),
                                         ("aiTargets", "keyEnv", "GATEPINE_KEY_WRONG"),
                                         ("services", "preserveHost", True)):
            with self.subTest(field=field):
                config = self.admin.call("/config")["config"]
                config[collection][0][field] = value
                self.admin.call("/preview", {"baseRevision": self.version, "config": config},
                                expected=(422,))
        self.config["aiTargets"] = []
        self.admin.call("/publish", {"baseRevision": self.version, "config": self.config},
                        expected=(422,))
        self.assertEqual(self.admin.call("/config")["revision"], self.version)
        self.chat()
