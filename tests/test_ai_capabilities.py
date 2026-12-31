"""Deployment capabilities, decisions and accounting on an isolated local origin."""
import json
import unittest

if __package__:
    from . import test_ai_gateway as fixture
else:
    import test_ai_gateway as fixture

ALIAS = "chat-openai"
PROMPT = {"model": ALIAS, "messages": fixture.MESSAGES}
TOOLS = [{"type": "function", "function": {"name": "local_read",
          "parameters": {"type": "object", "properties": {}}}}]


@unittest.skipUnless(fixture.BINARY, "set GATEPINE_TEST_BINARY for gateway tests")
class Capabilities(unittest.TestCase):
    def setUp(self):
        self.gw = fixture.AiGateway()
        self.addCleanup(self.gw.doCleanups)
        self.gw.setUp()
        self.origin = self.gw.origin
        self.origin.release.set()
        self.primary = self.gw.targets[0]
        self.primary.update(task="chat", capabilities=[])
        self.spare = {**self.primary, "id": "spare", "priority": 1,
                      "model": "private-tools", "capabilities": ["tools"]}
        self.gw.config["aiTargets"] = [self.primary, self.spare]
        self.gw.route["requestId"] = True
        self.gw.publish()

    def send(self, expected=200, **params):
        with self.gw.request(fixture.CHAT, {**PROMPT, **params}, expected) as response:
            request_id = response.getheader("X-Request-Id")
            self.assertTrue(request_id)
            body = response.read()
            if expected == 200 and params.get("stream"):
                self.assertTrue(body.rstrip().endswith(b"data: [DONE]"))
            elif expected == 200:
                self.assertEqual(json.loads(body)["model"], ALIAS)
            elif expected == 400:
                self.assertEqual(json.loads(body)["error"]["code"], "capability_unavailable")
        recent = self.gw.admin.call("/metrics")["ai"]["recent"]
        self.assertEqual(recent[0]["requestId"], request_id)
        self.assertEqual(recent[0]["revision"], self.gw.version)
        self.assertEqual(recent[0]["route"], "ai")
        self.assertEqual(recent[0]["omitted"], 0)
        raw = json.dumps(recent)
        for private in ("private-", "private fixture prompt", "local_read", *self.gw.keys.values()):
            self.assertNotIn(private, raw)
        return recent[0]["events"]

    def test_opt_in_round_trip_priority_and_missing_capability(self):
        published = self.gw.admin.call("/config")["config"]["aiTargets"]
        self.assertEqual([t["capabilities"] for t in published], [[], ["tools"]])
        self.assertEqual(self.send(), [
            {"id": "openai", "reason": "provider_response", "status": 200}])
        self.assertEqual(self.send(tools=TOOLS), [
            {"id": "openai", "reason": "capability"},
            {"id": "spare", "reason": "provider_response", "status": 200}])
        events = self.send(400, response_format={"type": "json_object"})
        self.assertEqual([e["reason"] for e in events], ["capability", "capability"])
        self.assertEqual([body["model"] for _, _, body in self.origin.calls],
                         ["private-openai", "private-tools"])
        self.assertEqual([r["windowRequests"] for r in self.gw.stats().values()], [1, 1])
        del self.primary["capabilities"]
        self.gw.publish()
        self.assertEqual(self.send(tools=TOOLS)[0]["id"], "openai")
        self.assertEqual(self.gw.stats()["openai"]["requests"], 2)

    def test_tool_history_vision_and_json_schema_must_match_together(self):
        self.spare.update(capabilities=["tools", "vision", "jsonSchema"])
        self.gw.publish()
        params = {
            "messages": [
                {"role": "assistant", "tool_calls": [
                    {"id": "a", "type": "function", "function": {
                        "name": "local_read", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "a", "content": "result"},
                {"role": "user", "content": [
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,YQ=="}}]}],
            "response_format": {"type": "json_schema", "json_schema": {
                "name": "result", "schema": {"type": "object"}}}}
        self.assertEqual(self.send(**params)[-1]["id"], "spare")
        for missing in ("tools", "vision", "jsonSchema"):
            with self.subTest(missing=missing):
                self.spare.update(capabilities=[
                    f for f in ("tools", "vision", "jsonSchema") if f != missing])
                self.gw.publish()
                self.send(400, **params)
        self.assertEqual(len(self.origin.calls), 1)

    def test_stream_usage_requires_a_capable_target_and_reports_soft_excess(self):
        self.primary.update(capabilities=["stream"])
        self.spare.update(capabilities=["stream", "streamUsage"], tpm=7)
        self.gw.publish()
        params = {"stream": True, "stream_options": {"include_usage": True}}
        self.assertEqual(self.send(**params)[-1]["id"], "spare")
        self.assertEqual(self.send(429, **params)[-1]["reason"], "tpm")
        rows = self.gw.stats()
        self.assertEqual(rows["openai"]["requests"], 0)
        self.assertIsNone(rows["openai"]["usageCoverage"])
        row = rows["spare"]
        self.assertEqual((row["usageCoverage"], row["windowExcessTokens"]), (1, 1))
        self.assertEqual((row["limitedReasons"]["tpm"], row["limited"]), (1, 1))
        self.assertEqual(len(self.origin.calls), 1)

    def test_single_request_traces_fallback_and_later_cooldown(self):
        self.origin.status = {"private-openai": 429}
        first = self.send()
        self.assertEqual([e["status"] for e in first], [429, 200])
        self.assertEqual([e["reason"] for e in first], ["provider_error", "provider_response"])
        self.assertEqual(first[0]["cooldownSeconds"], 10)
        second = self.send()
        self.assertEqual([e["reason"] for e in second], ["cooldown", "provider_response"])
        self.assertGreater(second[0]["cooldownSeconds"], 0)
        row = self.gw.stats()["openai"]
        self.assertEqual((row["requests"], row["usageMissing"], row["usageUnknown"]), (1, 0, 1))
        self.assertEqual(row["limitedReasons"]["cooldown"], 1)
        self.gw.route["requestId"] = False
        self.gw.publish()
        self.gw.chat()
        self.assertEqual(len(self.gw.admin.call("/metrics")["ai"]["recent"]), 2)

    def test_unattempted_drained_origin_uses_no_deployment_quota(self):
        self.gw.services[0]["endpoints"][0]["drain"] = True
        self.gw.publish()
        self.assertEqual(self.send(503), [
            {"id": "openai", "reason": "no_healthy", "status": 503}])
        self.assertEqual(self.origin.calls, [])
        row = self.gw.stats()["openai"]
        self.assertEqual((row["windowRequests"], row["requests"], row["noHealthy"]), (0, 0, 1))
