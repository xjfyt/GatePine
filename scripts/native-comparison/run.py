#!/usr/bin/env python3
"""HTTP/1.1 throughput comparison with parallel native Rust fixtures, no host ports."""
import argparse
import datetime as dt
import itertools
import json
import secrets
import statistics
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT.parent))
from comparison.run import docker, ratio

RUST = "rust:1.97-bookworm"
LIMITS = ["--pull=never", "--cpus=2", "--memory=512m"]


def configure(client, ip, origin, bootstrap):
    # The curl configuration, generated password and token travel only on stdin.
    def call(path, data=None, token=None):
        lines = ['header = "Content-Type: application/json"']
        if token:
            lines.append("header = " + json.dumps("Authorization: Bearer " + token))
        if data is not None:
            lines.append("data-binary = " + json.dumps(json.dumps(data)))
        response = docker("exec", "-i", client, "curl", "--disable", "--silent", "--show-error",
                          "--fail", "--noproxy", "*", "--max-time", "5", "--config", "-",
                          f"http://{ip}:9080/admin/v1/{path}", stdin="\n".join(lines) + "\n")
        return json.loads(response)

    for n in range(30):
        try:
            status = call("status")
            break
        except RuntimeError:
            if n == 29:
                raise
            time.sleep(0.1)
    if status["initialized"]:
        raise RuntimeError("expected fresh isolated instance")
    token = call("bootstrap", {"username": "bench", "password": secrets.token_hex(24),
                               "bootstrapToken": bootstrap})["token"]
    config = {
        "listeners": [{"id": "web", "protocol": "http", "bind": "0.0.0.0", "port": 8080}],
        "services": [{"id": "synthetic", "protocol": "http", "preserveHost": True,
                      "endpoints": [{"host": origin, "port": 9000, "weight": 1}]}],
        "routes": [{"id": "main", "listenerId": "web", "host": "bench.test",
                    "pathPrefix": "/", "action": "proxy", "serviceId": "synthetic"}],
        "policies": [], "certificates": [],
    }
    reply = call("publish", {"config": config, "baseRevision": 0, "reason": "Isolated comparison"}, token)
    if reply["revision"] != 1:
        raise RuntimeError("configuration not published")
    return status["version"], lambda: call("metrics", token=token)


def summarize(report):
    rows = report["throughput"]
    values = report["median"] = {}
    report["warnings"] = []
    for host in ("nginx", "gatepine"):
        samples = [s for s in rows if s["host"] == host]
        tails = [s["latencyMs"]["p99"] for s in samples]
        rps = statistics.median(s["rps"] for s in samples)
        values[host] = {
            "throughputRps": rps,
            "bodyMiBps": statistics.median(s["bodyMiBps"] for s in samples),
            "throughputP99Ms": statistics.median(tails) if None not in tails else None,
            "measuredSuccess": sum(s["requests"] - s["errors"] for s in samples),
            "measuredErrors": sum(s["errors"] for s in samples),
            "originConnectionsAdded": sum(s["originConnectionsAdded"] for s in samples),
        }
        if rps >= 0.9 * report["direct"]["rps"]:
            report["warnings"].append(f"{host} near or above direct RPS; check fixture limits")
    report["ratio"] = {key: ratio(values["gatepine"][key], values["nginx"][key])
                       for key in ("throughputRps", "throughputP99Ms")}
    report["errorFree"] = not report["gatepineMetrics"]["errors"] and all(
        s["requests"] and s["warmupSuccess"] and not s["warmupErrors"] and not s["errors"]
        for s in rows + [report["direct"]])
    report["medianAtLeastNginx"] = (report["errorFree"]
        and values["gatepine"]["throughputRps"] >= values["nginx"]["throughputRps"] > 0)


def compare(args, size, concurrency, images, volume):
    tag = "gp-native-" + secrets.token_hex(7)
    network = docker("network", "create", "--internal", tag)
    names, ips = {}, {}
    report = {"start": dt.datetime.now(dt.timezone.utc).isoformat(), "images": images,
              "parameters": {"responseBytes": size, "concurrency": concurrency, "rounds": args.rounds,
                             "warmupMs": args.warmup_ms, "windowMs": args.window_ms},
              "limits": {"cpus": 2, "memoryMiB": 512}, "throughput": []}

    def launch(name, image, flags, *command, env=None):
        names[name] = docker("run", "-d", *LIMITS, "--network", network, "--network-alias", name,
                             "--label", "gatepine.native=" + tag, "--name", tag + "-" + name,
                             *flags, images[image]["Id"], *command, extra_env=env)
        ips[name] = docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}",
                           names[name])

    def measure(host):
        port = 9000 if host == "origin" else 8080
        result = docker("exec", names["client"], "/bench/load", "client", f"{ips[host]}:{port}",
                        f"{ips['origin']}:9001", str(size), str(concurrency), str(args.warmup_ms),
                        str(args.window_ms), timeout=(args.warmup_ms + args.window_ms) // 1000 + 45)
        return {"host": host, **json.loads(result)}

    try:
        fixtures = ["-v", volume + ":/bench:ro"]
        launch("origin", RUST, fixtures, "/bench/load", "origin", "0.0.0.0:9000", "0.0.0.0:9001", str(size))
        config = ROOT.parent / "comparison" / "nginx.conf"
        launch("nginx", "nginx:alpine", ["-v", f"{config}:/etc/nginx/nginx.conf:ro",
               "--entrypoint", "nginx"], "-g", "daemon off;")
        secret = secrets.token_urlsafe(24)
        launch("gatepine", args.gatepine_image, ["-e", "TOKIO_WORKER_THREADS=2",
               "-e", "GATEPINE_ADMIN=0.0.0.0:9080", "-e", "GATEPINE_DATA_DIR=/data",
               "-e", "GATEPINE_BOOTSTRAP_TOKEN"], env={"GATEPINE_BOOTSTRAP_TOKEN": secret})
        launch("client", RUST, fixtures, "sleep", "infinity")
        report["nginxVersion"] = docker("exec", names["nginx"], "nginx", "-v", merge=True)
        report["version"], metrics = configure(names["client"], ips["gatepine"], ips["origin"], secret)
        report["direct"] = measure("origin")
        for n in range(args.rounds):
            for host in (("gatepine", "nginx") if n % 2 else ("nginx", "gatepine")):
                row = {"round": n + 1, **measure(host)}
                report["throughput"].append(row)
                print(json.dumps(row), file=sys.stderr, flush=True)
        snapshot = metrics()
        report["gatepineMetrics"] = {key: snapshot[key] for key in ("requests", "errors", "rssBytes")}
        summarize(report)
        return report
    finally:
        try:
            owned = docker("ps", "-aq", "--filter", "label=gatepine.native=" + tag).split()
            if owned:
                docker("rm", "-f", "-v", *owned, timeout=30)
        finally:
            docker("network", "rm", network)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gatepine-image", default="gatepine:local")
    parser.add_argument("--window-ms", type=int, default=2250)
    parser.add_argument("--warmup-ms", type=int, default=500)
    parser.add_argument("--rounds", type=int, choices=range(1, 10), default=3)
    parser.add_argument("--response-bytes", default="4", help="1..1048576, comma separated")
    parser.add_argument("--concurrency", default="16", help="1..64, comma separated")
    parser.add_argument("--require-throughput", action="store_true")
    args = parser.parse_args()
    if not args.gatepine_image or args.gatepine_image.startswith("-"):
        parser.error("expected a locally built image tag")
    if not (100 <= args.window_ms <= 30000 and 100 <= args.warmup_ms <= 10000):
        parser.error("require 100..30000 ms windows and 100..10000 ms warmup")

    def values(raw, maximum):
        try:
            numbers = [int(n) for n in raw.split(",")]
        except ValueError:
            parser.error("expected comma-separated numbers")
        if len(set(numbers)) != len(numbers) or not all(1 <= n <= maximum for n in numbers):
            parser.error(f"expected unique integers in 1..{maximum}")
        return numbers

    sizes, levels = values(args.response_bytes, 1048576), values(args.concurrency, 64)
    if len(sizes) * len(levels) > 16:
        parser.error("use at most 16 combinations")
    images = {}
    for name in (RUST, "nginx:alpine", args.gatepine_image):
        meta = json.loads(docker("image", "inspect", name))[0]
        images[name] = {k: meta[k] for k in ("Id", "Architecture", "Os")}
    volume = docker("volume", "create", "gp-load-" + secrets.token_hex(8))
    try:
        docker("run", "--rm", *LIMITS, "--label", "gatepine.build=" + volume,
               "--network", "none", "-v", volume + ":/bench",
               "-v", f"{ROOT}/load.rs:/load.rs:ro", images[RUST]["Id"], "rustc", "-O",
               "--edition=2024", "/load.rs", "-o", "/bench/load", timeout=120)
        cases = []
        for size, level in itertools.product(sizes, levels):
            print(f"{size} B, concurrency {level}", file=sys.stderr, flush=True)
            cases.append(compare(args, size, level, images, volume))
    finally:
        # An interrupted docker run may leave its compiler attached to this volume.
        builders = docker("ps", "-aq", "--filter", "label=gatepine.build=" + volume).split()
        if builders:
            docker("rm", "-f", *builders, timeout=30)
        docker("volume", "rm", volume)
    print(json.dumps(cases[0] if len(cases) == 1 else {"cases": cases}, indent=2))
    return int(any(not r["errorFree"] or args.require_throughput and not r["medianAtLeastNginx"]
                   for r in cases))


if __name__ == "__main__":
    sys.exit(main())
