#!/usr/bin/env python3
"""Compare local images on a fresh Docker internal network without host ports."""
import argparse
import datetime as dt
import json
import os
from pathlib import Path
import secrets
import statistics
import subprocess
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


def summarize(output):
    summary = output["median"] = {}
    for name in ("nginx", "gatepine"):
        through = [v for v in output["throughput"] if v["host"] == name]
        fixed = [v for v in output["fixed"] if v["host"] == name]
        summary[name] = {
            "throughputRps": statistics.median(v["rps"] for v in through),
            "fixedP99Ms": statistics.median(v["latencyMs"]["p99"] for v in fixed),
            "fixedScheduledP99Ms": statistics.median(v["scheduledLatencyMs"]["p99"] for v in fixed),
            "fixedLagP99Ms": statistics.median(v["dispatchLagMs"]["p99"] for v in fixed),
            "measuredSuccess": sum(v["requests"] for v in through + fixed),
        }
    output["ratio"] = {
        key: round(summary["gatepine"][key] / summary["nginx"][key], 4)
        for key in ("throughputRps", "fixedP99Ms", "fixedScheduledP99Ms")
    }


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
        origin = launch("origin", ["-v", f"{ROOT}/origin.cjs:/origin.cjs:ro"], "node", "/origin.cjs")
        nginx = launch("nginx", ["-v", f"{ROOT}/nginx.conf:/etc/nginx/nginx.conf:ro",
                                 "--entrypoint", "nginx"], "-g", "daemon off;")
        gatepine = launch("gatepine", [
            "-e", "GATEPINE_BOOTSTRAP_TOKEN", "-e", "TOKIO_WORKER_THREADS=2",
            "-e", "GATEPINE_ADMIN=0.0.0.0:9080", "-e", "GATEPINE_DATA_DIR=/data",
        ], env={"GATEPINE_BOOTSTRAP_TOKEN": setup})
        output["nginxVersion"] = docker("exec", created["nginx"], "nginx", "-v", merge=True)
        # Track the client as a container so even a timeout is cleaned up.
        launch("client", ["-v", f"{ROOT}/client.mjs:/client.mjs:ro"], "sleep", "120")
        params = dict(vars(options), origin=origin, nginx=nginx, gatepine=gatepine, setup=setup)
        output.update(json.loads(docker("exec", "-i", created["client"], "node", "/client.mjs",
                                        stdin=json.dumps(params), timeout=60)))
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


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rounds", default=3, type=int, choices=[1, 2, 3])
    parser.add_argument("--window-ms", dest="windowMs", default=2250, type=int)
    parser.add_argument("--concurrency", default=16, type=int)
    parser.add_argument("--rate", default=2000, type=int)
    parser.add_argument("--gatepine-image", dest="image", default="gatepine:local",
                        help="trusted, locally built GatePine image tag")
    args = parser.parse_args()
    if not args.image or args.image.startswith("-"):
        parser.error("expected a locally built GatePine image tag")
    if not (100 <= args.windowMs <= 3000 and 1 <= args.concurrency <= 64 and 100 <= args.rate <= 5000):
        parser.error("require 100..3000 ms, concurrency 1..64, rate 100..5000")
    print(json.dumps(compare(args), indent=2))
