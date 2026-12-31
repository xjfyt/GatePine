"""Loopback checks for Responses function proposals and stateless result submission."""
import http.client
import json
import socket
import threading
import time
import unittest

if __package__:
    from . import test_ai_gateway as fixture
    from .test_ai_governance import ALIAS, RESPONSES, response_object
else:
    import test_ai_gateway as fixture
    from test_ai_governance import ALIAS, RESPONSES, response_object


TOOL = {"type": "function", "name": "city_find", "description": "private-description",
        "parameters": {"type": "object", "properties": {"city": {"type": "string"}},
                       "required": ["city"], "additionalProperties": False}, "strict": True}
OTHER = {"type": "function", "name": "forecast", "parameters": {}}
CHOICE = {"type": "function", "name": TOOL["name"]}
PROMPT = {"model": ALIAS, "input": "private-input"}
REQUEST = {**PROMPT, "tools": [TOOL, OTHER]}
STREAM = {**REQUEST, "stream": True}
HEAD = '{"city":"星\\'
ARGS = HEAD + 'n河"}'
RESULT = "private-result"
ARG_LIMIT = 64 * 1024


def pair(item, output=RESULT):
    return [item, {"type": "function_call_output", "call_id": item["call_id"], "output": output}]


def proposal(arguments=ARGS):
    # Keep the item index nonzero. Provider handles and reasoning data are private.
    reply = response_object("private-model")
    reply["tools"] = [{"type": "function", "name": "private-function"}]
    reply["tool_choice"] = "private-choice"
    reply["output"] = [
        {"type": "reasoning", "id": "private-thought", "summary": ["private-summary"],
         "encrypted_content": "private-encrypted"},
        {"type": "function_call", "name": TOOL["name"], "arguments": arguments,
         "id": "private-item", "call_id": "private-call", "status": "completed",
         "metadata": {"source": "private-metadata"}},
    ]
    return reply


def records(reply):
    """A response with an incomplete escape at the first nonempty delta."""
    start = {**reply, "status": "in_progress", "output": [], "usage": None}
    item = reply["output"][1]
    arguments = item["arguments"]
    ref = {"output_index": 1, "item_id": item["id"]}
    return [
        {"type": "response.created", "response": start},
        {"type": "response.output_item.added", "output_index": 1,
         "item": {**item, "status": "in_progress", "arguments": ""}},
        {"type": "response.function_call_arguments.delta", **ref, "delta": ""},
        {"type": "response.function_call_arguments.delta", **ref, "delta": HEAD},
        {"type": "response.function_call_arguments.delta", **ref, "delta": arguments[len(HEAD):]},
        {"type": "response.function_call_arguments.done", **ref, "arguments": arguments},
        {"type": "response.output_item.done", "output_index": 1, "item": dict(item)},
        {"type": "response." + reply["status"], "response": reply},
    ]


def encoded(rows):
    return b"".join(fixture.event({**row, "extra": "private-event"}, row["type"]) for row in rows)


class Provider(fixture.Provider):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.calls.append((self.path, self.headers, body))
        status = self.server.status.get(body["model"], 200)
        self.send_response(status)
        if status != 200 or not body.get("stream"):
            self.send_header("Content-Type", "application/json")
            self.finish_json(self.server.reply if status == 200 else {"error": "private-error"})
            return

        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        head, tail = self.server.stream
        try:
            # Split the BOM, CRLF, multiline data, UTF-8 and escape sequences into
            # one-byte HTTP chunks, then put all remaining events in one chunk.
            head = b"\xef\xbb\xbf: start\r\n\r\n" + head.replace(b", ", b",\r\ndata: ", 1)
            self.wfile.write(b"".join(b"1\r\n%c\r\n" % byte for byte in head))
            if tail is None:
                self.close_connection = True
                self.connection.settimeout(fixture.TIMEOUT)
                try:
                    if not self.connection.recv(1):
                        self.server.cancelled.set()
                except ConnectionResetError:
                    self.server.cancelled.set()
                except socket.timeout:
                    pass
                return
            if not self.server.release.wait(fixture.TIMEOUT):
                self.close_connection = True
                return
            if tail:
                self.wfile.write(b"%x\r\n" % len(tail) + tail + b"\r\n")
            self.wfile.write(b"0\r\n\r\n")
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True


@unittest.skipUnless(fixture.BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class ResponsesTools(unittest.TestCase):
    def setUp(self):
        self.gw = fixture.AiGateway()
        self.addCleanup(self.gw.doCleanups)
        self.gw.setUp()
        self.origin = self.gw.origin
        self.origin.RequestHandlerClass = Provider
        self.origin.release.set()
        self.addCleanup(self.origin.release.set)
        self.origin.cancelled = threading.Event()
        self.origin.reply = proposal()
        self.primary = self.gw.targets[0]
        self.primary["task"] = "responses"
        self.targets = self.gw.config["aiTargets"] = [self.primary]
        self.gw.route["requestId"] = True

    def deploy(self, *capabilities):
        self.primary["capabilities"] = list(capabilities)
        self.gw.publish()

    def add(self, name, *capabilities):
        self.targets.append({**self.primary, "id": name, "model": "private-" + name,
                             "priority": len(self.targets), "capabilities": list(capabilities)})

    def error(self, payload, code="unsupported_request", status=400):
        with self.gw.request(RESPONSES, payload, status) as response:
            raw = response.read()
            self.assertNotIn(b"private-", raw)
            self.assertEqual(json.loads(raw)["error"]["code"], code)

    def result(self, payload):
        with self.gw.request(RESPONSES, payload) as response:
            self.assertEqual(response.getheader("Cache-Control"), "no-store")
            raw = response.read()
            self.assertNotIn(b"private-", raw)
            return json.loads(raw)

    def frames(self, response):
        self.assertEqual(response.headers.get_content_type(), "text/event-stream")
        sequence = 0
        for event in response:
            data = response.readline()
            self.assertTrue(event.startswith(b"event:"))
            self.assertTrue(data.startswith(b"data:"))
            self.assertNotIn(b"private-", data)
            row = json.loads(data[5:])
            self.assertEqual(event[6:].strip(), row["type"].encode())
            self.assertIn(response.readline(), (b"\n", b"\r\n"))
            self.assertEqual(row["sequence_number"], sequence)
            sequence += 1
            yield row

    def check_summary(self, reply, choice):
        self.assertEqual((reply["model"], reply["store"], reply["metadata"]), (ALIAS, False, {}))
        self.assertEqual(reply["tools"], [CHOICE, {"type": "function", "name": OTHER["name"]}])
        self.assertEqual(reply["tool_choice"], choice)
        self.assertIs(reply["parallel_tool_calls"], False)

    def check_call(self, reply, args=ARGS, status="completed"):
        self.assertRegex(reply["id"], r"^resp_[0-9a-f]{32}$")
        self.assertEqual(reply["status"], status)
        self.assertEqual(reply["usage"]["total_tokens"], 6)
        reasoning, item = reply["output"]
        self.assertEqual(reasoning["summary"], [])
        suffix = reply["id"][5:] + "_1"
        self.assertEqual(item, {"type": "function_call", "name": TOOL["name"], "arguments": args,
                                "id": "fc_" + suffix, "call_id": "call_" + suffix,
                                "status": status})
        return item

    def test_call_and_result_round_trip_with_fresh_upstream_handles(self):
        self.deploy("tools")
        reply = self.result(REQUEST)
        self.check_summary(reply, "auto")
        item = self.check_call(reply)
        self.origin.reply = response_object("private-model")
        follow = {**REQUEST, "tool_choice": "none", "parallel_tool_calls": False,
                  "input": [{"role": "user", "content": PROMPT["input"]}, *pair(item)]}
        answer = self.result(follow)
        self.check_summary(answer, "none")
        self.assertNotEqual(reply["id"], answer["id"])
        self.assertEqual(answer["output"][0]["content"][0]["text"], fixture.ANSWER)
        first, second = self.origin.calls
        for path, headers, body in (first, second):
            self.assertEqual(path, "/compat/v1/responses")
            self.assertNotIn("Cookie", headers)
            self.assertNotIn("X-Trace", headers)
            self.assertEqual(body["tools"], REQUEST["tools"])
            self.assertIs(body["store"], False)
            self.assertIs(body["parallel_tool_calls"], False)
        self.assertEqual(first[2]["tool_choice"], "auto")
        self.assertEqual(second[2]["tool_choice"], "none")
        prompt, upstream, result = second[2]["input"]
        self.assertEqual(prompt, follow["input"][0])
        self.assertNotEqual(item["call_id"], upstream["call_id"])
        expected = {"type": "function_call", "name": TOOL["name"],
                    "arguments": ARGS, "call_id": upstream["call_id"]}
        self.assertEqual([upstream, result], pair(expected))
        metrics = self.gw.admin.call("/metrics")
        metrics_text = json.dumps(metrics, ensure_ascii=False)
        for sentinel in (RESULT, TOOL["description"], PROMPT["input"], "private-call",
                         item["call_id"], upstream["call_id"], "星"):
            self.assertNotIn(sentinel, metrics_text)
        row = self.gw.stats()["openai"]
        self.assertEqual((row["requests"], row["usageSamples"], row["windowTokens"]), (2, 2, 12))

    def test_tool_declarations_and_choice_rejections_are_local(self):
        self.deploy("tools")
        invalid = [[], None, [TOOL, TOOL], [{"type": "function", "function": TOOL}],
                   [{"type": "mcp"}], [{"type": "web_search"}],
                   [{**TOOL, "name": f"fn{i}"} for i in range(17)]]
        invalid += [[{**TOOL, **fields}] for fields in (
            {"name": ""}, {"name": "bad name"}, {"name": "x" * 65},
            {"parameters": []}, {"description": False}, {"strict": 1}, {"extra": 1})]
        for i, tools in enumerate(invalid):
            with self.subTest(definition=i):
                self.error({**PROMPT, "tools": tools})
        for choice in ("invalid", None, {**CHOICE, "name": "missing"}, {**CHOICE, "extra": 1}):
            self.error({**REQUEST, "tool_choice": choice})
        self.error({**PROMPT, "tool_choice": "none"})
        self.error({**PROMPT, "parallel_tool_calls": False})
        self.error({**REQUEST, "parallel_tool_calls": True})
        self.assertFalse(self.origin.calls)
        self.assertEqual(self.gw.stats()["openai"]["windowRequests"], 0)
        names = [TOOL["name"], "a_" * 32, *(f"fn{i}" for i in range(14))]
        many = [{**TOOL, "name": name} for name in names]
        result = self.result({**REQUEST, "tools": many})
        self.assertEqual([tool["name"] for tool in result["tools"]], names)

    def test_history_pairs_are_adjacent_unique_and_scoped_to_declared_functions(self):
        self.deploy("tools")
        item = self.check_call(self.result(REQUEST))
        call, result = pair(item)
        broken = [[call], [result], [result, call], [call, result] * 2,
                  [call, {"role": "user", "content": "x"}, result],
                  [call, {**result, "call_id": "unrelated"}],
                  [call, {**result, "output": []}], [call, {**result, "extra": "x"}]]
        broken += [[{**call, **fields}, result] for fields in (
            {"name": "missing"}, {"arguments": {}}, {"arguments": "[]"}, {"arguments": "{"},
            {"status": "incomplete"}, {"id": call["id"] + "0"}, {"extra": 1})]
        external = {k: v for k, v in call.items() if k not in ("id", "status")}
        prefix = "call_" + "a" * 32 + "_"
        for handle in ("private-call", prefix + "01", prefix + "4294967296"):
            broken.append(pair({**external, "call_id": handle}))
        for i, items in enumerate(broken):
            with self.subTest(case=i):
                self.error({**REQUEST, "input": items})
        self.error({**PROMPT, "input": [call, result]})
        history = [entry for i in range(17)
                   for entry in pair({**external, "call_id": f"call_{i + 1:032x}_0"})]
        self.error({**REQUEST, "input": history})
        self.result({**REQUEST, "input": history[:-2]})
        sent = self.origin.calls[-1][2]["input"]
        handles = [row["call_id"] for row in sent]
        self.assertEqual(handles[::2], handles[1::2])
        self.assertEqual(len(set(handles)), 16)
        self.assertTrue(set(handles).isdisjoint(entry["call_id"] for entry in history))
        self.assertEqual(len(self.origin.calls), 2)

    def test_limits_count_compact_definitions_and_decoded_utf8(self):
        self.deploy("tools", "stream")
        definition = {**TOOL, "description": "松", "strict": False}
        size = len(json.dumps(definition, ensure_ascii=False, separators=(",", ":")).encode())
        definition["description"] += "x" * (ARG_LIMIT - size)
        large = {**definition, "description": definition["description"] + "x"}
        self.error({**PROMPT, "tools": [large]})
        args = ARGS[:-2] + "x" * (ARG_LIMIT - len(ARGS.encode())) + ARGS[-2:]
        self.origin.reply = proposal(args)
        item = self.check_call(self.result({**PROMPT, "tools": [definition]}), args)
        self.assertEqual(self.origin.calls[0][2]["tools"], [definition])
        output = "松" + "x" * (2 * ARG_LIMIT - 3)
        self.error({**REQUEST, "input": pair(item, output + "x")})
        for invalid in (args + " ", '{"list":[' + "0," * 16383 + "0]}"):
            self.error({**REQUEST, "input": pair({**item, "arguments": invalid})})
        rows = records(self.origin.reply)
        self.origin.stream = encoded(rows[:4]), encoded(rows[4:])
        with self.gw.request(RESPONSES, {**STREAM, "input": pair(item, output)}) as response:
            events = list(self.frames(response))
        self.check_call(events[-1]["response"], args)
        self.assertEqual(self.origin.calls[-1][2]["input"][1]["output"], output)
        self.assertEqual(len(self.origin.calls), 2)

    def test_only_a_complete_capability_match_can_receive_the_combined_request(self):
        original = {"type": "function_call", "name": TOOL["name"], "arguments": ARGS,
                    "call_id": "call_" + "a" * 32 + "_1"}
        payload = {**STREAM, "text": {"format": {"type": "json_object"}},
                   "input": [{"role": "user", "content": "Return JSON."}, *pair(original)]}
        for fields in ({}, {"capabilities": None}, {"capabilities": []}):
            self.primary.update(fields)
            self.gw.publish()
            self.error(REQUEST, "capability_unavailable")
        self.add("partial", "stream", "tools")
        self.add("format", "jsonObject", "stream")
        self.deploy("tools", "jsonObject")
        self.error(payload, "capability_unavailable")
        self.assertFalse(self.origin.calls)
        self.add("full", "tools", "jsonObject", "stream")
        self.add("backup", "tools", "jsonObject", "stream")
        self.gw.publish()
        self.origin.status["private-full"] = 429
        rows = records(self.origin.reply)
        self.origin.stream = encoded(rows[:4]), encoded(rows[4:])
        with self.gw.request(RESPONSES, payload) as response:
            self.check_call(list(self.frames(response))[-1]["response"])
        self.assertEqual([body["model"] for _, _, body in self.origin.calls],
                         ["private-full", "private-backup"])
        # A real retry must correlate each pair within a single attempt while
        # ensuring neither the first provider nor the caller supplies the ID.
        seen = {original["call_id"]}
        for _, _, body in self.origin.calls:
            self.assertEqual((body["tools"], body["text"]), (payload["tools"], payload["text"]))
            _, call, result = body["input"]
            self.assertEqual(result["call_id"], call["call_id"])
            self.assertNotIn(call["call_id"], seen)
            seen.add(call["call_id"])
        self.assertEqual({k: v["windowRequests"] for k, v in self.gw.stats().items()},
                         {"openai": 0, "partial": 0, "format": 0, "full": 1, "backup": 1})

    def test_split_argument_stream_keeps_local_ids_and_survives_withdrawal(self):
        self.deploy("tools", "stream")
        reference = self.result({**REQUEST, "tool_choice": CHOICE})
        self.check_summary(reference, CHOICE)
        rows = records(self.origin.reply)
        self.origin.stream = encoded(rows[:4]), encoded(rows[4:] + rows[-1:])
        self.origin.release.clear()
        payload = {**STREAM, "tool_choice": CHOICE}
        with self.gw.request(RESPONSES, payload) as response:
            events = self.frames(response)
            start, added, empty, partial = [next(events) for _ in range(4)]
            self.check_summary(start["response"], CHOICE)
            self.assertEqual((empty["delta"], partial["delta"]), ("", HEAD))
            self.deploy("stream")
            self.error(payload, "capability_unavailable")
            row = self.gw.stats()["openai"]
            self.assertEqual((row["active"], row["windowTokens"]), (1, 6))
            self.origin.release.set()
            remaining, done, finished, end = list(events)
        answer = end["response"]
        received = [start, added, empty, partial, remaining, done, finished, end]
        self.assertEqual([r["type"] for r in received], [r["type"] for r in rows])
        self.assertEqual((added["output_index"], finished["output_index"]), (1, 1))
        self.check_summary(answer, CHOICE)
        item = self.check_call(answer)
        self.assertEqual(start["response"]["id"], answer["id"])
        self.assertNotEqual(reference["id"], answer["id"])
        self.assertEqual(reference["usage"], answer["usage"])
        self.assertEqual(added["item"], {**item, "status": "in_progress", "arguments": ""})
        self.assertEqual(finished["item"], item)
        self.assertEqual(partial["delta"] + remaining["delta"], ARGS)
        self.assertEqual((done["name"], done["arguments"]), (TOOL["name"], ARGS))
        for row in (empty, partial, remaining, done):
            self.assertEqual((row["output_index"], row["item_id"]), (1, item["id"]))
        self.assertEqual(len(self.origin.calls), 2)
        llm = self.gw.admin.call("/metrics")["llm"]
        self.assertEqual((llm["firstContentSamples"], llm["usageSamples"]), (1, 2))
        self.assertEqual(self.gw.stats()["openai"]["windowTokens"], 12)

    def test_required_allows_explicit_refusal_or_incomplete_but_not_plain_success(self):
        self.deploy("tools", "stream")
        payload = {**REQUEST, "tool_choice": "required"}
        reply = self.origin.reply = response_object("private-model")
        self.error(payload, "invalid_provider_response", 502)
        reply["output"][0]["content"] = [{"type": "refusal", "refusal": "declined"}]
        self.assertEqual(self.result(payload)["output"][0]["content"][0]["refusal"], "declined")
        reply = self.origin.reply = proposal(HEAD)
        reply.update(status="incomplete", incomplete_details={"reason": "max_output_tokens"})
        reply["output"][1]["status"] = "incomplete"
        self.check_call(self.result(payload), HEAD, "incomplete")
        rows = records(reply)
        self.origin.stream = encoded(rows[:4]), encoded(rows[-1:])
        with self.gw.request(RESPONSES, {**payload, "stream": True}) as response:
            last = list(self.frames(response))[-1]
        self.assertEqual(last["type"], "response.incomplete")
        item = self.check_call(last["response"], HEAD, "incomplete")
        self.error({**REQUEST, "input": pair(item)})
        self.assertEqual(self.gw.stats()["openai"]["usageSamples"], 3)

    def test_invalid_json_outputs_never_replay_or_charge(self):
        self.add("backup", "tools")
        self.deploy("tools")
        self.error(PROMPT, "invalid_provider_response", 502)
        self.error({**REQUEST, "tool_choice": "none"}, "invalid_provider_response", 502)
        self.error({**REQUEST, "tool_choice": {"type": "function", "name": OTHER["name"]}},
                   "invalid_provider_response", 502)
        self.origin.reply["output"].append(self.origin.reply["output"][1])
        self.error(REQUEST, "invalid_provider_response", 502)
        for fields in ({"arguments": "[]"}, {"arguments": "{}" + " " * (ARG_LIMIT - 1)},
                       {"name": "undeclared"}, {"id": "x" * 129}):
            reply = self.origin.reply = proposal()
            reply["output"][1].update(fields)
            self.error(REQUEST, "invalid_provider_response", 502)
        rows = self.gw.stats()
        self.assertEqual((len(self.origin.calls), rows["openai"]["errors"]), (8, 8))
        self.assertEqual((rows["openai"]["usageSamples"], rows["backup"]["requests"]), (0, 0))

    def test_invalid_tail_aborts_without_terminal_replay_or_usage(self):
        self.add("backup", "tools", "stream")
        self.deploy("tools", "stream")
        rows = records(self.origin.reply)
        rest, done, item, end = rows[4:]
        drift = ARGS.replace("星", "松")
        failures = {
            "eof": [],
            "wrong_item": [{**rest, "item_id": "other"}, done, item, end],
            "oversized_argument": [{**rest, "delta": "x" * ARG_LIMIT}, done, item, end],
            "skipped_done": [rest, item, end],
            "duplicate_done": [rest, done, done, item, end],
            "changed_done": [rest, {**done, "arguments": drift}, item, end],
            "changed_terminal": [rest, done, item, {**end, "response": proposal(drift)}],
            "oversized_terminal": [rest, done, item, {**end, "provider": "x" * (256 * 1024)}],
        }
        for mode, tail in failures.items():
            self.origin.stream = encoded(rows[:4]), encoded(tail)
            self.origin.release.clear()
            with self.subTest(mode=mode), self.gw.request(RESPONSES, STREAM) as response:
                events = self.frames(response)
                self.assertEqual([next(events) for _ in range(4)][-1]["delta"], HEAD)
                self.origin.release.set()
                with self.assertRaises((http.client.IncompleteRead, ConnectionResetError)) as ctx:
                    response.read()
                partial = getattr(ctx.exception, "partial", b"")
                self.assertNotIn(b"response.completed", partial)
                self.assertNotIn(b"private-", partial)
                self.assertNotIn(b"x" * 1024, partial)
        stats = self.gw.stats()
        self.assertEqual((len(self.origin.calls), stats["openai"]["errors"]), (len(failures),) * 2)
        self.assertEqual((stats["openai"]["usageSamples"], stats["openai"]["active"],
                          stats["backup"]["requests"]), (0, 0, 0))

    def test_cancelling_empty_and_partial_deltas_releases_upstream_and_quotas(self):
        key = self.gw.policy.pop("apiKeyEnv")
        self.gw.policy["consumers"] = [{"id": "tester", "keyEnvs": [key],
                                        "maxConcurrency": 1, "tpm": 6}]
        self.gw.services[0]["maxInFlight"] = 1
        self.deploy("tools", "stream")

        def occupied():
            metrics = self.gw.admin.call("/metrics")
            return (metrics["ai"]["targets"][0]["active"], metrics["consumers"][0]["active"],
                    metrics["serviceLimits"][0]["inFlight"], metrics["llm"]["activeStreams"])

        for count, delta in ((3, ""), (4, HEAD)):
            self.origin.stream = encoded(records(self.origin.reply)[:count]), None
            self.origin.cancelled.clear()
            with self.gw.request(RESPONSES, STREAM) as response:
                events = self.frames(response)
                self.assertEqual([next(events) for _ in range(count)][-1]["delta"], delta)
                self.assertEqual(occupied(), (1, 1, 1, 1))
            self.assertTrue(self.origin.cancelled.wait(fixture.TIMEOUT), "upstream remained open")
            deadline = time.monotonic() + 3
            while any(occupied()) and time.monotonic() < deadline:
                time.sleep(.02)
            self.assertEqual(occupied(), (0, 0, 0, 0))
            llm = self.gw.admin.call("/metrics")["llm"]
            self.assertEqual(llm["firstContentSamples"], int(bool(delta)))
            self.assertEqual(llm["usageSamples"], 0)
        self.assertEqual(self.gw.stats()["openai"]["cancelled"], 2)
        self.check_call(self.result(REQUEST))
        self.assertEqual(len(self.origin.calls), 3)
        self.assertEqual(self.gw.admin.call("/metrics")["consumers"][0]["windowTokens"], 6)


if __name__ == "__main__":
    unittest.main()
