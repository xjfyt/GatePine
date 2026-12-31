#!/usr/bin/env python3
"""Compare local images on a fresh Docker internal network without host ports."""
import argparse
import datetime as dt
import itertools
import json
import math
import os
from pathlib import Path
import secrets
import statistics
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parent


def docker(*args, stdin=None, extra_env=None, timeout=10, merge=False):
    result = subprocess.run(
        ["docker", *args], text=True, input=stdin,
        env={**os.environ, **(extra_env or {})}, timeout=timeout,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT if merge else subprocess.PIPE,
    )
    if result.returncode:
        raise RuntimeError(result.stderr or result.stdout or f"docker {args[0]} failed")
    return result.stdout.strip()


def ratio(numerator, denominator):
    return round(numerator / denominator, 4) if numerator is not None and denominator else None


def percentile_median(samples, field):
    # A completely failed round has no success latencies. Never silently drop it.
    if any(v[field] is None for v in samples):
        return None
    return statistics.median(v[field]["p99"] for v in samples)


def summarize(output):
    summary = output["median"] = {}
    rows = {}
    warnings = output["warnings"] = []
    for name in ("nginx", "gatepine"):
        through = [v for v in output["throughput"] if v["host"] == name]
        fixed = [v for v in output["fixed"] if v["host"] == name]
        rows[name] = {v["round"]: v["rps"] for v in through}
        attempted = sum(v["requests"] for v in through + fixed)
        failed = sum(v["errors"] for v in through + fixed)
        summary[name] = {
            "throughputRps": statistics.median(v["rps"] for v in through),
            "throughputP99Ms": percentile_median(through, "latencyMs"),
            "bodyMiBps": statistics.median(
                v.get("bodyMiBps", v["rps"] * 4 / 1048576) for v in through),
            "fixedP99Ms": percentile_median(fixed, "latencyMs"),
            "fixedScheduledP99Ms": percentile_median(fixed, "scheduledLatencyMs"),
            "fixedLagP99Ms": percentile_median(fixed, "dispatchLagMs"),
            "measuredSuccess": attempted - failed,
            "measuredErrors": failed,
            "measuredErrorRate": failed / attempted,
        }
        if summary[name]["throughputRps"] >= 0.9 * output["direct"]["rps"]:
            warnings.append(f"{name} near or above direct origin RPS; check load-generator limits")
        if any(v["ms"] > output["parameters"]["windowMs"] * 1.1 for v in fixed):
            warnings.append(f"{name} fixed load ran over the requested window by more than 10%")
    output["ratio"] = {
        key: ratio(summary["gatepine"][key], summary["nginx"][key])
        for key in ("throughputRps", "throughputP99Ms", "fixedP99Ms", "fixedScheduledP99Ms")
    }
    output["roundRatios"] = [
        {"round": r, "throughputRps": ratio(rows["gatepine"][r], rows["nginx"][r])}
        for r in sorted(rows["nginx"])
    ]
    output["errorFree"] = not (
        output["direct"]["errors"] or output["gatepineMetrics"]["errors"]
        or any(v["measuredErrors"] for v in summary.values()))
    # Compare the original medians. Rounding the ratio may hide a small shortfall.
    output["medianAtLeastNginx"] = (
        output["errorFree"] and summary["gatepine"]["throughputRps"]
        >= summary["nginx"]["throughputRps"] > 0)


def client_timeout(options):
    windows = options.rounds * 4 + 1
    total_ms = windows * options.windowMs + 3 * options.warmupMs
    return 45 + math.ceil(total_ms / 1000) + windows * 5


def compare(options):
    started = time.monotonic()
    images = {"origin": "node:24-alpine", "client": "node:24-alpine",
              "nginx": "nginx:alpine", "gatepine": options.image}
    output = {
        "start": dt.datetime.now(dt.timezone.utc).isoformat(), "images": {},
        "parameters": vars(options), "limits": {"cpus": 2, "memoryMiB": 512},
    }
    # Resolve tags once and refuse automatic pulls, even if an image disappears.
    for image in sorted(set(images.values())):
        meta = json.loads(docker("image", "inspect", image))[0]
        output["images"][image] = {k: meta[k] for k in ("Id", "Architecture", "Os")}
    tag = "gp-cmp-" + secrets.token_hex(7)
    network = docker("network", "create", "--internal", tag)
    created = {}
    settings = [
        "--pull=never", "--cpus=2", "--memory=512m", "--network", network,
        "--label", "gatepine.comparison=" + tag,
    ]

    def launch(name, flags, *args, env=None):
        image_id = output["images"][images[name]]["Id"]
        ident = docker("run", "-d", *settings, "--name", tag + "-" + name,
                       "--network-alias", name, *flags, image_id, *args, extra_env=env)
        created[name] = ident
        return docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", ident)

    try:
        setup = secrets.token_urlsafe(24)
        origin = launch("origin", ["-e", f"RESPONSE_BYTES={options.responseBytes}",
                                   "-v", f"{ROOT}/origin.cjs:/origin.cjs:ro"], "node", "/origin.cjs")
        nginx = launch("nginx", ["-v", f"{ROOT}/nginx.conf:/etc/nginx/nginx.conf:ro",
                                 "--entrypoint", "nginx"], "-g", "daemon off;")
        gatepine = launch("gatepine", [
            "-e", "GATEPINE_BOOTSTRAP_TOKEN", "-e", "TOKIO_WORKER_THREADS=2",
            "-e", "GATEPINE_ADMIN=0.0.0.0:9080", "-e", "GATEPINE_DATA_DIR=/data",
        ], env={"GATEPINE_BOOTSTRAP_TOKEN": setup})
        output["nginxVersion"] = docker("exec", created["nginx"], "nginx", "-v", merge=True)
        # Track the client as a container so even a timeout is cleaned up.
        timeout = client_timeout(options)
        launch("client", ["-v", f"{ROOT}/client.mjs:/client.mjs:ro"], "sleep", str(timeout + 30))
        params = dict(vars(options), origin=origin, nginx=nginx, gatepine=gatepine, setup=setup)
        output.update(json.loads(docker("exec", "-i", created["client"], "node", "/client.mjs",
                                        stdin=json.dumps(params), timeout=timeout)))
        summarize(output)
        current = docker("stats", "--no-stream", "--format", "{{.Name}} {{.MemUsage}}",
                         created["nginx"], created["gatepine"])
        output["dockerMemUsageAfter"] = {
            row.split()[0].replace(tag + "-", ""): row.split()[1] for row in current.splitlines()
        }
    finally:
        try:
            # Include containers created by a failed 'docker run' before it returned an ID.
            owned = docker("ps", "-aq", "--filter", "label=gatepine.comparison=" + tag).split()
            if owned:
                docker("rm", "-f", "-v", *owned, timeout=20)
        finally:
            docker("network", "rm", network)
    output["elapsedSeconds"] = round(time.monotonic() - started, 2)
    return output


def parse_cases(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog="For a matrix, pass e.g. --response-bytes 4,16384 --concurrency 4,16,64. "
               "Each size and concurrency pair starts fresh containers.")
    parser.add_argument("--rounds", default=3, type=int, choices=range(1, 10))
    parser.add_argument("--window-ms", dest="windowMs", default=2250, type=int,
                        help="duration of each measurement, 100..30000 ms")
    parser.add_argument("--warmup-ms", dest="warmupMs", default=500, type=int,
                        help="warmup per host, 100..10000 ms")
    parser.add_argument("--response-bytes", default="4", help="1..1048576, comma separated")
    parser.add_argument("--concurrency", default="16", help="1..64, comma separated")
    parser.add_argument("--rate", default=2000, type=int, help="fixed load in requests/s, 100..20000")
    parser.add_argument("--gatepine-image", dest="image", default="gatepine:local",
                        help="trusted, locally built GatePine image tag")
    parser.add_argument("--require-throughput", action="store_true",
                        help="also exit nonzero when any median throughput is below Nginx")
    args = parser.parse_args(argv)
    if not args.image or args.image.startswith("-"):
        parser.error("expected a locally built GatePine image tag")
    if not (100 <= args.windowMs <= 30000 and 100 <= args.warmupMs <= 10000 and 100 <= args.rate <= 20000):
        parser.error("require 100..30000 ms windows, 100..10000 ms warmup, rate 100..20000")

    def values(option, raw, maximum):
        try:
            entries = [int(v) for v in raw.split(",")]
        except ValueError:
            parser.error(f"{option} expects comma-separated integers")
        if len(set(entries)) != len(entries) or not all(1 <= v <= maximum for v in entries):
            parser.error(f"{option} expects unique values in 1..{maximum}")
        return entries

    sizes = values("--response-bytes", args.response_bytes, 1048576)
    levels = values("--concurrency", args.concurrency, 64)
    if len(sizes) * len(levels) > 16:
        parser.error("use at most 16 size and concurrency pairs")
    common = vars(args).copy()
    for key in ("response_bytes", "concurrency", "require_throughput"):
        del common[key]
    cases = [argparse.Namespace(**common, responseBytes=size, concurrency=level)
             for size, level in itertools.product(sizes, levels)]
    return cases, args.require_throughput


def main(argv=None):
    cases, require = parse_cases(argv)
    results = []
    for index, options in enumerate(cases, 1):
        print(f"[{index}/{len(cases)}] {options.responseBytes} bytes, "
              f"concurrency {options.concurrency}", file=sys.stderr, flush=True)
        result = compare(options)
        results.append(result)
        print(json.dumps({"ratio": result["ratio"], "errorFree": result["errorFree"]}),
              file=sys.stderr, flush=True)
    # Keep the original single-case payload. Never pool unlike workloads.
    report = results[0] if len(results) == 1 else {"cases": results}
    print(json.dumps(report, indent=2))
    if any(not case["errorFree"] for case in results):
        return 1
    if require and any(not case["medianAtLeastNginx"] for case in results):
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
