#!/usr/bin/env python3
"""Check actual Responses projections against their published JSON Schema."""
import argparse
import os
from pathlib import Path
import sys

from jsonschema import Draft202012Validator
import yaml

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests"))


def messages(refusal=False, incomplete=False):
    from test_ai_governance import response_object

    reply = response_object("private-model")
    item = reply["output"][0]
    if refusal:
        item["content"] = [{"type": "refusal", "refusal": "无法执行"}]
    part = item["content"][0]
    field = "refusal" if refusal else "text"
    start = {**reply, "status": "in_progress", "output": [], "usage": None}
    if incomplete:
        reply.update(status="incomplete", incomplete_details={"reason": "max_output_tokens"})
    ref = {"output_index": 0, "item_id": item["id"], "content_index": 0}
    return [
        {"type": "response.created", "response": start},
        {"type": "response.in_progress", "response": start},
        {"type": "response.output_item.added", "output_index": 0,
         "item": {**item, "content": []}},
        {"type": "response.content_part.added", **ref, "part": {**part, field: ""}},
        {"type": f"response.{part['type']}.delta", **ref, "delta": part[field]},
        {"type": f"response.{part['type']}.done", **ref, field: part[field]},
        {"type": "response.content_part.done", **ref, "part": part},
        {"type": "response.output_item.done", "output_index": 0, "item": item},
        {"type": "response." + reply["status"], "response": reply},
    ]


def run():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    # The fixture captures this setting when imported.
    os.environ["GATEPINE_TEST_BINARY"] = str(args.binary.resolve(strict=True))
    import test_responses_tools as tools

    spec = yaml.safe_load((ROOT / "docs/10-developer-api/ai-openapi.yaml").read_text())
    api = spec["paths"]["/v1/responses"]["post"]
    root = Draft202012Validator(spec)
    body = root.evolve(schema=api["requestBody"]["content"]["application/json"]["schema"])
    types = api["responses"]["200"]["content"]
    projected = root.evolve(schema=types["application/json"]["schema"])
    events = root.evolve(schema=types["text/event-stream"]["x-event-data"])
    seen = set()
    case = tools.ResponsesTools()
    try:
        case.setUp()
        case.deploy("stream", "tools")
        body.validate(tools.REQUEST)
        projected.validate(case.result(tools.REQUEST))
        for rows, request in [
            (messages(), {**tools.PROMPT, "stream": True}),
            (messages(refusal=True), {**tools.PROMPT, "stream": True}),
            (messages(incomplete=True), {**tools.PROMPT, "stream": True}),
            (tools.records(tools.proposal()), tools.STREAM),
        ]:
            body.validate(request)
            case.origin.stream = (tools.encoded(rows[:2]), tools.encoded(rows[2:]))
            with case.gw.request(tools.RESPONSES, request) as response:
                frames = list(case.frames(response))
            case.assertEqual([f["type"] for f in frames], [r["type"] for r in rows])
            for frame in frames:
                seen.add(frame["type"])
                events.validate(frame)
                # Output metadata is a closed contract. Do not pass provider fields through.
                case.assertFalse(events.is_valid({**frame, "provider_internal": None}))
                if frame["type"].startswith("response.output_text."):
                    case.assertEqual(frame["logprobs"], [])
                    case.assertFalse(events.is_valid({**frame, "logprobs": [0]}))
                else:
                    case.assertFalse(events.is_valid({**frame, "logprobs": []}))
        case.assertEqual(len(seen), 14)
    finally:
        case.doCleanups()
    print(f"PASS  Responses JSON and {len(seen)} named SSE events")


if __name__ == "__main__":
    run()
