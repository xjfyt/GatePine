"""Exercise opt-in Responses output formats against a gated loopback provider."""
import http.client
import json
import socket
import threading
import time
import unittest

if __package__:
    from . import test_ai_gateway as fixture
    from .test_ai_governance import ALIAS, RESPONSES, response_frame, response_object
else:
    import test_ai_gateway as fixture
    from test_ai_governance import ALIAS, RESPONSES, response_frame, response_object


OBJECT = {"type": "json_object"}
SCHEMA = {"type": "json_schema", "name": "city_v1", "strict": True,
          "description": "private-client-schema",
          "schema": {"type": "object", "properties": {"city": {"type": "string"}},
                     "required": ["city"], "additionalProperties": False}}
PROMPT = {"model": ALIAS, "input": "Return a JSON object. private-client-input"}
ANSWER = json.dumps({"city": fixture.ANSWER + "\n南"}, ensure_ascii=False)
# An incomplete JSON string ending in an escape must reach the client before
# the provider releases its next event. Only the client parses the full text.
FIRST = ANSWER[:ANSWER.index("\\") + 1]


def request(fmt, **fields):
    return {**PROMPT, "text": {"format": fmt}, **fields}


class Provider(fixture.Provider):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.calls.append((self.path, self.headers, body))
        status = self.server.status.get(body["model"], 200)
        self.send_response(status)
        if status != 200:
            self.send_header("Content-Type", "application/json")
            self.finish_json({"error": "private-upstream-error"})
            return
        reply = response_object(body["model"])
        reply["text"] = {"format": {"type": "private-upstream-format"}}
        reply["output"][0]["content"][0]["text"] = ANSWER
        mode = self.server.mode
        if mode == "truncated":
            reply["status"] = "incomplete"
            reply["incomplete_details"] = {"reason": "max_output_tokens"}
            reply["output"][0]["content"][0]["text"] = FIRST
        elif mode == "unsolicited":
            reply["output"] = [{"type": "function_call", "name": "private-tool",
                                "arguments": "{}", "call_id": "private-id"}]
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

        head = (b"\xef\xbb\xbf: comment\r\n\r\n"
                + response_frame("response.created", response=start)
                + delta(FIRST).replace(b", ", b",\r\ndata: ", 1))
        tail = delta(ANSWER[len(FIRST):]) + response_frame("response.completed", response=reply)
        try:
            if mode == "cancel":
                # Do not send another byte or finish the stream. Observe closure
                # from the gateway itself rather than timing out the provider.
                self.close_connection = True
                self.wfile.write(b"%x\r\n" % len(head) + head + b"\r\n")
                self.connection.settimeout(fixture.TIMEOUT)
                try:
                    if self.connection.recv(1) == b"":
                        self.server.cancelled.set()
                except ConnectionResetError:
                    self.server.cancelled.set()
                except socket.timeout:
                    pass
            else:
                # send_events splits UTF-8 and the CRLF boundary, then waits.
                self.send_events(head, tail)
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True


@unittest.skipUnless(fixture.BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class ResponsesFormat(unittest.TestCase):
    def setUp(self):
        self.gw = fixture.AiGateway()
        self.addCleanup(self.gw.doCleanups)
        self.gw.setUp()
        self.origin = self.gw.origin
        self.origin.RequestHandlerClass = Provider
        self.origin.mode = "normal"
        self.origin.release.set()
        self.origin.cancelled = threading.Event()
        self.addCleanup(self.origin.release.set)
        self.primary = self.gw.targets[0]
        self.primary["task"] = "responses"
        self.targets = self.gw.config["aiTargets"] = [self.primary]
        self.gw.route["requestId"] = True

    def deploy(self, *capabilities, **fields):
        self.primary.update(capabilities=list(capabilities), **fields)
        self.gw.publish()

    def add(self, name, *features):
        extra = {**self.primary, "id": name, "model": "private-" + name,
                 "priority": len(self.targets), "capabilities": list(features)}
        self.targets.append(extra)
        return extra

    def error(self, payload, code, status=400):
        with self.gw.request(RESPONSES, payload, status) as response:
            raw = response.read()
            self.assertNotIn(b"private-", raw)
            self.assertEqual(json.loads(raw)["error"]["code"], code)

    def result(self, payload):
        with self.gw.request(RESPONSES, payload) as response:
            self.assertEqual(response.getheader("Cache-Control"), "no-store")
            raw = response.read()
            self.assertNotIn(b"private-", raw)
            reply = json.loads(raw)
            self.assertEqual((reply["model"], reply["store"], reply["tools"]), (ALIAS, False, []))
            return reply

    @staticmethod
    def events(response):
        for line in response:
            if line.startswith(b"data:"):
                yield json.loads(line[5:])

    def test_undeclared_null_and_empty_declarations_never_opt_in(self):
        for declaration in ({}, {"capabilities": None}, {"capabilities": []}):
            with self.subTest(declaration=declaration):
                self.primary.update(declaration)
                self.gw.publish()
                for fmt in (OBJECT, SCHEMA):
                    self.error(request(fmt), "capability_unavailable")
                self.result(request({"type": "text"}))
                if declaration.get("capabilities") is None:
                    with self.gw.request(RESPONSES, {**PROMPT, "stream": True}) as response:
                        self.assertEqual(list(self.events(response))[-1]["type"], "response.completed")
                else:
                    self.error({**PROMPT, "stream": True}, "capability_unavailable")
        self.assertEqual(len(self.origin.calls), 5)
        self.assertEqual(self.gw.stats()["openai"]["windowRequests"], 5)

    def test_capabilities_must_intersect_on_one_deployment(self):
        self.add("schema", "jsonSchema")
        self.add("object", "jsonObject", "stream")
        self.gw.publish()
        self.error(request(SCHEMA, stream=True), "capability_unavailable")
        self.assertFalse(self.origin.calls)
        self.result(request(SCHEMA))
        self.result(request(OBJECT))
        self.assertEqual([body["model"] for _, _, body in self.origin.calls],
                         ["private-schema", "private-object"])
        self.add("full", "jsonSchema", "stream")
        self.gw.publish()
        with self.gw.request(RESPONSES, request(SCHEMA, stream=True)) as response:
            reply = list(self.events(response))[-1]["response"]
        self.assertEqual(reply["output"][0]["content"][0]["text"], ANSWER)
        self.assertEqual(self.origin.calls[-1][2]["model"], "private-full")
        metrics = self.gw.admin.call("/metrics")
        recent = metrics["ai"]["recent"][0]["events"]
        self.assertCountEqual([e["id"] for e in recent if e["reason"] == "capability"],
                              ["openai", "schema", "object"])
        self.assertEqual(recent[-1], {"id": "full", "reason": "provider_response", "status": 200})
        self.assertNotIn("private-client-", json.dumps(metrics))
        self.assertEqual({k: v["windowRequests"] for k, v in self.gw.stats().items()},
                         {"openai": 0, "schema": 1, "object": 1, "full": 1})

    def test_retry_only_eligible_target_and_keep_format(self):
        self.add("text", "stream")
        self.add("backup", "jsonSchema")
        self.deploy("jsonSchema")
        self.origin.status["private-openai"] = 429
        payload = request(SCHEMA)
        reply = self.result(payload)
        self.assertEqual(reply["output"][0]["content"][0]["text"], ANSWER)
        self.assertEqual(len(self.origin.calls), 2)
        for call, model in zip(self.origin.calls, ("private-openai", "private-backup")):
            path, headers, body = call
            self.assertEqual(path, "/compat/v1/responses")
            self.assertNotIn("Cookie", headers)
            self.assertEqual(body, {**payload, "model": model, "store": False})
        metrics = self.gw.admin.call("/metrics")
        self.assertEqual((metrics["llm"]["requests"], metrics["llm"]["usageSamples"]), (1, 1))
        rows = self.gw.stats()
        self.assertEqual((rows["openai"]["errors"], rows["text"]["requests"],
                          rows["backup"]["windowTokens"]), (1, 0, 6))

    def test_authentication_model_access_and_service_policy_precede_format(self):
        key = self.gw.policy.pop("apiKeyEnv")
        caller = {"id": "tester", "keyEnvs": [key], "models": ["another-alias"]}
        self.gw.policy["consumers"] = [caller]
        self.deploy("jsonObject")
        malformed = request({"type": "private-unsupported"})
        with self.gw.request(RESPONSES, malformed, 401, {"Authorization": "Bearer invalid"}):
            pass
        self.error(malformed, "model_forbidden", 403)
        caller["models"] = [ALIAS]
        self.gw.services[0]["denyIps"] = [fixture.LOCAL]
        self.gw.publish()
        self.error(malformed, "model_unavailable", 403)
        self.assertFalse(self.origin.calls)
        self.assertEqual(self.gw.stats()["openai"]["windowRequests"], 0)

    def test_invalid_formats_are_free_even_when_target_is_busy(self):
        self.deploy("stream", "jsonSchema")
        self.origin.release.clear()
        with self.gw.request(RESPONSES, request(SCHEMA, stream=True)) as response:
            events = self.events(response)
            next(events)
            self.assertEqual(next(events)["delta"], FIRST)
            bad = [None, {}, {"type": "private-unsupported"}, {**OBJECT, "strict": False},
                   {**SCHEMA, "name": ""}, {**SCHEMA, "name": "a" * 65},
                   {**SCHEMA, "name": "a b"}, {**SCHEMA, "schema": {}},
                   {**SCHEMA, "schema": []}, {**SCHEMA, "strict": 1},
                   {**SCHEMA, "description": 1}, {**SCHEMA, "extra": True}]
            for i, fmt in enumerate(bad):
                with self.subTest(invalid=i):
                    self.error(request(fmt), "unsupported_request")
            for fields in ({"text": {}}, {"text": {"format": OBJECT, "extra": True}},
                           {"response_format": OBJECT}, {"tools": [{"type": "mcp"}]},
                           {"tools": [{"type": "web_search"}]}):
                self.error({**PROMPT, **fields}, "unsupported_request")
            self.error(request(OBJECT), "capability_unavailable")
            row = self.gw.stats()["openai"]
            self.assertEqual((row["active"], row["windowRequests"], row["limited"]), (1, 1, 0))
            self.error(request(SCHEMA), "target_unavailable", 429)
            self.origin.release.set()
            self.assertEqual(list(events)[-1]["type"], "response.completed")
        self.assertEqual(len(self.origin.calls), 1)

    def test_format_byte_limit_uses_compact_json_and_preserves_explicit_false(self):
        self.deploy("jsonSchema", rpm=1)
        fmt = {**SCHEMA, "name": "a_" * 32, "strict": False, "description": "松"}
        remaining = 65536 - len(json.dumps(fmt, ensure_ascii=False, separators=(",", ":")).encode())
        fmt["description"] += "x" * remaining
        self.error(request({**fmt, "description": fmt["description"] + "x"}), "unsupported_request")
        self.result(request(fmt))
        self.assertEqual(len(self.origin.calls), 1)
        self.assertEqual(self.origin.calls[0][2]["text"]["format"], fmt)
        self.assertEqual(self.gw.stats()["openai"]["windowRequests"], 1)

    def test_split_utf8_and_unfinished_escape_survive_capability_withdrawal(self):
        self.deploy("jsonSchema", "stream")
        payload = request(SCHEMA, stream=True)
        self.origin.release.clear()
        with self.gw.request(RESPONSES, payload) as response:
            self.assertEqual(response.headers.get_content_type(), "text/event-stream")
            events = self.events(response)
            start, first = next(events), next(events)
            self.assertEqual(first["delta"], FIRST)
            self.deploy("stream")
            self.error(payload, "capability_unavailable")
            row = self.gw.stats()["openai"]
            self.assertEqual((row["active"], row["windowTokens"]), (1, 0))
            self.origin.release.set()
            second, end = list(events)
        self.assertEqual(first["delta"] + second["delta"], ANSWER)
        self.assertEqual(end["type"], "response.completed")
        self.assertEqual(start["response"]["id"], end["response"]["id"])
        self.assertNotIn("private-", json.dumps([start, first, second, end]))
        self.assertEqual(end["response"]["usage"]["total_tokens"], 6)
        self.assertEqual(len(self.origin.calls), 1)
        self.assertEqual(self.origin.calls[0][2]["text"], payload["text"])
        row = self.gw.stats()["openai"]
        self.assertEqual((row["windowTokens"], row["usageSamples"], row["active"]), (6, 1, 0))

    def test_cancellation_closes_upstream_and_releases_admission_without_usage(self):
        caller = {"id": "tester", "keyEnvs": [self.gw.policy.pop("apiKeyEnv")],
                  "maxConcurrency": 1, "tpm": 6}
        self.gw.policy["consumers"] = [caller]
        self.gw.services[0]["maxInFlight"] = 1
        self.deploy("jsonObject", "stream")
        self.origin.mode = "cancel"

        def occupied():
            metrics = self.gw.admin.call("/metrics")
            return (metrics["serviceLimits"][0]["inFlight"], metrics["consumers"][0]["active"],
                    metrics["llm"]["activeStreams"], metrics["ai"]["targets"][0]["active"])

        with self.gw.request(RESPONSES, request(OBJECT, stream=True)) as response:
            events = self.events(response)
            next(events)
            self.assertEqual(next(events)["delta"], FIRST)
            self.assertEqual(occupied(), (1, 1, 1, 1))
        self.assertTrue(self.origin.cancelled.wait(fixture.TIMEOUT), "upstream remained open")
        deadline = time.monotonic() + 3
        while any(occupied()) and time.monotonic() < deadline:
            time.sleep(.02)
        self.assertEqual(occupied(), (0, 0, 0, 0))
        row = self.gw.stats()["openai"]
        self.assertEqual((row["active"], row["cancelled"], row["windowTokens"],
                          row["usageSamples"]), (0, 1, 0, 0))
        self.origin.mode = "normal"
        self.result(request(OBJECT))
        self.assertEqual(len(self.origin.calls), 2)
        self.assertEqual(self.gw.stats()["openai"]["windowTokens"], 6)
        self.assertEqual(self.gw.admin.call("/metrics")["consumers"][0]["windowTokens"], 6)

    def test_unrequested_tool_in_terminal_breaks_stream_without_replay_or_usage(self):
        self.add("backup", "jsonSchema", "stream")
        self.deploy("jsonSchema", "stream")
        self.origin.mode = "unsolicited"
        self.origin.release.clear()
        with self.gw.request(RESPONSES, request(SCHEMA, stream=True)) as response:
            events = self.events(response)
            next(events)
            self.assertEqual(next(events)["delta"], FIRST)
            self.origin.release.set()
            with self.assertRaises((http.client.IncompleteRead, ConnectionResetError)):
                response.read()
        self.assertEqual(len(self.origin.calls), 1)
        rows = self.gw.stats()
        self.assertEqual((rows["openai"]["errors"], rows["openai"]["windowTokens"],
                          rows["openai"]["usageSamples"], rows["backup"]["requests"]), (1, 0, 0, 0))

    def test_truncation_is_not_repaired_and_unsolicited_tool_is_never_replayed(self):
        self.add("backup", "jsonSchema")
        self.deploy("jsonSchema")
        self.origin.mode = "truncated"
        reply = self.result(request(SCHEMA))
        self.assertEqual(reply["status"], "incomplete")
        self.assertEqual(reply["incomplete_details"]["reason"], "max_output_tokens")
        self.assertEqual(reply["output"][0]["content"][0]["text"], FIRST)
        self.origin.mode = "unsolicited"
        self.error(request(SCHEMA), "invalid_provider_response", 502)
        self.assertEqual(len(self.origin.calls), 2)
        rows = self.gw.stats()
        self.assertEqual((rows["openai"]["usageSamples"], rows["openai"]["windowTokens"],
                          rows["openai"]["errors"], rows["backup"]["requests"]), (1, 6, 1, 0))


if __name__ == "__main__":
    unittest.main()
