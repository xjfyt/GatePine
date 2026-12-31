#!/usr/bin/env python3
"""Run the public AI preset matrix against synthetic loopback peers only."""

import argparse
import contextlib
import datetime as dt
import hashlib
import http.client
import http.server
import json
import sys
import tempfile
import time
from pathlib import Path

# Share protocol fixtures, not test case instances or the operator's environment.
ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests"))
import test_ai_gateway as chat  # noqa: E402
import test_ai_governance as tasks  # noqa: E402
from scripts.smoke import (HOST, LOCAL, TIMEOUT, fixture_ports, gateway,  # noqa: E402
                           random_password, running_server)


# Deliberately independent of the UI. The Node companion test catches drift.
# There is no provider hostname, real model, or configurable dial target here.
PRESETS = {
    "deepseek": ("openai", "/"),
    "bailian": ("openai", "/compatible-mode/v1"),
    "ark": ("openai", "/api/v3"),
    "zhipu": ("openai", "/api/paas/v4"),
    "kimi": ("openai", "/v1"),
    "siliconflow": ("openai", "/v1"),
    "qianfan": ("openai", "/v2"),
    "minimax": ("openai", "/v1"),
    "openai": ("openai", "/v1"),
    "anthropic": ("anthropic", "/v1"),
    "gemini": ("gemini", "/v1beta"),
    "mistral": ("openai", "/v1"),
    "groq": ("openai", "/openai/v1"),
    "openrouter": ("openai", "/api/v1"),
    "together": ("openai", "/v1"),
    "fireworks": ("openai", "/inference/v1"),
}
SCHEMA = {"type": "object", "properties": {"ok": {"type": "boolean"}},
          "required": ["ok"], "additionalProperties": False}
SAMPLE = {"ok": True}
FUNCTION = {"name": "local_status", "parameters": SCHEMA}
CALL_ID = "fixture-call"
SIGNATURE = "fixture-signature"
RESULT = "fixture-result"
CLIENT_KEY = "GATEPINE_KEY_MATRIX"


class Mismatch(Exception):
    """Only use constant failure codes. Never echo test inputs or server replies."""


def require(condition, code):
    if not condition:
        raise Mismatch(code)


def deployments(selected):
    for preset in selected:
        adapter, base = PRESETS[preset]
        features = ["stream", "streamUsage"]
        if adapter == preset:
            features.extend(["tools", "jsonSchema"])
        target = {"id": preset, "routeId": "ai", "serviceId": "peer",
                  "provider": adapter, "task": "chat", "model": "fixture-" + preset,
                  "alias": "chat-" + preset, "basePath": base, "capabilities": features,
                  "keyEnv": "GATEPINE_AI_MATRIX_" + preset.upper()}
        yield target
        if preset == "openai":
            for task in ("embeddings", "responses"):
                yield {**target, "task": task, "id": "openai-" + task, "alias": task,
                       "model": "fixture-" + task, "capabilities": ["stream"] if task == "responses" else []}


def config(port, upstream_port, targets):
    return {
        "listeners": [{"id": "web", "protocol": "http", "bind": LOCAL, "port": port}],
        "routes": [{"id": "ai", "listenerId": "web", "host": HOST, "action": "ai",
                    "pathPrefix": "/ai", "policyIds": ["client"]}],
        "policies": [{"id": "client", "apiKeyEnv": CLIENT_KEY}],
        "services": [{"id": "peer", "protocol": "http", "endpoints": [
            {"host": LOCAL, "port": upstream_port}]}],
        "aiTargets": targets,
    }


def features(target):
    if target["task"] == "embeddings":
        return ["vector"]
    cases = ["json", "sse"]
    if "tools" in target["capabilities"]:
        cases.extend(["tools", "jsonSchema"])
    return cases


def body(target, feature, result=None):
    payload = {"model": target["alias"]}
    if target["task"] == "chat":
        payload["messages"] = chat.MESSAGES
        if feature == "tools":
            payload["tools"] = [{"type": "function", "function": FUNCTION}]
            if result is not None:
                payload["messages"] = [*chat.MESSAGES, result, {
                    "role": "tool", "tool_call_id": CALL_ID, "content": RESULT}]
        elif feature == "jsonSchema":
            payload["response_format"] = {"type": "json_schema", "json_schema": {
                "name": "status", "schema": SCHEMA, "strict": target["provider"] != "gemini"}}
        elif feature == "sse":
            payload["stream_options"] = {"include_usage": True}
    else:
        payload["input"] = "private fixture input"
    if feature == "sse":
        payload["stream"] = True
    return payload


class FixtureServer(http.server.ThreadingHTTPServer):
    failed = False

    def handle_error(self, request, client_address):
        # Socketserver's default dispatcher prints a traceback and local paths.
        self.failed = True


class Peer(tasks.Provider):
    """Use the existing wire fixtures; add schema and two-turn tool replies."""

    def end_headers(self):
        # No idle keep-alive reader should linger when the experiment stops.
        self.send_header("Connection", "close")
        super().end_headers()

    def finish_json(self, value):
        if self.server.feature in ("tools", "jsonSchema"):
            tools = self.server.feature == "tools"
            text = json.dumps(SAMPLE)
            if "candidates" in value:
                part = {"functionCall": {"id": CALL_ID, "name": FUNCTION["name"], "args": SAMPLE},
                        "thoughtSignature": SIGNATURE} if tools else {"text": text}
                value["candidates"][0]["content"]["parts"] = [part]
            elif "choices" in value:
                choice = value["choices"][0]
                message = choice["message"]
                message["content"] = None if tools else text
                if tools:
                    choice["finish_reason"] = "tool_calls"
                    message["tool_calls"] = [{"id": CALL_ID, "type": "function", "function": {
                        "name": FUNCTION["name"], "arguments": text}}]
            elif tools:
                value["stop_reason"] = "tool_use"
                value["content"] = [{"type": "tool_use", "id": CALL_ID,
                                     "name": FUNCTION["name"], "input": SAMPLE}]
            else:
                value["content"] = [chat.text_part(text)]
        super().finish_json(value)


def expected_path(target, stream):
    base = target["basePath"].rstrip("/")
    if target["task"] != "chat":
        return base + "/" + target["task"]
    if target["provider"] == "gemini":
        method = "streamGenerateContent?alt=sse" if stream else "generateContent"
        return base + "/models/" + target["model"] + ":" + method
    return base + ("/messages" if target["provider"] == "anthropic" else "/chat/completions")


def check_upstream(target, feature, call, credential):
    path, headers, request = call
    provider = target["provider"]
    require(path == expected_path(target, feature == "sse"), "path")
    require(not any(name in headers for name in ("Cookie", "X-Local-Only")), "headers")
    auth = {"openai": ("Authorization", "Bearer "), "anthropic": ("x-api-key", ""),
            "gemini": ("x-goog-api-key", "")}
    for family, (name, prefix) in auth.items():
        require(headers.get_all(name, []) == ([prefix + credential] if family == provider else []),
                "authentication")
    if provider == "anthropic":
        require(headers["anthropic-version"] == "2023-06-01", "version")
    if provider != "gemini":
        require(request["model"] == target["model"], "upstream_model")
    if target["task"] == "responses":
        require(request["store"] is False, "storage")
    if feature == "sse" and target["task"] == "chat" and provider == "openai":
        require(request["stream_options"]["include_usage"] is True, "stream_usage")
    if feature == "tools":
        tool = request["tools"][0]
        if provider == "gemini":
            function = tool["functionDeclarations"][0]
            parameters = function["parametersJsonSchema"]
        elif provider == "anthropic":
            function, parameters = tool, tool["input_schema"]
        else:
            function = tool["function"]
            parameters = function["parameters"]
        require(function["name"] == FUNCTION["name"] and parameters == SCHEMA, "tools")
    if feature == "result":
        if provider == "gemini":
            parts = request["contents"][-2]["parts"]
            require(parts[0]["thoughtSignature"] == SIGNATURE, "signature")
            response = request["contents"][-1]["parts"][0]["functionResponse"]
            require(response["id"] == CALL_ID and RESULT in response["response"].values(), "result")
        elif provider == "anthropic":
            block = request["messages"][-1]["content"][0]
            require(block["tool_use_id"] == CALL_ID and block["content"] == RESULT, "result")
        else:
            message = request["messages"][-1]
            require(message["tool_call_id"] == CALL_ID and message["content"] == RESULT, "result")
    if feature == "jsonSchema":
        if provider == "gemini":
            schema = request["generationConfig"]["responseJsonSchema"]
            require(request["generationConfig"]["responseMimeType"] == "application/json", "format")
        elif provider == "anthropic":
            schema = request["output_config"]["format"]["schema"]
        else:
            schema = request["response_format"]["json_schema"]["schema"]
        require(schema == SCHEMA, "schema")


def check_stream(target, data):
    records = [line[5:].strip() for line in data.splitlines() if line.startswith(b"data:")]
    if target["task"] == "responses":
        frames = [json.loads(line) for line in records]
        require(frames[0]["type"] == "response.created" and
                frames[-1]["type"] == "response.completed", "terminal")
        text = "".join(f["delta"] for f in frames if f["type"] == "response.output_text.delta")
        require(text == chat.ANSWER, "stream_content")
        return frames[-1]["response"]
    require(records[-1:] == [b"[DONE]"] and records.count(b"[DONE]") == 1, "terminal")
    chunks = [json.loads(line) for line in records[:-1]]
    require(all(chunk["model"] == target["alias"] for chunk in chunks), "stream_alias")
    deltas = [choice["delta"] for chunk in chunks for choice in chunk["choices"]]
    require("".join(delta.get("content") or "" for delta in deltas) == chat.ANSWER, "stream_content")
    samples = [chunk["usage"] for chunk in chunks if chunk.get("usage")]
    require(samples[-1:] == [chat.USAGE], "stream_usage")


def check_response(target, feature, data):
    require(target["model"].encode() not in data, "private_model")
    reply = check_stream(target, data) if feature == "sse" else json.loads(data)
    if reply is None:  # Streaming chat was checked per chunk.
        return
    require(reply["model"] == target["alias"], "alias")
    task = target["task"]
    require(reply["usage"]["total_tokens"] == (8 if task == "chat" else 6), "usage")
    if task == "embeddings":
        require(reply["data"][0]["embedding"] == chat.VECTOR, "vector")
    elif task == "responses":
        require(reply["store"] is False and reply["output"][0]["content"][0]["text"] == chat.ANSWER,
                "stateless_output")
    else:
        choice = reply["choices"][0]
        message = choice["message"]
        if feature == "tools":
            calls = message["tool_calls"]
            require(choice["finish_reason"] == "tool_calls" and len(calls) == 1 and
                    calls[0]["id"] == CALL_ID and calls[0]["function"]["name"] == FUNCTION["name"] and
                    json.loads(calls[0]["function"]["arguments"]) == SAMPLE, "tool_call")
            return message
        if feature == "jsonSchema":
            require(json.loads(message["content"]) == SAMPLE, "structured_output")
        else:
            require(message["content"] == chat.ANSWER, "text")


def exchange(port, origin, target, feature, env, result=None):
    origin.feature = "result" if result else feature
    path = chat.CHAT if target["task"] == "chat" else chat.API + "/" + target["task"]
    headers = {"Host": HOST, "Content-Type": "application/json",
               "Authorization": "Bearer " + env[CLIENT_KEY], "Cookie": "fixture", "X-Local-Only": "1"}
    with contextlib.closing(http.client.HTTPConnection(LOCAL, port, timeout=TIMEOUT)) as conn:
        conn.request("POST", path, chat.wire(body(target, feature, result)), headers)
        with conn.getresponse() as response:
            require(response.status == 200, "status")
            mime = "text/event-stream" if feature == "sse" else "application/json"
            require(response.headers.get_content_type() == mime, "content_type")
            data = response.read(1024 * 1024 + 1)
            require(len(data) <= 1024 * 1024, "response_size")
    require(not origin.failed, "peer")
    require(len(origin.calls) == 1, "attempt_count")
    check_upstream(target, origin.feature, origin.calls.pop(), env[target["keyEnv"]])
    return check_response(target, origin.feature, data)


def accounting(admin, target, count):
    # Reading the last byte can race the server dropping the completion lease.
    until = time.monotonic() + 1
    while True:
        stats = admin.call("/metrics")["ai"]["targets"]
        row = next(s for s in stats if s["id"] == target["id"])
        if (not row["active"] and row["requests"] >= count) or time.monotonic() >= until:
            break
        time.sleep(0.01)
    inside, outside = {"chat": (6, 2), "embeddings": (6, 0), "responses": (4, 2)}[target["task"]]
    require((row["requests"], row["usageSamples"], row["errors"], row["active"],
             row["inputTokens"], row["outputTokens"]) ==
            (count, count, 0, 0, count * inside, count * outside), "counters")
    return row


def exercise(binary, selected, report):
    targets = list(deployments(selected))
    with contextlib.ExitStack() as stack:
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gp-matrix-"))
        origin = running_server(stack, FixtureServer, Peer)
        origin.calls, origin.status, origin.retry_after = [], {}, {}
        origin.omit_usage = origin.interrupt = False
        origin.release.set()
        ports = fixture_ports()
        env = {CLIENT_KEY: random_password(), "RUST_LOG": "off"}
        for target in targets:
            key = target["keyEnv"]
            env[key] = random_password()
            env[key + "_ORIGIN"] = f"http://{LOCAL}:{origin.server_port}"
        guest = stack.enter_context(gateway(binary, folder, ports["admin"], False, extra_env=env))
        admin = guest.session("local", random_password(), "admin", bootstrap=True)
        report["phase"] = "publish"
        admin.call("/publish", {"baseRevision": 0, "reason": "Local provider matrix",
                               "config": config(ports["web"], origin.server_port, targets)})
        report["phase"] = "exercise"
        for target in targets:
            count = 0
            for feature in features(target):
                row = {"preset": target["id"] if target["task"] == "chat" else "openai",
                       "adapter": target["provider"], "task": target["task"], "feature": feature,
                       "passed": False}
                report["checks"].append(row)
                result = exchange(ports["web"], origin, target, feature, env)
                if feature == "tools":
                    require(result is not None, "missing_tool")
                    exchange(ports["web"], origin, target, feature, env, result)
                count += 2 if feature == "tools" else 1
                row["passed"] = True
            report["phase"] = "accounting"
            stat = accounting(admin, target, count)
            for field in report["fixtureUsage"]:
                report["fixtureUsage"][field] += stat[field]
            report["verifiedRequests"] += count
            report["phase"] = "exercise"
        report["phase"] = "shutdown"


def run(binary, selected):
    report = {"schemaVersion": 1, "scope": "loopback", "liveRequests": 0,
              "startedAt": dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds"),
              "fixtureUsage": {"inputTokens": 0, "outputTokens": 0},
              "verifiedRequests": 0, "checks": [], "ok": False, "phase": "setup"}
    try:
        digest = hashlib.sha256()
        with Path(binary).open("rb") as source:
            for piece in iter(lambda: source.read(1024 * 1024), b""):
                digest.update(piece)
        report["binarySha256"] = digest.hexdigest()
        exercise(binary, selected, report)
        report.update(ok=True, phase="completed")
    except Mismatch as exc:
        report["error"] = str(exc)
    except (OSError, http.client.HTTPException):
        report["error"] = "io"
    except (ValueError, IndexError, KeyError, TypeError, StopIteration, AttributeError):
        report["error"] = "shape"
    except (RuntimeError, AssertionError):
        report["error"] = "fixture"
    return report


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--preset", choices=PRESETS)
    args = parser.parse_args(argv)
    result = run(args.binary, [args.preset] if args.preset else PRESETS)
    print(json.dumps(result, indent=2))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
