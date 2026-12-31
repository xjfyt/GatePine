#!/usr/bin/env python3
"""Exercise the documented aggregate example against OpenAPI and a temporary gateway."""
import argparse
import contextlib
import copy
import http.server
import json
from pathlib import Path
import re
import tempfile
import time

from jsonschema import Draft202012Validator
import yaml

from smoke import (Admin, LOCAL, ROOT, check, fetch, fixture_ports, gateway, passed,
                   random_password, running_server)

DOCS = ROOT / "docs"
API = DOCS / "10-developer-api"
KEY = "GATEPINE_KEY_SHOP_READ"


def examples(page):
    blocks = re.findall(r"^```json\n(.*?)^```$", page.read_text(encoding="utf-8"), re.M | re.S)
    return [json.loads(block) for block in blocks]


class Origin(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        self.server.hits += 1
        status, body = self.server.reply
        self.send_response(status if self.path == self.server.path else 404)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def exercise(admin, config, key, origins, results):
    spec = yaml.safe_load((API / "openapi.yaml").read_text(encoding="utf-8"))
    root = Draft202012Validator(spec)
    schemas = spec["components"]["schemas"]

    def contract(path, body=None):
        operation = spec["paths"]["/admin/v1" + path]["get" if body is None else "post"]
        if body is not None:
            request = operation["requestBody"]["content"]["application/json"]["schema"]
            root.evolve(schema=request).validate(body)
        response = operation["responses"]["200"]
        if "$ref" in response:
            response = spec["components"]["responses"][response["$ref"].split("/")[-1]]
        actual = admin.call(path, body, expected=(200,))
        root.evolve(schema=response["content"]["application/json"]["schema"]).validate(actual)
        return actual

    docs = examples(API / "05-simulation.md")
    sample, = [v for v in docs if v.get("path") == "/home"]
    denied, = [v["aggregate"] for v in docs if "aggregate" in v]
    allowed = dict(sample, peerIp=LOCAL)
    change = {"baseRevision": 0, "config": config, "reason": "Aggregate contract"}
    check("aggregate" not in contract("/metrics"), "unexpected aggregate metrics before publish")
    for scope, path, body in [("metrics:read", "/simulate", dict(config=config, **sample)),
                              ("config:read", "/metrics", None)]:
        issued = admin.call("/tokens", {"name": scope.split(":")[0], "role": "viewer", "scopes": [scope]})
        reader = Admin(admin.port, issued["token"])
        reader.call(path, body, expected=(403,))
        reader.call("/publish", change, expected=(403,))

    route, = config["routes"]
    plan = route["aggregate"]
    first, last = plan["sources"]
    candidate = root.evolve(schema=schemas["Config"])

    def reject(invalid):
        check(not candidate.is_valid(invalid), "schema accepted malformed aggregate")
        admin.call("/simulate", dict(config=invalid, **sample), expected=(422,))

    for value in [None, [1000, plan["sources"]], dict(plan, timeoutMs=49),
                  dict(plan, sources=[first]), dict(plan, sources=[dict(first, required=False), last]),
                  dict(plan, sources=[["catalog", "catalog-api", "/v1/catalog", True], last]),
                  dict(plan, sources=[dict(first, path="/a/../b"), last]), denied]:
        reject(dict(config, routes=[dict(route, aggregate=value)]))
    for update in [{"host": "*"}, {"exactPath": False}, {"methods": ["POST"]},
                   {"action": "proxy", "serviceId": first["serviceId"]}]:
        reject(dict(config, routes=[dict(route, **update)]))
    catalog_api, notice_api = config["services"]
    for update in [{"protocol": "https"}, {"retries": 1}, {"aggregatePaths": ["/x", "/x"]},
                   {"endpoints": [{"host": "example.invalid", "port": 28080}]}]:
        reject(dict(config, services=[dict(catalog_api, **update), notice_api]))

    preview = contract("/preview", change)["config"]
    normalized = preview["routes"][0]["aggregate"]
    check(normalized == {"timeoutMs": 1000, "sources": [dict(first, required=True), last]},
          "aggregate defaults in preview")
    for request, access, outcome, status in [
        (sample, "deny", "deny", 403), (dict(sample, peerIp=""), "unknown", "unknown", None),
        (allowed, "allow", "pass", None), (dict(allowed, path="/home?"), "allow", "deny", 400),
    ]:
        result = contract("/simulate", dict(config=config, **request))
        branch, = result["branches"]
        check((branch["outcome"], branch.get("status")) == (outcome, status), "parent decision")
        expected = copy.deepcopy(denied)
        expected["sources"][1]["access"] = access
        check(result["aggregate"] == expected, "per-source access and order")

    published = contract("/publish", change)
    check(published["config"] == preview == contract("/config")["config"], "config round trip")
    changed = copy.deepcopy(config)
    changed["services"][1]["aggregatePaths"].append("/next")
    compare = contract("/simulate/compare", {"baseRevision": published["revision"],
                                            "config": changed, "samples": [allowed]})
    row, = compare["results"]
    check(row["before"] == row["after"] and row["changed"], "optional source permission change")
    check(contract("/metrics")["aggregate"]["complete"] == 0, "simulation counted as traffic")
    check(not any(server.hits for server in origins), "management calls reached an origin")

    business = root.evolve(schema=schemas["Aggregate"]["x-business-result"])
    for example in results:
        business.validate(example)
    check(not business.is_valid(dict(results[1], complete=True)), "complete result with errors")
    check(not business.is_valid(dict(results[3], data={"catalog": []})), "data on gateway failure")
    catalog, notice = origins
    good = (200, b'[{"id":"n1"}]')
    for index, (status, directory, bulletin) in enumerate([
        (200, 200, good), (200, 200, (200, b"invalid")), (502, 503, good),
    ]):
        catalog.reply, notice.reply = (directory, b'{"items":[]}'), bulletin
        headers, raw = fetch(config["listeners"][0]["port"], route["pathPrefix"], status,
                             headers={"Host": route["host"], "X-API-Key": key})
        check(headers["Content-Type"] == "application/json" and headers["Cache-Control"] == "no-store",
              "aggregate response headers")
        actual = json.loads(raw)
        business.validate(actual)
        check(actual == results[index], "unexpected aggregate response")

    deadline = time.monotonic() + 3
    while True:
        metrics = contract("/metrics")
        counts = metrics["aggregate"]
        if (len(metrics["logs"]) == 3 and counts["inUse"] == 0) or time.monotonic() >= deadline:
            break
        time.sleep(.02)
    check(counts == {"limit": 16, "inUse": 0, "complete": 1, "partial": 1, "failed": 1,
                     "cancelled": 0, "rejected": 0,
                     "sources": {"ok": 4, "timeout": 0, "busy": 0, "unavailable": 0,
                                 "upstream": 1, "invalid_json": 1, "too_large": 0}}, "aggregate metrics")
    logs = [(row["reason"], row["service"], row["upstream"]) for row in metrics["logs"]]
    check(sorted(logs) == [(r, "", "") for r in ("aggregate", "aggregate_failed", "aggregate_partial")],
          "one log per parent and no child identities")

    # A proxy-only revision must not acquire new fields. Counters survive the switch.
    proxy = dict(route, action="proxy", serviceId=first["serviceId"])
    del proxy["aggregate"]
    legacy = dict(config, routes=[proxy], services=[dict(catalog_api, aggregatePaths=[])])
    saved = contract("/publish", dict(change, baseRevision=published["revision"], config=legacy))
    check("aggregate" not in saved["config"]["routes"][0]
          and "aggregatePaths" not in saved["config"]["services"][0], "empty fields serialized")
    check(contract("/metrics")["aggregate"] == counts, "aggregate counters lost on removal")


def run():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    binary = parser.parse_args().binary.resolve(strict=True)
    config, *results = examples(DOCS / "03-config/07-aggregate.md")
    with contextlib.ExitStack() as stack:
        origins = []
        for service in config["services"]:
            server = running_server(stack, http.server.ThreadingHTTPServer, Origin)
            server.hits, server.reply = 0, (503, b"{}")
            server.path, = service["aggregatePaths"]
            node, = service["endpoints"]
            check(node["host"] == LOCAL, "example origin must use loopback")
            node["port"] = server.server_port
            origins.append(server)
        listener, = config["listeners"]
        check(listener["bind"] == LOCAL, "example listener must use loopback")
        ports = fixture_ports()
        listener["port"] = ports["web"]
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-aggregate-api-"))
        key = random_password()
        guest = stack.enter_context(gateway(binary, folder, ports["admin"], False, extra_env={KEY: key}))
        admin = guest.session("local", random_password(), "admin", bootstrap=True)
        exercise(admin, config, key, origins, results)
    passed("Aggregate configuration, simulation, snapshots, JSON responses and metrics")


if __name__ == "__main__":
    run()
