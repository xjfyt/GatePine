#!/usr/bin/env python3
"""HTTP/1.1 throughput or fixed-rate comparison with isolated native Rust fixtures."""
import argparse
import datetime as dt
import itertools
import json
import secrets
import statistics
import sys
import time
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT.parent))
from comparison.run import docker, ratio

RUST = "rust:1.97-bookworm"
LIMITS = ["--pull=never", "--cpus=2", "--memory=512m"]


def gateway_config(origin, policy_profile):
    config = {
        "listeners": [{"id": "web", "protocol": "http", "bind": "0.0.0.0", "port": 8080}],
        "services": [{"id": "synthetic", "protocol": "http", "preserveHost": True,
                      "endpoints": [{"host": origin, "port": 9000, "weight": 1}]}],
        "routes": [{"id": "main", "listenerId": "web", "host": "bench.test",
                    "pathPrefix": "/", "action": "proxy", "serviceId": "synthetic"}],
        "policies": [], "certificates": [],
    }
    if policy_profile == "large":
        # Reserved documentation addresses never overlap either client's Docker
        # subnet under the default bridge configuration. Keep header count well
        # below the native fixture's 128-header limit.
        deny = [f"192.0.2.{i}" for i in range(1, 33)]
        config["policies"] = [
            {"id": f"rule-{n}", "denyIps": deny,
             "requestHeaders": {f"x-bench-rule-{n}": "active"}}
            for n in range(512)
        ]
        config["routes"][0]["policyIds"] = [p["id"] for p in config["policies"][-8:]]
    return config


def configure(client, ip, origin, bootstrap, policy_profile):
    # The curl configuration, generated password and token travel only on stdin.
    def call(path, data=None, token=None):
        lines = ['header = "Content-Type: application/json"']
        if token:
            lines.append("header = " + json.dumps("Authorization: Bearer " + token))
        if path == "publish":
            # A large policy set exceeds the curl config line buffer. Stage
            # just this synthetic public payload in the disposable client.
            # The bootstrap password and authorization header stay on stdin.
            docker("exec", "-i", client, "sh", "-c", "umask 077; cat > /tmp/bench.json",
                   stdin=json.dumps(data))
            lines.append('data-binary = "@/tmp/bench.json"')
        elif data is not None:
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
    config = gateway_config(origin, policy_profile)
    reply = call("publish", {"config": config, "baseRevision": 0, "reason": "Isolated comparison"}, token)
    if reply["revision"] != 1:
        raise RuntimeError("configuration not published")
    return status["version"], lambda: call("metrics", token=token)


def summarize(report):
    rows = report["throughput"]
    values = report["median"] = {}
    report["warnings"] = []
    baseline = report.get("baseline", "nginx")
    if baseline not in ("nginx", "reference") or any(
            row["host"] not in (baseline, "gatepine") for row in rows):
        raise ValueError("unexpected comparison host")
    pairs = {}
    for host in (baseline, "gatepine"):
        samples = [s for s in rows if s["host"] == host]
        pairs[host] = {s["round"]: s["rps"] for s in samples}
        if len(pairs[host]) != len(samples):
            raise ValueError("duplicate round")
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
    if pairs[baseline].keys() != pairs["gatepine"].keys():
        raise ValueError("unpaired rounds")
    requested = report.get("parameters", {}).get("rounds")
    if requested and set(pairs[baseline]) != set(range(1, requested + 1)):
        raise ValueError("incomplete round set")
    report["ratio"] = {key: ratio(values["gatepine"][key], values[baseline][key])
                       for key in ("throughputRps", "throughputP99Ms")}
    # Keep every matched pair, including failed windows. The paired median is
    # supplemental: it must never replace the original unrounded throughput gate.
    paired = [(n, pairs["gatepine"][n], base) for n, base in sorted(pairs[baseline].items())]
    report["roundRatios"] = [{"round": n, "throughputRps": ratio(current, base)}
                             for n, current, base in paired]
    report["pairedMedianThroughputRatio"] = (
        round(statistics.median(current / base for _, current, base in paired), 4)
        if all(base > 0 for _, _, base in paired) else None)
    monitored = ["gatepineMetrics"]
    if baseline == "reference":
        monitored.append("referenceMetrics")
    report["errorFree"] = not any(report[key]["errors"] for key in monitored) and all(
        s["requests"] and s["warmupSuccess"] and not s["warmupErrors"] and not s["errors"]
        for s in rows + [report["direct"]])
    report["medianAtLeastBaseline"] = (report["errorFree"]
        and values["gatepine"]["throughputRps"] >= values[baseline]["throughputRps"] > 0)
    if baseline == "nginx":
        report["medianAtLeastNginx"] = report["medianAtLeastBaseline"]
    else:
        report["medianAtLeastReference"] = report["medianAtLeastBaseline"]


def planned(rate, milliseconds):
    return (rate * milliseconds + 999) // 1000


def summarize_fixed(report):
    """A missed deadline remains in the denominator, including on the direct path."""
    params = report["parameters"]
    baseline = report["baseline"]
    if baseline not in ("nginx", "reference") or report["direct"]["host"] != "origin":
        raise ValueError("unexpected comparison host")
    hosts = (baseline, "gatepine")
    rows = report["fixed"]
    expected = {(host, n) for host in hosts for n in range(1, params["rounds"] + 1)}
    if len(rows) != len(expected) or {(s["host"], s["round"]) for s in rows} != expected:
        raise ValueError("incomplete or duplicate fixed-rate round set")
    measured = planned(params["rate"], params["windowMs"])
    warm = planned(params["rate"], params["warmupMs"])
    warnings = report["warnings"] = []
    overloaded = False
    error_free = not any(report[h + "Metrics"]["errors"] for h in hosts if h != "nginx")
    for row in [report["direct"], *rows]:
        if (row["requests"] != measured or row["dispatched"] + row["notDispatched"] != measured
                or row["warmupSuccess"] + row["warmupErrors"] != warm
                or row["errors"] != row["ioErrors"] + row["incorrectReplies"] + row["notDispatched"]
                or row["warmupErrors"] != sum(row[key] for key in (
                    "warmupIoErrors", "warmupIncorrectReplies", "warmupNotDispatched"))):
            raise ValueError("fixed-rate count mismatch")
        for field, count in (("latencyMs", measured - row["errors"]),
                             ("scheduledLatencyMs", measured - row["errors"]),
                             ("dispatchLagMs", row["dispatched"])):
            if count < 0 or (row[field]["p99"] is None) != (count == 0):
                raise ValueError("inconsistent fixed-rate percentile")
        label = f'{row["host"]} round {row.get("round", "direct")}'
        row["overloaded"] = bool(
            row["notDispatched"] or row["warmupNotDispatched"]
            or row["ms"] * 10 > params["windowMs"] * 11
            or row["warmupMs"] * 10 > params["warmupMs"] * 11)
        if row["overloaded"]:
            overloaded = True
            warnings.append(f"{label} missed slots or exceeded a window by more than 10%")
        if (row["dispatchLagMs"]["p99"] or 0) > 1:
            warnings.append(f"{label} dispatch P99 above 1 ms. Check client scheduling.")
        if row["errors"] or row["warmupErrors"]:
            error_free = False

    values = report["median"] = {}
    for host in hosts:
        samples = [s for s in rows if s["host"] == host]
        totals = values[host] = {
            "fixedRps": statistics.median(s["rps"] for s in samples),
            "bodyMiBps": statistics.median(s["bodyMiBps"] for s in samples),
            "measuredSuccess": sum(s["requests"] - s["errors"] for s in samples),
            "measuredErrors": sum(s["errors"] for s in samples),
            "notDispatched": sum(s["notDispatched"] for s in samples),
            "warmupErrors": sum(s["warmupErrors"] for s in samples),
            "originConnectionsAdded": sum(s["originConnectionsAdded"] for s in samples),
        }
        for name, field in (("fixedP99Ms", "latencyMs"),
                            ("fixedScheduledP99Ms", "scheduledLatencyMs"),
                            ("fixedLagP99Ms", "dispatchLagMs")):
            tails = [s[field]["p99"] for s in samples]
            totals[name] = None if None in tails else statistics.median(tails)
    report["ratio"] = {key: ratio(values["gatepine"][key], values[baseline][key])
                       for key in ("fixedRps", "fixedP99Ms", "fixedScheduledP99Ms", "fixedLagP99Ms")}
    report["errorFree"] = error_free
    report["overloaded"] = overloaded
    # Compare twice the median in integer microseconds, including for even rounds.
    # The rounded display ratio must never turn a near miss into a pass.
    current, base = (values[h]["fixedScheduledP99Ms"] for h in ("gatepine", baseline))
    report["fixedP99WithinLimit"] = (
        error_free and not overloaded and current is not None and base is not None and base > 0
        and round(current * 2000) * 5 <= round(base * 2000) * 6)


def affinity(args, role):
    if not args.pin_cpus:
        return LIMITS
    cpu = args.pin_cpus[0 if role == "client" else 2 if role == "origin" else 1]
    return ["--pull=never", "--cpus=1", "--memory=512m", f"--cpuset-cpus={cpu}"]


def compare(args, size, concurrency, images, volume):
    tag = "gp-native-" + secrets.token_hex(7)
    workers = 1 if args.pin_cpus else 2
    scratch = tempfile.TemporaryDirectory(prefix="gp-place-")
    network = docker("network", "create", "--internal", tag)
    names, ips = {}, {}
    baseline = "reference" if args.reference_image else "nginx"
    report = {"start": dt.datetime.now(dt.timezone.utc).isoformat(), "images": images,
              "baseline": baseline, "baselineImage": args.reference_image or args.nginx_image,
              "gatepineImage": args.gatepine_image,
              "parameters": {"policyProfile": args.policy_profile, "responseBytes": size,
                             "concurrency": concurrency, "rounds": args.rounds,
                             "warmupMs": args.warmup_ms, "windowMs": args.window_ms},
              "limits": {"cpus": workers, "memoryMiB": 512, "pinCpus": args.pin_cpus}, "throughput": []}
    mode = "throughput"
    if args.rate is not None:
        mode = "fixed"
        report["mode"] = mode
        report["parameters"].update(rate=args.rate, maxDispatchLagMs=100)
        report[mode] = report.pop("throughput")

    def launch(name, image, flags, *command, env=None):
        names[name] = docker("run", "-d", *affinity(args, name), "--network", network, "--network-alias", name,
                             "--label", "gatepine.native=" + tag, "--name", tag + "-" + name,
                             *flags, images[image]["Id"], *command, extra_env=env)
        ips[name] = docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}",
                           names[name])

    def measure(host):
        port = 9000 if host == "origin" else 8080
        rate = () if args.rate is None else (str(args.rate),)
        result = docker("exec", names["client"], "/bench/load", "client", f"{ips[host]}:{port}",
                        f"{ips['origin']}:9001", str(size), str(concurrency), str(args.warmup_ms),
                        str(args.window_ms), *rate,
                        timeout=(args.warmup_ms + args.window_ms) // 1000 + 45)
        return {"host": host, **json.loads(result)}

    try:
        fixtures = ["-v", volume + ":/bench:ro"]
        launch("origin", args.rust_image, fixtures, "/bench/load", "origin", "0.0.0.0:9000", "0.0.0.0:9001", str(size))
        gateways = {"gatepine": args.gatepine_image}
        if args.reference_image:
            gateways[baseline] = args.reference_image
        else:
            config = ROOT.parent / "comparison" / "nginx.conf"
            if args.pin_cpus:
                template = config.read_text()
                if template.count("worker_processes 2;") != 1:
                    raise RuntimeError("cannot determine Nginx worker count")
                config = Path(scratch.name) / "nginx.conf"
                config.write_text(template.replace("worker_processes 2;", "worker_processes 1;"))
            launch("nginx", args.nginx_image, ["-v", f"{config}:/etc/nginx/nginx.conf:ro",
                   "--entrypoint", "nginx"], "-g", "daemon off;")
            report["nginxVersion"] = docker("exec", names["nginx"], "nginx", "-v", merge=True)
        bootstrap = {}
        for host, image in gateways.items():
            bootstrap[host] = secrets.token_urlsafe(24)
            launch(host, image, ["-e", f"TOKIO_WORKER_THREADS={workers}",
                   "-e", "GATEPINE_ADMIN=0.0.0.0:9080", "-e", "GATEPINE_DATA_DIR=/data",
                   "-e", "GATEPINE_BOOTSTRAP_TOKEN"], env={"GATEPINE_BOOTSTRAP_TOKEN": bootstrap[host]})
        launch("client", args.rust_image, fixtures, "sleep", "infinity")
        metrics = {}
        for host in gateways:
            version, metrics[host] = configure(names["client"], ips[host], ips["origin"],
                                               bootstrap[host], args.policy_profile)
            report["version" if host == "gatepine" else "referenceVersion"] = version
        report["direct"] = measure("origin")
        for n in range(args.rounds):
            for host in (("gatepine", baseline) if n % 2 else (baseline, "gatepine")):
                row = {"round": n + 1, **measure(host)}
                report[mode].append(row)
                print(json.dumps(row), file=sys.stderr, flush=True)
        for host, read in metrics.items():
            snapshot = read()
            report[host + "Metrics"] = {key: snapshot[key] for key in ("requests", "errors", "rssBytes")}
        if mode == "fixed":
            summarize_fixed(report)
        else:
            summarize(report)
        return report
    finally:
        try:
            owned = docker("ps", "-aq", "--filter", "label=gatepine.native=" + tag).split()
            if owned:
                docker("rm", "-f", "-v", *owned, timeout=30)
        finally:
            scratch.cleanup()
            docker("network", "rm", network)


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gatepine-image", default="gatepine:local")
    parser.add_argument("--rust-image", default=RUST, help="local Rust image with rustc, curl and a POSIX shell")
    parser.add_argument("--nginx-image", default="nginx:alpine", help="local Nginx baseline")
    parser.add_argument("--pin-cpus", metavar="CLIENT,PROXY,ORIGIN",
                        help="bind roles to three different logical CPUs with one worker per proxy")
    parser.add_argument("--reference-image", help="locally built GatePine baseline instead of Nginx")
    parser.add_argument("--policy-profile", choices=("none", "large"), default="none",
                        help="large: enable 8 of 512 policies on both GatePine revisions")
    parser.add_argument("--window-ms", type=int, default=2250)
    parser.add_argument("--warmup-ms", type=int, default=500)
    parser.add_argument("--rounds", type=int, choices=range(1, 10), default=3)
    parser.add_argument("--response-bytes", default="4", help="1..1048576, comma separated")
    parser.add_argument("--concurrency", default="16", help="1..64, comma separated")
    parser.add_argument("--require-throughput", action="store_true")
    parser.add_argument("--rate", type=int,
                        help="fixed arrivals/s across all lanes (100..20000) instead of saturation")
    parser.add_argument("--require-p99", action="store_true",
                        help="require fixed scheduled P99 median <= 1.2x baseline")
    args = parser.parse_args(argv)
    if args.pin_cpus is not None:
        cpus = args.pin_cpus.split(",")
        if len(cpus) != 3 or any(not n.isascii() or not n.isdigit() or len(n)>5 for n in cpus):
            parser.error("pin-cpus requires three distinct non-negative logical CPU indices")
        args.pin_cpus = list(map(int, cpus))
        if len(set(args.pin_cpus)) != 3:
            parser.error("pin-cpus requires three distinct logical CPU indices")
    if args.policy_profile != "none" and not args.reference_image:
        parser.error("--policy-profile large requires --reference-image")
    if any(not name.strip() or name.startswith("-") for name in
           (args.gatepine_image, args.reference_image, args.nginx_image, args.rust_image) if name is not None):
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
    if args.rate is not None:
        if not 100 <= args.rate <= 20000:
            parser.error("--rate requires 100..20000 total arrivals/s")
        if args.require_throughput:
            parser.error("--require-throughput applies only to saturation")
        if planned(args.rate, min(args.warmup_ms, args.window_ms)) < max(levels):
            parser.error("both warmup and measured windows need at least one slot per lane")
    elif args.require_p99:
        parser.error("--require-p99 requires --rate")
    return args, sizes, levels


def main():
    args, sizes, levels = parse_args(sys.argv[1:])
    images = {}
    for name in (args.rust_image, args.reference_image or args.nginx_image, args.gatepine_image):
        meta = json.loads(docker("image", "inspect", name))[0]
        images[name] = {k: meta[k] for k in ("Id", "Architecture", "Os")}
    volume = docker("volume", "create", "gp-load-" + secrets.token_hex(8))
    try:
        docker("run", "--rm", *LIMITS, "--label", "gatepine.build=" + volume,
               "--network", "none", "-v", volume + ":/bench",
               "-v", f"{ROOT}/load.rs:/load.rs:ro", images[args.rust_image]["Id"], "rustc", "-O",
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
    if args.rate is not None:
        return int(any(not r["errorFree"] or r["overloaded"]
                       or args.require_p99 and not r["fixedP99WithinLimit"] for r in cases))
    return int(any(not r["errorFree"] or args.require_throughput and not r["medianAtLeastBaseline"]
                   for r in cases))


if __name__ == "__main__":
    sys.exit(main())
