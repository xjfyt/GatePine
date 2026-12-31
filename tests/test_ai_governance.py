"""Loopback tests for task dispatch, token accounting and stateless Responses."""
import http.client
import json
import unittest

if __package__:
    from . import test_ai_gateway as fixture
else:
    import test_ai_gateway as fixture

RESPONSES = fixture.API + "/responses"
EMBEDDINGS = fixture.API + "/embeddings"
ALIAS = "chat-openai"
REQUEST = {"model": ALIAS, "input": "local-only text"}


def response_frame(kind, **fields):
    return fixture.event({"type": kind, **fields}, kind)


def response_object(model):
    return {
        "object": "response", "status": "completed", "model": model,
        "id": "private-response", "metadata": {"internal": "private-metadata"},
        "output": [{"type": "message", "id": "private-item", "role": "assistant",
                    "content": [{"type": "output_text", "text": fixture.ANSWER}]}],
        "usage": {"input_tokens": 4, "output_tokens": 2, "total_tokens": 6},
    }


class Provider(fixture.Provider):
    def send_response(self, code, message=None):
        super().send_response(code, message)
        if code in (429, 503):
            for value in self.server.retry_after.get(code, ()):
                self.send_header("Retry-After", value)

    def do_POST(self):
        if not self.path.endswith("/responses"):
            return super().do_POST()
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.calls.append((self.path, self.headers, body))
        reply = response_object(body["model"])
        if self.server.omit_usage:
            del reply["usage"]
        self.send_response(200)
        if not body.get("stream"):
            self.send_header("Content-Type", "application/json")
            self.finish_json(reply)
            return
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        start = {**reply, "status": "in_progress", "output": [], "usage": None}

        def delta(value):
            return response_frame("response.output_text.delta", delta=value,
                                  item_id="private-item", output_index=0, content_index=0)

        head = response_frame("response.created", response=start) + delta(fixture.ANSWER[0])
        tail = delta(fixture.ANSWER[1]) + response_frame("response.completed", response=reply)
        try:
            # Reuse the fixture's pause between chunks and split UTF-8 scalar.
            self.send_events(head, tail)
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True


@unittest.skipUnless(fixture.BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class AiGovernance(unittest.TestCase):
    def setUp(self):
        # Compose the original fixture instead of inheriting its test methods.
        self.gw = fixture.AiGateway()
        self.addCleanup(self.gw.doCleanups)
        self.gw.setUp()
        self.origin = self.gw.origin
        self.origin.retry_after = {}
        self.origin.omit_usage = False
        self.origin.RequestHandlerClass = Provider
        self.primary = self.gw.targets[0]

    def enable_responses(self, **options):
        self.primary.update(task="responses", **options)
        self.gw.publish()

    def test_task_validation_and_legacy_defaults(self):
        gw = self.gw
        for index, updates in [
                (0, {"task": "unknown"}), (1, {"task": "embeddings"}),
                (2, {"task": "responses"}), (0, {"tpm": 1_000_000_001})]:
            with self.subTest(index=index, updates=updates):
                config = gw.admin.call("/config")["config"]
                config["aiTargets"][index].update(updates)
                gw.admin.call("/preview", {"baseRevision": gw.version, "config": config},
                              expected=(422,))
        self.primary.update(task="", tpm=1_000_000_000)
        gw.publish()
        with gw.request(RESPONSES, REQUEST, 400) as response:
            self.assertEqual(json.load(response)["error"]["code"], "model_unavailable")
        gw.chat()
        with gw.request(EMBEDDINGS, REQUEST) as response:
            self.assertEqual(json.load(response)["model"], ALIAS)
        row = gw.stats()["openai"]
        self.assertEqual((row["windowRequests"], row["windowTokens"]), (2, 14))
        self.assertEqual(len(self.origin.calls), 2)

    def test_task_filter_precedes_priority_and_charging(self):
        gw = self.gw
        self.primary.update(task="chat")
        with_tasks = [{**self.primary, "id": task, "model": "private-" + task,
                       "task": task, "priority": priority}
                      for priority, task in enumerate(("embeddings", "responses"), 1)]
        gw.config["aiTargets"] = [self.primary, *with_tasks]
        gw.publish()
        self.assertEqual(gw.models(), [ALIAS])
        gw.chat()
        for path in (EMBEDDINGS, RESPONSES):
            with gw.request(path, REQUEST) as response:
                self.assertEqual(json.load(response)["model"], ALIAS)
        self.assertEqual([(path, body["model"]) for path, _, body in self.origin.calls], [
            ("/compat/v1/chat/completions", "private-openai"),
            ("/compat/v1/embeddings", "private-embeddings"),
            ("/compat/v1/responses", "private-responses")])
        rows = gw.stats()
        self.assertEqual({k: row["windowRequests"] for k, row in rows.items()},
                         {"openai": 1, "embeddings": 1, "responses": 1})
        gw.config["aiTargets"] = with_tasks
        gw.publish()
        gw.chat(expected=400)
        self.assertEqual(len(self.origin.calls), 3)

    def test_incompatible_chat_conversion_advances_without_spending_quota(self):
        gw = self.gw
        self.primary.update(task="chat", priority=1)
        gw.targets[1].update(task="chat", alias=ALIAS, rpm=1)
        gw.publish()
        # The Anthropic adapter cannot represent this OpenAI parameter.
        payload = {"model": ALIAS, "messages": fixture.MESSAGES, "frequency_penalty": 0.5}
        with gw.request(fixture.CHAT, payload) as response:
            self.assertEqual(json.load(response)["model"], ALIAS)
        self.assertEqual(gw.stats()["anthropic"]["windowRequests"], 0)
        gw.chat()
        self.assertEqual([p for p, _, _ in self.origin.calls],
                         ["/compat/v1/chat/completions", "/v1/messages"])
        self.assertEqual(gw.stats()["anthropic"]["quotaLimited"], 0)

    def test_tpm_observes_completed_usage_and_survives_publish(self):
        gw = self.gw
        gw.chat()  # Limits disabled. Enabling a quota still counts the current window.
        self.primary.update(tpm=8, weight=10)
        gw.targets[1].update(alias=ALIAS, priority=1, tpm=1)
        gw.publish()
        gw.chat()  # Primary depleted; standby can cross the soft token limit once.
        gw.chat(expected=429)
        self.assertEqual([p for p, _, _ in self.origin.calls],
                         ["/compat/v1/chat/completions", "/v1/messages"])
        rows = gw.stats()
        for name, limited in [("openai", 2), ("anthropic", 1)]:
            row = rows[name]
            self.assertEqual((row["windowRequests"], row["windowTokens"]), (1, 8))
            self.assertEqual((row["quotaLimited"], row["limited"]), (limited, limited))
            self.assertTrue(0 < row["windowRemainingSeconds"] <= 60)
        self.primary["tpm"] = 0
        gw.publish()
        gw.chat()
        self.assertEqual(gw.stats()["openai"]["windowTokens"], 16)

    def test_retry_after_seconds_clamp_and_ambiguous_fallback(self):
        gw = self.gw
        for rank, target in enumerate(gw.targets):
            target.update(alias="pool", priority=rank)
        gw.publish()
        self.origin.retry_after = {429: ("90",), 503: ("900",)}
        self.origin.status = {"private-openai": 429, "private-anthropic": 503}
        gw.chat("pool")
        gw.chat("pool")
        rows = gw.stats()
        for name, seconds in [("openai", 90), ("anthropic", 300)]:
            row = rows[name]
            self.assertTrue(seconds - 5 <= row["cooldownSeconds"] <= seconds)
            self.assertEqual((row["requests"], row["quotaLimited"]), (1, 0))
        self.assertEqual(rows["gemini"]["requests"], 2)
        self.primary.update(model="replacement", alias=ALIAS)
        gw.publish()
        self.origin.status = {"replacement": 429}
        self.origin.retry_after = {429: ("120", "180")}
        gw.chat(expected=429)
        self.assertTrue(0 < gw.stats()["openai"]["cooldownSeconds"] <= 10)

    def test_responses_rejections_are_local_and_free(self):
        self.enable_responses(rpm=1)
        for options in ({"tools": [{"type": "mcp"}]}, {"background": True},
                        {"previous_response_id": "a"}, {"store": True},
                        {"conversation": "other"}, {"input": []},
                        {"input": [{"role": "user", "content": [{"type": "input_file"}]}]},
                        {"max_output_tokens": 0}):
            with self.subTest(options=options), self.gw.request(RESPONSES, {**REQUEST, **options}, 400):
                pass
        fixture.fetch(self.gw.port, RESPONSES, 405, headers=self.gw.bearer)
        with self.gw.request(RESPONSES, REQUEST, 401, {"Authorization": "Bearer invalid"}):
            pass
        self.assertFalse(self.origin.calls)
        self.assertEqual(self.gw.stats()["openai"]["windowRequests"], 0)
        with self.gw.request(RESPONSES, REQUEST) as response:
            response.read()
        with self.gw.request(RESPONSES, REQUEST, 429) as response:
            self.assertEqual(json.load(response)["error"]["code"], "target_unavailable")
        self.assertEqual(self.gw.stats()["openai"]["quotaLimited"], 1)
        self.assertEqual(len(self.origin.calls), 1)

    def test_responses_json_projects_identity_and_accounts_once(self):
        self.enable_responses(tpm=6)
        payload = {**REQUEST, "input": [{"role": "user", "content": [
            {"type": "input_text", "text": "private fixture prompt"}]}],
            "instructions": "be brief", "max_output_tokens": 42}
        with self.gw.request(RESPONSES, payload) as response:
            self.assertEqual(response.getheader("Cache-Control"), "no-store")
            raw = response.read()
            self.assertNotIn(b"private-", raw)
            reply = json.loads(raw)
        self.assertEqual((reply["object"], reply["model"], reply["store"]),
                         ("response", ALIAS, False))
        self.assertEqual(reply["output"][0]["content"][0]["text"], fixture.ANSWER)
        self.assertEqual(reply["usage"]["total_tokens"], 6)
        path, headers, body = self.origin.calls[0]
        self.assertEqual(path, "/compat/v1/responses")
        self.assertEqual(body, {**payload, "model": "private-openai", "store": False})
        self.assertNotIn("Cookie", headers)
        self.assertNotIn("X-Trace", headers)
        self.assertTrue(headers["Authorization"] == "Bearer " + self.gw.keys[self.primary["keyEnv"]])
        with self.gw.request(RESPONSES, REQUEST, 429):
            pass
        row = self.gw.stats()["openai"]
        self.assertEqual((row["usageSamples"], row["windowTokens"], row["quotaLimited"]), (1, 6, 1))
        self.assertEqual(len(self.origin.calls), 1)

    def test_responses_missing_usage_does_not_estimate_tokens(self):
        self.enable_responses(tpm=1)
        self.origin.omit_usage = True
        with self.gw.request(RESPONSES, REQUEST) as response:
            self.assertIsNone(json.load(response)["usage"])
        row = self.gw.stats()["openai"]
        self.assertEqual((row["windowRequests"], row["usageSamples"], row["windowTokens"]),
                         (1, 0, 0))
        self.origin.omit_usage = False
        with self.gw.request(RESPONSES, REQUEST) as response:
            self.assertEqual(json.load(response)["usage"]["total_tokens"], 6)
        self.assertEqual(self.gw.stats()["openai"]["windowTokens"], 6)

    @staticmethod
    def frames(response):
        for line in response:
            if line.startswith(b"data:"):
                yield json.loads(line[5:])

    def test_responses_split_stream_survives_reload_and_charges_once(self):
        self.enable_responses(tpm=6)
        self.origin.release.clear()
        try:
            with self.gw.request(RESPONSES, {**REQUEST, "stream": True}) as response:
                self.assertEqual(response.headers.get_content_type(), "text/event-stream")
                frames = self.frames(response)
                start, first = next(frames), next(frames)
                self.assertEqual(start["type"], "response.created")
                self.assertEqual(first["delta"], fixture.ANSWER[0])
                self.primary.update(priority=2)
                self.gw.publish()
                row = self.gw.stats()["openai"]
                self.assertEqual((row["active"], row["windowRequests"], row["windowTokens"]),
                                 (1, 1, 0))
                self.origin.release.set()
                last, end = list(frames)
        finally:
            self.origin.release.set()
        self.assertEqual(last["delta"], fixture.ANSWER[1])
        self.assertEqual(end["type"], "response.completed")
        self.assertNotIn("private-", json.dumps([start, first, last, end]))
        reply = end["response"]
        self.assertEqual(reply["model"], ALIAS)
        self.assertEqual(reply["id"], start["response"]["id"])
        self.assertEqual(first["item_id"], reply["output"][0]["id"])
        self.assertEqual([x["sequence_number"] for x in (start, first, last, end)], list(range(4)))
        row = self.gw.stats()["openai"]
        self.assertEqual((row["windowTokens"], row["usageSamples"], row["active"]), (6, 1, 0))
        with self.gw.request(RESPONSES, REQUEST, 429):
            pass

    def test_responses_missing_terminal_does_not_replay_or_charge(self):
        self.gw.targets.append({**self.primary, "task": "responses", "id": "spare", "priority": 1})
        self.enable_responses()
        self.origin.interrupt = True
        self.origin.release.clear()
        try:
            with self.gw.request(RESPONSES, {**REQUEST, "stream": True}) as response:
                frames = self.frames(response)
                next(frames)
                self.assertEqual(next(frames)["delta"], fixture.ANSWER[0])
                self.origin.release.set()
                with self.assertRaises((http.client.IncompleteRead, ConnectionResetError)):
                    response.read()
        finally:
            self.origin.release.set()
        self.assertEqual(len(self.origin.calls), 1)
        row = self.gw.stats()["openai"]
        self.assertEqual((row["errors"], row["windowTokens"], row["active"]), (1, 0, 0))
