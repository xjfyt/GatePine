#!/usr/bin/env python3
"""Isolated, bounded GatePine SSE lifetime checks. Python 3.9+, no external services."""
import argparse
import asyncio
import contextlib
import hashlib
import http.client
import json
import os
from pathlib import Path
import platform
import re
import shutil
import signal
import socket
import ssl
import statistics
import subprocess
import sys
import tempfile
import time

if __package__:
    from . import bench
    from .smoke import Admin, HOST, LOCAL, check, fetch, make_cert, random_password
else:
    import bench
    from smoke import Admin, HOST, LOCAL, check, fetch, make_cert, random_password

OBSERVED = "passthrough"
RAW = "raw"
PROXIES = (OBSERVED, RAW)
WALK = "松林小径穿过河谷，沿岸有三座木桥。🌲 午后转晴，适合步行。🥾 "
PROXY_HEADS = {
    "utf8": WALK,
    "unicode": WALK,
    "escaped": '松林站的记录写着 "已完成"，文件路径为 C:\\reports\\daily.json。\n',
}
# Keep historical "all" campaigns comparable. Extra controls are opt-in.
MODES = ("chat", "responses", OBSERVED)
# Only the translated AI routes and the unobserved control can prove every
# stream's outcome above the passive observer pool's 128-slot limit.
SCALE_MODES = ("chat", "responses", RAW)
STANDARD_LIMIT = 128
WAVE = 64
DRIVER_LIMIT_MIB = 512
CALLS = ("tools-args", "tools-snapshot")
TOOLS = ("tools-text", *CALLS)
RESPONSES = ("responses", *TOOLS)
ARG_BYTES = 63 * 1024
SNAPSHOT_BYTES = 248 * 1024
ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
ITEM = "response.output_item."
ARGS = "response.function_call_arguments."
HZ = 5
MAX_EVENT = 320 * 1024
HEARTBEAT = b": ping\r\n\r\n"
DONE = b"data: [DONE]\r\n\r\n"
INPUT, OUTPUT = 11, 7
ALIAS = "stream-test"
KEY = "GATEPINE_KEY_STREAM_TEST"
HTTP1 = "http/1.1"


def parse(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=bench.ROOT / "target/release/gatepine")
    parser.add_argument("--mode", choices=("all", *MODES, RAW, "tools", *TOOLS), default="all",
                        help="all runs chat, responses and passthrough. raw disables LLM observation. "
                             "tools compares responses, tools-text, tools-args and tools-snapshot.")
    timing = parser.add_mutually_exclusive_group()
    timing.add_argument("--quick", action="store_true", help="2 s, default 8 streams")
    timing.add_argument("--duration", type=int, help="short-delta phase in seconds (default 180)")
    parser.add_argument("--streams", type=int,
                        help="1..128 per mode (default 32). Explicit chat, responses or raw: 1..512.")
    parser.add_argument("--cycles", type=int, default=1, help="successive rounds per process (1..20)")
    parser.add_argument("--upstream-tls", action="store_true", default=argparse.SUPPRESS,
                        help="HTTPS to the loopback origin only. Requires openssl, SNI and HTTP/1.1 ALPN.")
    parser.add_argument("--head-kib", type=int, help="first delta in KiB (default text 248, proxy 60, arguments 1)")
    parser.add_argument("--proxy-head", choices=PROXY_HEADS, default=argparse.SUPPRESS,
                        help="raw or passthrough only. Budget the content after JSON escaping. "
                             "unicode uses ASCII escapes for Chinese text and emoji surrogate pairs.")
    parser.add_argument("--steady", action="store_true", help="no slow readers, swap or cancellations")
    parser.add_argument("--idle", type=int, default=2, help="seconds after drain")
    parser.add_argument("--stop-rss-mib", type=int, default=256,
                        help="Gateway sample ceiling, also VmHWM on Linux above 128 streams (default 256).")
    parser.add_argument("--stop-open-fds", type=int, help="optional Linux descriptor ceiling")
    args = parser.parse_args(argv)
    if hasattr(args, "proxy_head") and args.mode not in PROXIES:
        parser.error("--proxy-head requires --mode raw or --mode passthrough")
    if args.duration is None:
        args.duration = 2 if args.quick else 180
    if args.streams is None:
        args.streams = 8 if args.quick else 32
    max_head = 63 if args.mode in ("all", *PROXIES) else 255
    if args.mode in ("tools", *CALLS):
        max_head = (ARG_BYTES - 3 * HZ * args.duration - 2) // 1024
    maximum = 512 if args.mode in SCALE_MODES else STANDARD_LIMIT
    for name, low, high in (("streams", 1, maximum), ("duration", 2, 3600), ("idle", 0, 120),
                            ("cycles", 1, 20), ("stop_rss_mib", 1, 1_048_576),
                            ("stop_open_fds", 1, 1_048_576),
                            ("head_kib", 1, max_head)):
        value = getattr(args, name)
        if value is not None and not low <= value <= high:
            parser.error(f"--{name.replace('_', '-')} must be {low}..{high}")
    if args.stop_open_fds is not None and not sys.platform.startswith("linux"):
        parser.error("--stop-open-fds requires Linux /proc")
    return args


def modes(mode):
    return {"all": MODES, "tools": RESPONSES}.get(mode, (mode,))


def descriptor_budget(streams):
    # The driver is both the client and the origin. The gateway also needs
    # two sockets per live stream. Leave room for the runtime and controls.
    return streams * 2 + 128


def scale_plan(streams):
    import resource

    soft, _ = resource.getrlimit(resource.RLIMIT_NOFILE)
    needed = descriptor_budget(streams)
    check(soft == resource.RLIM_INFINITY or soft >= needed,
          f"RLIMIT_NOFILE {soft} too low for {streams} streams, need at least {needed} per process")
    return {"admissionBatchSize": WAVE, "requestedBacklog": max(256, streams),
            "fdBudgetPerProcess": needed, "driverRssLimitMiB": DRIVER_LIMIT_MIB,
            "openFilesSoftLimit": None if soft == resource.RLIM_INFINITY else soft}


def config(port, upstream, mode, streams, swapped=False, *, upstream_tls=False):
    route = {"id": "stream", "host": HOST, "listenerId": "http", "pathPrefix": "/"}
    cfg = {"listeners": [{"id": "http", "bind": LOCAL, "port": port, "protocol": "http"}],
           "services": [{"id": "backend", "protocol": "http", "llm": mode == OBSERVED,
                         "endpoints": [{"host": LOCAL, "port": upstream}]}],
           "routes": [route]}
    if upstream_tls:
        cfg["services"][0]["protocol"] = "https"
    if mode in PROXIES:
        route.update(action="proxy", serviceId="backend")
    else:
        route.update(action="ai", policyIds=["local"])
        cfg["policies"] = [{"id": "local", "apiKeyEnv": KEY}]
        task = "responses" if mode in RESPONSES else mode
        cfg["aiTargets"] = [{"id": "model", "provider": "openai", "task": task,
                             "serviceId": "backend", "routeId": route["id"], "alias": ALIAS,
                             "model": "local-model", "maxConcurrency": streams}]
        if mode in TOOLS:
            cfg["aiTargets"][0]["capabilities"] = ["stream", "tools"]
    if swapped:
        cfg["routes"].append({"id": "probe", "host": HOST, "listenerId": "http",
                              "pathPrefix": "/cutover", "action": "redirect", "redirect": "/after"})
    return cfg


def encoded(value, *, ensure_ascii=False):
    return json.dumps(value, ensure_ascii=ensure_ascii, separators=(",", ":")).encode()


def proxy_text(pattern, size):
    # Count complete JSON-escaped units excluding the enclosing quotes.
    unit = PROXY_HEADS[pattern]
    count, tail = divmod(size, len(encoded(unit, ensure_ascii=pattern == "unicode")) - 2)
    return unit * count + "x" * tail


def tool_request():
    prop = {"type": "string", "description": "d" * (60 * 1024)}
    schema = {"type": "object", "properties": {"value": prop}, "required": ["value"]}
    return {"tools": [{"type": "function", "name": "echo", "parameters": schema}],
            "tool_choice": "auto", "parallel_tool_calls": False}


def request_body(mode, label):
    payload = {"model": ALIAS, "stream": True}
    if mode in RESPONSES:
        payload["input"] = label
        if mode in TOOLS:
            payload.update(tool_request())
    else:
        payload["messages"] = [{"role": "user", "content": label}]
    return encoded(payload)


def named(kind, **fields):
    event = {"type": kind, **fields}
    return b"event: " + kind.encode() + b"\r\ndata: " + encoded(event) + b"\r\n\r\n"


def delta(mode, content, *, ensure_ascii=False):
    if mode in CALLS:
        return named(ARGS + "delta", output_index=0, item_id="provider-item", delta=content)
    if mode in RESPONSES:
        return named("response.output_text.delta", delta=content)
    event = {"choices": [{"index": 0, "delta": {"content": content}}]}
    return b"data: " + encoded(event, ensure_ascii=ensure_ascii) + b"\r\n\r\n"


def ending(mode, item=None):
    # Joining the two data lines with LF must produce a single valid document.
    if mode in RESPONSES:
        response = {"object": "response", "status": "completed", "output": [item] if item else []}
        if mode == "tools-snapshot":
            response["provider_private"] = ""
        response["usage"] = {"input_tokens": INPUT, "output_tokens": OUTPUT}
        tail = (b'event: response.completed\r\ndata: {"type":"response.completed",\r\n'
                b'data: "response":' + encoded(response) + b"}\r\n\r\n")
        if mode == "tools-snapshot":
            marker = b'"provider_private":"'
            pos = tail.index(marker) + len(marker)
            tail = tail[:pos] + b"p" * (SNAPSHOT_BYTES - len(tail)) + tail[pos:]
        return tail
    usage = {"prompt_tokens": INPUT, "completion_tokens": OUTPUT, "total_tokens": INPUT + OUTPUT}
    return b'data: {"choices":[],\r\ndata: "usage":' + encoded(usage) + b"}\r\n\r\n"


def short_delta(mode, label, tick):
    if mode not in CALLS:
        return f"{label}/{tick}"
    # Exactly three JSON-safe bytes at 5 Hz fit the argument budget for an hour.
    # For a given tick each stream is distinct, and vice versa (2,560 IDs, 18,000 ticks).
    code = (int(label) << 6) ^ tick
    return ALPHABET[code >> 12] + ALPHABET[(code >> 6) & 63] + ALPHABET[code & 63]


def call_item(args="", nonce=None):
    return {"type": "function_call", "name": "echo", "arguments": args,
            "status": "completed" if args else "in_progress",
            "id": f"fc_{nonce}_0" if nonce else "provider-item",
            "call_id": f"call_{nonce}_0" if nonce else "provider-call"}


def chunk(data):
    return b"%x\r\n" % len(data) + data + b"\r\n"


async def headers(reader):
    first, *lines = (await reader.readuntil(b"\r\n\r\n"))[:-4].split(b"\r\n")
    return first, {k.lower(): v.strip() for k, v in (line.split(b":", 1) for line in lines)}


async def events(reader, separator, traffic=None, first_byte=None):
    """Read only our known HTTP/1.1 chunked fixture, retaining at most one event plus 16 KiB."""
    buf = bytearray()
    while True:
        size = int(await reader.readuntil(b"\r\n"), 16)
        check(0 <= size <= 1024 * 1024, "invalid response chunk size")
        left = size
        while left:
            piece = await reader.readexactly(1 if first_byte is not None else min(16384, left))
            if first_byte is not None:
                first_byte()
                first_byte = None
            left -= len(piece)
            search = max(0, len(buf) - len(separator) + 1)
            buf.extend(piece)
            del piece
            while True:
                pos = buf.find(separator, search)
                if pos < 0:
                    break
                end = pos + len(separator)
                check(end <= MAX_EVENT, "oversized downstream SSE event")
                frame = bytes(buf) if end == len(buf) else bytes(buf[:end])
                del buf[:end]
                if traffic is not None:
                    traffic["bytesOut"] += end
                yield frame
                del frame
                search = 0
            check(len(buf) <= MAX_EVENT, "unterminated downstream SSE event")
        check(await reader.readexactly(2) == b"\r\n", "invalid HTTP chunk boundary")
        if size == 0:
            check(not buf, "truncated SSE event")
            return


def response_event(frame, name, seq):
    prefix = b"event: " + name.encode() + b"\ndata: "
    check(frame.startswith(prefix), "wrong Responses event")
    event = json.loads(frame[len(prefix):])
    check(event["sequence_number"] == seq and event["type"] == name, "wrong event sequence")
    return event


def call_event(frame, name, seq):
    event = response_event(frame, name, seq)
    check(event["output_index"] == 0, "wrong function index")
    return event


def added(frame, nonces):
    item = call_event(frame, ITEM + "added", 0)["item"]
    match = re.fullmatch(r"fc_([0-9a-f]{32})_0", item["id"])
    check(match is not None, "expected a local function ID")
    nonce = match[1]
    check(item == call_item(nonce=nonce), "wrong initial function item")
    check(nonce not in nonces, "reused function ID")
    nonces.add(nonce)
    return nonce


def argument(frame, seq, nonce, expected, done=False):
    event = call_event(frame, ARGS + ("done" if done else "delta"), seq)
    check(event["item_id"] == f"fc_{nonce}_0", "changed argument item ID")
    if done:
        check(event["name"] == "echo" and event["arguments"] == expected, "wrong argument snapshot")
    else:
        check(event["delta"] == expected, "wrong argument fragment")


def translated(frame, mode, seq, terminal=False, item=None):
    if mode in RESPONSES:
        name = "response.completed" if terminal else "response.output_text.delta"
        event = response_event(frame, name, seq)
        if not terminal:
            return event["delta"]
        response = event["response"]
        check(response["status"] == "completed" and response["model"] == ALIAS, "wrong terminal")
        if mode in TOOLS:
            check(response["tools"] == [{"type": "function", "name": "echo"}]
                  and response["tool_choice"] == "auto" and response["parallel_tool_calls"] is False,
                  "wrong tool summary")
            check("provider_private" not in response, "unexpected private snapshot data")
            check(response["output"] == ([item] if item else []), "wrong completed output")
            if mode in CALLS:
                check(item and response["id"] == "resp_" + item["id"][3:-2], "wrong response ID")
        usage = response["usage"]
        return usage["input_tokens"], usage["output_tokens"]
    check(frame.startswith(b"data: "), "unexpected Chat event")
    event = json.loads(frame[6:])
    check(event["model"] == ALIAS, "wrong Chat alias")
    if not terminal:
        check(len(event["choices"]) == 1, "wrong number of Chat deltas")
        return event["choices"][0]["delta"]["content"]
    check(event["choices"] == [], "expected Chat usage")
    return event["usage"]["prompt_tokens"], event["usage"]["completion_tokens"]


def no_observation(metrics):
    check("llm" not in metrics and "ai" not in metrics, "unexpected model metrics for raw proxy")


def accounting(metrics, mode, count, cancelled, swapped, cycle=1, traffic=None, probe_bytes=0):
    # Monotonic counters carry across rounds. The peak is simultaneous, not additive.
    concurrency = count
    count *= cycle
    cancelled *= cycle
    done = count - cancelled
    check(metrics["requests"] == count + int(swapped) * cycle and metrics["errors"] == cancelled,
          "unexpected gateway request/error totals")
    check(metrics["active"] == metrics["connections"]["active"] == 0, "incomplete drain")
    if traffic is not None:
        for key in ("bytesIn", "bytesOut"):
            expected = traffic[key] + (probe_bytes if key == "bytesOut" else 0)
            check(metrics[key] == expected, f"gateway {key}: expected {expected}, got {metrics[key]}")
    if mode == RAW:
        no_observation(metrics)
        return None
    llm = metrics["llm"]
    check(llm["streams"] == count, "wrong stream count")
    rows = [llm]
    if mode != OBSERVED:
        target, = metrics["ai"]["targets"]
        check(target["active"] == target["limited"] == 0, "deployment still active or limited")
        rows.append(target)
    for row in rows:
        for key, expected in (("requests", count), ("errors", cancelled), ("usageSamples", done),
                              ("inputTokens", done * INPUT), ("outputTokens", done * OUTPUT)):
            check(row[key] == expected, f"{key}: expected {expected}, got {row[key]}")
    if traffic is not None:
        for key in ("bytesIn", "bytesOut"):
            expected = traffic[key]
            check(llm[key] == expected, f"LLM {key}: expected {expected}, got {llm[key]}")
    strict = mode in TOOLS or concurrency > STANDARD_LIMIT
    for key, expected in (("activeStreams", 0), ("peakStreams", concurrency), ("completedStreams", done),
                          ("cancelledStreams", cancelled), ("failedStreams", 0),
                          ("usageUnknown", cancelled), ("firstContentSamples", 0 if mode == OBSERVED else count)):
        if key in llm or strict:  # Earlier binaries do not report the split stream metrics.
            check(llm.get(key) == expected, f"{key}: expected {expected}, got {llm.get(key)}")
    if strict:
        coverage = llm.get("usageCoverage")
        check(coverage is not None and abs(coverage - done / count) < 1e-9, "incorrect usage coverage")
    keys = ("requests", "errors", "usageSamples", "inputTokens", "outputTokens", "usageUnknown",
            "completedStreams", "cancelledStreams", "failedStreams", "peakStreams", "firstContentSamples",
            "bytesIn", "bytesOut")
    if mode in RESPONSES or concurrency > STANDARD_LIMIT:
        keys += ("firstContentMs", "firstContentP50Ms", "firstContentP95Ms", "usageCoverage")
    return {k: llm[k] for k in keys if k in llm}


def summary(rows):
    def window(values):
        if values is None:
            return None
        early = statistics.median(values[1:4])
        late = statistics.median(values[-3:])
        return {"earlyMedian": early, "lateMedian": late, "delta": round(late - early, 3)}

    rss = [row["phases"]["idle"]["rssMiB"] for row in rows]
    fds = [row["phases"]["idle"].get("openFds") for row in rows]
    if None in fds:
        fds = None
    # Skip startup, compare disjoint windows, and never infer a leak from RSS alone.
    trend = {"rssMiB": window(rss), "openFds": window(fds)} if len(rows) >= 7 else None
    return {"mode": rows[0]["mode"], "cycles": len(rows), "idleRssMiB": rss, "idleOpenFds": fds,
            "peakSampledRssMiB": max(row["peakSampledRssMiB"] for row in rows),
            "peakOpenFds": max(row["peakOpenFds"] for row in rows) if fds else None,
            "postWarmup": trend}


def process_cost(pid):
    """Cumulative counters for one Linux process, shared across its cycles."""
    metrics = {}
    directory = Path("/proc") / str(pid)
    try:
        # Field 2 (comm) may contain spaces and parentheses. Split after it.
        fields = (directory / "stat").read_bytes().rsplit(b")", 1)[1].split()
        ticks = int(fields[11]) + int(fields[12])
        metrics["processCpuSeconds"] = round(ticks / os.sysconf("SC_CLK_TCK"), 6)
    except (IndexError, OSError, ValueError, ZeroDivisionError):
        pass
    try:
        for row in (directory / "status").read_bytes().splitlines():
            if row.startswith(b"VmHWM:"):
                metrics["processHighWaterMiB"] = round(int(row.split()[1]) / 1024, 3)
                break
    except (IndexError, OSError, ValueError):
        pass
    return metrics


def driver_memory():
    """Separate the fixture's RSS from the gateway and optional bounded cgroup."""
    values = {"driverRssMiB": bench.memory(os.getpid())}
    if sys.platform.startswith("linux"):
        # Only use the visible root of a private, limited v2 hierarchy. Avoid
        # attributing host-wide totals to a process in a nested host cgroup.
        with contextlib.suppress(OSError, ValueError):
            if "0::/" in Path("/proc/self/cgroup").read_text().splitlines():
                root = Path("/sys/fs/cgroup")
                limit = int((root / "memory.max").read_text())
                current = int((root / "memory.current").read_text())
                if limit > 0 and current >= 0:
                    values["cgroupMiB"] = round(current / 1048576, 3)
                    values["cgroupLimitMiB"] = round(limit / 1048576, 3)
    return values


def origin_tls(folder):
    """Load one ephemeral identity per mode and discard private files before spawning GatePine."""
    executable = shutil.which("openssl")
    check(executable, "--upstream-tls requires openssl on PATH")
    check(ssl.HAS_ALPN and ssl.HAS_SNI, "--upstream-tls requires Python SSL with ALPN and SNI")
    ca = Path(folder).resolve() / "upstream-ca.pem"
    try:
        with tempfile.TemporaryDirectory(dir=folder, prefix="issuer-") as issued:
            root = Path(issued)
            # The regular fixture issues a DNS certificate. AI routes forbid
            # overriding serverName, so sign its CSR for the IP literal only.
            make_cert(root, executable)
            extension = root / "ip.cnf"
            extension.write_text(f"""[ip]
subjectAltName = IP:{LOCAL}
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid,issuer
""", encoding="ascii")
            leaf = root / "ip.crt"
            subprocess.run([executable, "x509", "-req", "-in", root / "test.csr",
                            "-CA", root / "root.ca", "-CAkey", root / "ca.key", "-set_serial", "2",
                            "-days", "2", "-sha256", "-extfile", extension, "-extensions", "ip", "-out", leaf],
                           check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=30)
            server = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            server.load_cert_chain(leaf, root / "test.key")
            (root / "root.ca").replace(ca)
    except (OSError, subprocess.SubprocessError) as exc:
        raise RuntimeError("failed to generate temporary upstream TLS certificate") from exc

    def name(sock, sni, _):
        sock.fixture_sni = sni
        if sni is not None:
            return ssl.ALERT_DESCRIPTION_UNRECOGNIZED_NAME

    server.minimum_version = ssl.TLSVersion.TLSv1_2
    server.set_alpn_protocols([HTTP1])
    server.set_servername_callback(name)
    return server, ca


def handshake(writer):
    peer = writer.get_extra_info("peername")
    check(peer and peer[0] == LOCAL, "unexpected upstream peer")
    tls = writer.get_extra_info("ssl_object")
    check(tls is not None and tls.server_side, "missing upstream TLS")
    check(getattr(tls, "fixture_sni", None) is None, "unexpected DNS SNI for upstream IP")
    check(tls.selected_alpn_protocol() == HTTP1, "expected upstream ALPN http/1.1")
    version = tls.version()
    check(version in ("TLSv1.2", "TLSv1.3"), "unexpected upstream TLS version")
    return version


@contextlib.contextmanager
def gateway(binary, folder, port, streams, key, monitor, *, upstream_ca=None):
    # The isolated child must receive the synthetic key even for a baseline
    # binary. Do not forward any of the caller's GatePine environment.
    env = {k: v for k, v in os.environ.items() if not k.startswith("GATEPINE_")}
    env.update({KEY: key, "GATEPINE_AI_MAX_INFLIGHT": str(streams), "RUST_LOG": "error"})
    if upstream_ca is not None:
        env["GATEPINE_UPSTREAM_CA"] = str(upstream_ca)
    command = [str(binary), "--data-dir", folder, "--admin", f"{LOCAL}:{port}"]
    proc = subprocess.Popen(command, cwd=folder, env=env, start_new_session=True,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        guest = Admin(port)
        deadline = time.monotonic() + (45 if streams > STANDARD_LIMIT else 20)
        while True:
            monitor.check()
            check(proc.poll() is None, "gateway exited during startup")
            try:
                initial = guest.call("/status")
                break
            except (OSError, http.client.HTTPException):
                if time.monotonic() > deadline:
                    raise TimeoutError("gateway startup timeout")
                time.sleep(.05)
        check(not initial["initialized"], "expected a fresh temporary gateway")
        password = random_password()
        admin = guest.session("streambench", password, "admin", bootstrap=True)
        login = time.monotonic()

        def session():
            nonlocal admin, login
            # A 20-cycle mode can outlast the 12-hour session. Renew between
            # rounds, never while measuring a live stream.
            if time.monotonic() - login >= 8 * 3600:
                admin = guest.session("streambench", password, "admin")
                login = time.monotonic()
            return admin

        yield proc, session, initial["version"]
    finally:
        if proc.poll() is None:
            proc.send_signal(signal.SIGINT)
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
                raise TimeoutError("gateway shutdown timeout")


class Round:
    def __init__(self, args, mode, key, proc, session, monitor, *, tls=None):
        self.args, self.mode, self.key = args, mode, key
        self.proc, self.session, self.monitor = proc, session, monitor
        check(getattr(args, "upstream_tls", False) == (tls is not None), "upstream TLS setup mismatch")
        self.tls = tls
        self.path = "/v1/responses" if mode in RESPONSES else "/v1/chat/completions"
        self.n, self.ticks = args.streams, args.duration * HZ
        self.scaled = self.n > STANDARD_LIMIT
        self.label_width = max(4, len(str(self.n * args.cycles - 1))) if args.cycles > 1 else 0
        self.proxy = mode in PROXIES
        self.call = mode in CALLS
        self.nonces = set()
        self.head_kib = args.head_kib or (1 if self.call else 60 if self.proxy else 248)
        if hasattr(args, "proxy_head"):
            self.text = proxy_text(args.proxy_head, 1024 * self.head_kib)
        else:
            prefix = '{"value":"松' if self.call else "松"
            self.text = prefix + "x" * (1024 * self.head_kib - len(prefix.encode()))
        if self.call:
            size = 1024 * self.head_kib + 3 * self.ticks + 2
            padding = ARG_BYTES - size if mode == "tools-snapshot" else 0
            self.close_args = "z" * padding + '"}'
            self.argument_bytes = size + padding
        ascii_head = getattr(args, "proxy_head", None) == "unicode"
        self.head = delta(mode, self.text, ensure_ascii=ascii_head)
        # Split the JSON surrogate pair for 🌲 or the UTF-8 bytes of 松.
        self.head_split = self.head.index(br"\udf32") if ascii_head else self.head.index("松".encode()) + 1
        if self.proxy:
            check(len(self.head) == len(delta(mode, "")) + 1024 * self.head_kib, "wrong proxy head size")
        self.cancel_tick = self.ticks * 2 // 3
        self.cancel = set() if args.steady else set(range(7, self.n, 8))
        self.slow = set() if args.steady else set(range(3, self.n, 8))
        self.revision = self.probe_bytes = 0
        self.cumulative = {"bytesIn": 0, "bytesOut": 0}
        self.mode_start = time.monotonic()

    def begin(self, cycle):
        self.cycle = self.monitor.cycle = cycle
        self.offset = (cycle - 1) * self.n
        # Disjoint, fixed-width multi-round IDs catch retries from previous
        # cycles without increasing payload size at the 10,000th stream.
        self.labels = [str(self.offset + i).zfill(self.label_width) for i in range(self.n)]
        self.head_ready = asyncio.Event() if self.scaled else None
        self.traffic = {"bytesIn": 0, "bytesOut": 0}
        self.first_bytes, self.terminal_bytes = [], []
        self.snapshots = 0
        self.tasks, self.peers, self.writers = [], {}, set()
        self.tls_versions = {}
        self.seen = [-1] * self.n
        self.samples = self.peak_rss = 0
        self.peak_fds = None
        self.peak_driver_rss = 0
        self.max_gateway_hwm = self.max_driver_hwm = 0
        self.peak_driver_fds = None
        self.phases = {}
        self.start = time.monotonic()
        self.sample_at = self.start

    async def origin(self, reader, writer):
        if self.tls is not None:
            version = handshake(writer)
            self.tls_versions[version] = self.tls_versions.get(version, 0) + 1
        line, fields = await headers(reader)
        check(line == f"POST {self.path} HTTP/1.1".encode(), "unexpected upstream target")
        if self.tls is not None:
            check(fields.get(b"host") == f"{LOCAL}:{self.upstream}".encode(), "wrong TLS upstream Host")
        check(b"authorization" not in fields and b"x-api-key" not in fields, "unexpected credential")
        length = int(fields[b"content-length"])
        check(0 < length <= (65536 if self.mode in TOOLS else 4096), "wrong upstream body length")
        request = await reader.readexactly(length)
        body = json.loads(request)
        model = ALIAS if self.proxy else "local-model"
        check(body["model"] == model and body["stream"] is True, "unexpected upstream body")
        label = body["input"] if self.mode in RESPONSES else body["messages"][0]["content"]
        i = int(label) - self.offset
        check(0 <= i < self.n and label == self.labels[i] and i not in self.peers,
              "unknown or retried stream")
        if self.proxy:
            check(request == request_body(self.mode, label), "changed proxy request bytes")
        elif self.mode in TOOLS:
            check(body == dict(tool_request(), model=model, stream=True, store=False, input=label),
                  "changed upstream tool request")
        self.peers[i] = (reader, writer)
        # All writers remain owned by this round. The coordinator controls
        # completion so a fast origin can never remove a stream before a sample.
        writer.write(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n"
                     b"Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
        await writer.drain()

    def accept(self, reader, writer):
        self.writers.add(writer)
        self.tasks.append(asyncio.create_task(self.origin(reader, writer)))

    async def close_tls(self, *, abort=False):
        # Abort any accepted streams still open on a failed cycle.
        # Once clients have validated the full HTTP body or cancelled, a peer
        # reset during TLS teardown must not be mistaken for a missing event.
        if abort:
            for writer in self.writers:
                writer.transport.abort()
        pending = asyncio.gather(*(writer.wait_closed() for writer in self.writers),
                                 return_exceptions=True)
        try:
            results = await asyncio.wait_for(pending, 5)
        except asyncio.TimeoutError as exc:
            if not abort:
                raise TimeoutError("upstream TLS shutdown timeout") from exc
        else:
            if not abort:
                for result in results:
                    if result is not None and not isinstance(result, (ConnectionResetError, BrokenPipeError)):
                        raise result
        self.writers.clear()

    def first_byte(self):
        self.first_bytes.append((time.monotonic() - self.head_start) * 1000)

    async def client(self, i):
        reader, writer = await asyncio.open_connection(LOCAL, self.port, limit=16384)
        frames = None
        try:
            if i in self.slow:
                writer.get_extra_info("socket").setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 32768)
            label = self.labels[i]
            body = request_body(self.mode, label)
            self.traffic["bytesIn"] += len(body)
            auth = "" if self.proxy else f"X-API-Key: {self.key}\r\n"
            writer.write((f"POST {self.path} HTTP/1.1\r\nHost: {HOST}\r\n{auth}"
                          f"Content-Type: application/json\r\nContent-Length: {len(body)}\r\n\r\n").encode() + body)
            del body
            await writer.drain()
            line, fields = await headers(reader)
            check(line.split()[1] == b"200", f"stream {i}: HTTP {line.split()[1].decode()}")
            check(fields[b"content-type"].startswith(b"text/event-stream")
                  and fields[b"transfer-encoding"] == b"chunked", "wrong downstream response type")
            if i in self.slow:
                if self.head_ready is not None:
                    await self.head_ready.wait()
                await asyncio.sleep(.4)
            frames = events(reader, b"\r\n\r\n" if self.proxy else b"\n\n", self.traffic,
                            self.first_byte if self.proxy else None)
            if self.call:
                nonce = added(await frames.__anext__(), self.nonces)
            for tick in range(self.ticks + 1):
                if self.proxy and tick and tick % HZ == 0:
                    check(await frames.__anext__() == HEARTBEAT, "modified heartbeat")
                expected = short_delta(self.mode, label, tick) if tick else self.text
                frame = await frames.__anext__()
                if self.proxy:
                    check(frame == (delta(self.mode, expected) if tick else self.head), "changed proxy bytes")
                elif self.call:
                    argument(frame, tick + 1, nonce, expected)
                else:
                    check(translated(frame, self.mode, tick) == expected, "wrong model delta")
                del frame
                if tick == 0 and self.mode in RESPONSES:
                    self.first_byte()
                self.seen[i] = tick
                if i in self.cancel and tick == self.cancel_tick:
                    return
                if i in self.slow and tick % HZ == 1:
                    await asyncio.sleep(.35)
            if self.proxy:
                check(await frames.__anext__() == HEARTBEAT, "missing final heartbeat")
                check(await frames.__anext__() == ending(self.mode), "changed usage bytes")
            else:
                item, seq = None, self.ticks + 1
                if self.call:
                    argument(await frames.__anext__(), seq + 1, nonce, self.close_args)
                    item = call_item(self.arguments(label), nonce)
                    argument(await frames.__anext__(), seq + 2, nonce, item["arguments"], done=True)
                    event = call_event(await frames.__anext__(), ITEM + "done", seq + 3)
                    check(event["item"] == item, "wrong completed function item")
                    del event
                    self.snapshots += 1
                    seq += 4
                counts = translated(await frames.__anext__(), self.mode, seq, True, item)
                check(counts == (INPUT, OUTPUT), "wrong final usage")
            if self.mode in RESPONSES:
                self.terminal_bytes.append((time.monotonic() - self.tail_start) * 1000)
            else:
                check(await frames.__anext__() == (DONE if self.proxy else b"data: [DONE]\n\n"), "missing DONE")
                if self.proxy:
                    self.terminal_bytes.append((time.monotonic() - self.tail_start) * 1000)
            async for _ in frames:
                raise AssertionError("data after terminal event")
        except StopAsyncIteration as exc:
            raise AssertionError(f"early EOF for stream {i} at tick {self.seen[i]}") from exc
        finally:
            writer.close()
            if frames is not None:
                await frames.aclose()

    def check(self):
        self.monitor.check()
        check(self.proc.poll() is None, "gateway exited under load")
        for task in self.tasks:
            if task.done():
                task.result()

    async def wait(self, predicate, phase, end=None):
        if end is None:
            end = time.monotonic() + 20
        while True:
            self.check()
            if predicate():
                return
            check(time.monotonic() < end, f"timeout waiting for {phase}")
            await asyncio.sleep(.02)

    async def publish(self):
        cfg = config(self.port, self.upstream, self.mode, self.n, self.revision != 0,
                     upstream_tls=self.tls is not None)
        location = "/after" if self.cycle % 2 else "/other"
        if self.revision:
            cfg["routes"][1]["redirect"] = location
        result = await asyncio.to_thread(self.admin.call, "/publish", {
            "baseRevision": self.revision, "reason": "Local SSE lifetime fixture",
            "config": cfg,
        })
        self.revision += 1
        check(result["revision"] == self.revision, "publication mismatch")
        if self.revision > 1:
            fields, data = await asyncio.to_thread(fetch, self.port, "/cutover", 307)
            check(fields["Location"] == location, "new route not effective")
            self.probe_bytes += len(data)

    async def sample(self, phase, active):
        self.check()
        # Last-byte/close notifications can race with a metrics snapshot.
        end = time.monotonic() + 5
        while True:
            stats = await asyncio.to_thread(self.admin.call, "/metrics")
            if self.mode == RAW:
                no_observation(stats)
            streams = stats.get("llm", {}).get("activeStreams")
            slots = active if self.proxy else stats["ai"]["targets"][0]["active"]
            admitting = phase in ("admitted", "admitting")
            if self.scaled and not self.proxy and not admitting and phase != "baseline":
                check(streams is not None, "missing activeStreams in scaled AI run")
            if (stats["active"] == stats["connections"]["active"] == active == slots
                    and (streams is None or admitting or streams == active)):
                break
            self.check()
            check(time.monotonic() < end, f"wrong active counts at {phase}, expected {active}")
            await asyncio.sleep(.04)
        rss = bench.memory(self.proc.pid)
        self.peak_rss = max(self.peak_rss, rss)
        point = {"mode": self.mode, "phase": phase, "revision": self.revision, "cycle": self.cycle,
                 "elapsedSeconds": round(time.monotonic() - self.start, 3),
                 "modeElapsedSeconds": round(time.monotonic() - self.mode_start, 3),
                 "rssMiB": rss, "active": stats["active"],
                 "bytesIn": stats["bytesIn"], "bytesOut": stats["bytesOut"]}
        if streams is not None:
            point["activeStreams"] = streams
        if self.scaled or self.args.mode in ("tools", *TOOLS):
            point.update(driver_memory())
            self.peak_driver_rss = max(self.peak_driver_rss, point["driverRssMiB"])
        if sys.platform.startswith("linux"):
            point.update(process_cost(self.proc.pid))
            point["openFds"] = bench.open_fds(self.proc.pid)
            self.peak_fds = max(self.peak_fds or 0, point["openFds"])
            if self.scaled:
                point["driverOpenFds"] = bench.open_fds(os.getpid())
                self.peak_driver_fds = max(self.peak_driver_fds or 0, point["driverOpenFds"])
                high = process_cost(os.getpid()).get("processHighWaterMiB")
                if high is not None:
                    point["driverHighWaterMiB"] = high
        print(json.dumps(point), file=sys.stderr, flush=True)
        if phase not in ("admitting", "load", "cooldown"):
            self.phases[phase] = point
        self.samples += 1
        self.sample_at = time.monotonic() + (0.25 if self.args.quick else 2)
        check(rss <= self.args.stop_rss_mib, f"RSS {rss} MiB exceeds stop threshold")
        if self.args.stop_open_fds is not None:
            check(point["openFds"] <= self.args.stop_open_fds,
                  f"open FDs {point['openFds']} exceed stop threshold")
        if self.scaled:
            check(self.peak_driver_rss <= DRIVER_LIMIT_MIB,
                  f"driver RSS {self.peak_driver_rss} MiB exceeds stop threshold")
            if self.peak_driver_fds is not None:
                check(self.peak_driver_fds <= descriptor_budget(self.n),
                      f"driver open FDs {self.peak_driver_fds} exceed stop threshold")
                # Sampling after a large delta can miss allocations that have
                # already been returned. Compare the kernel's high water as
                # well. Both counters include earlier cycles in this process.
                gateway = point.get("processHighWaterMiB", 0)
                driver = point.get("driverHighWaterMiB", 0)
                check(gateway > 0 and driver > 0, "missing VmHWM in scaled Linux run")
                self.max_gateway_hwm = max(self.max_gateway_hwm, gateway)
                self.max_driver_hwm = max(self.max_driver_hwm, driver)
                check(gateway <= self.args.stop_rss_mib,
                      f"gateway VmHWM {gateway} MiB exceeds stop threshold")
                check(driver <= DRIVER_LIMIT_MIB,
                      f"driver VmHWM {driver} MiB exceeds stop threshold")
        return stats

    async def admit(self):
        # Stagger only the connects. Keep every origin open until all N requests
        # are live and the simultaneous admission sample has been collected.
        clients = []
        size = WAVE if self.scaled else self.n
        deadline = time.monotonic() + (45 if self.scaled else 20)
        for start in range(0, self.n, size):
            end = min(start + size, self.n)
            group = [asyncio.create_task(self.client(i)) for i in range(start, end)]
            clients.extend(group)
            self.tasks.extend(group)
            await self.wait(lambda: len(self.peers) == end, "simultaneous upstream requests", deadline)
            if end < self.n:
                await self.sample("admitting", end)
        snapshot = await self.sample("admitted", self.n)
        if self.tls is not None:
            self.pool_keys = snapshot.get("upstreamPools", {}).get("registered", 0)
            check(self.pool_keys > 0, "no registered HTTPS pool at admission")
            check(sum(self.tls_versions.values()) == self.n, "wrong upstream TLS handshake count")
        return clients

    async def send_waves(self, packet, indexes):
        # Each writer receives each piece before we advance to the next piece.
        # Bound the driver's pending drain tasks even for the 512-way split.
        ids = tuple(indexes)
        for start in range(0, len(ids), WAVE):
            group = ids[start:start + WAVE]
            for i in group:
                self.peers[i][1].write(packet)
            await asyncio.gather(*(self.peers[i][1].drain() for i in group))
            self.check()

    async def send(self, packet, indexes):
        if self.scaled:
            await asyncio.wait_for(self.send_waves(packet, indexes), 10)
            return
        for i in indexes:
            self.peers[i][1].write(packet)
        pending = asyncio.gather(*(self.peers[i][1].drain() for i in indexes))
        await asyncio.wait_for(pending, 10)
        self.check()

    def arguments(self, label):
        # Reconstruct once at the tail. Keep no history of observed fragments.
        short = "".join(short_delta(self.mode, label, t) for t in range(1, self.ticks + 1))
        return self.text + short + self.close_args

    async def send_snapshots(self, live):
        close = chunk(delta(self.mode, self.close_args))
        rest = None
        for i in live:
            item = call_item(self.arguments(self.labels[i]))
            args = named(ARGS + "done", output_index=0, item_id=item["id"],
                         name=item["name"], arguments=item["arguments"])
            done = named(ITEM + "done", output_index=0, item=item)
            tail = ending(self.mode, item)
            split = tail.index(b'"input_tokens"') + len(b'"input_to')
            check(rest is None or rest == tail[split:], "inconsistent terminal suffix")
            rest = tail[split:]
            self.peers[i][1].writelines((close, chunk(args), chunk(done),
                                         chunk(HEARTBEAT), chunk(tail[:split])))
        await asyncio.wait_for(asyncio.gather(*(self.peers[i][1].drain() for i in live)), 10)
        await self.wait(lambda: self.snapshots == len(live), "argument and item snapshots")
        await self.sample("partialTerminal", len(live))
        return chunk(rest)

    async def run(self):
        self.admin = await asyncio.to_thread(self.session)
        if not self.revision:
            await self.publish()
        await self.sample("baseline", 0)
        all_ids = set(range(self.n))
        clients = await self.admit()
        if self.call:
            await self.send(chunk(named(ITEM + "added", output_index=0, item=call_item())), all_ids)
            await self.wait(lambda: len(self.nonces) == self.offset + self.n, "initial function items")
            await self.sample("toolAdded", self.n)
        # Force character and CRLF splits independently of TCP coalescing.
        split = self.head_split
        self.head_start = time.monotonic()
        if self.head_ready is not None:
            self.head_ready.set()
        await self.send(chunk(self.head[:split]), all_ids)
        end = len(self.head) - 8
        for start in range(split, end, 16384):
            await self.send(chunk(self.head[start:min(start + 16384, end)]), all_ids)
        await self.sample("partialHead", self.n)
        await self.send(chunk(self.head[end:-1]), all_ids)
        await self.send(chunk(self.head[-1:]), all_ids)
        await self.wait(lambda: min(self.seen) == 0, "first complete delta on every client")
        await self.sample("head", self.n)
        started = deadline = time.monotonic()
        live = all_ids
        for tick in range(1, self.ticks + 1):
            deadline = max(time.monotonic(), deadline + 1 / HZ)
            await asyncio.sleep(max(0, deadline - time.monotonic()))
            self.check()
            heartbeat = chunk(HEARTBEAT) if tick % HZ == 0 else b""
            for posted, i in enumerate(live, 1):
                check(tick - self.seen[i] <= 10 * HZ, f"stream {i} stalled at {self.seen[i]}")
                packet = heartbeat + chunk(delta(self.mode, short_delta(self.mode, self.labels[i], tick)))
                self.peers[i][1].write(packet)
                if self.scaled and posted % WAVE == 0:
                    await asyncio.sleep(0)
            if tick in (self.ticks // 2, self.cancel_tick - 1, self.cancel_tick, self.ticks):
                await self.wait(lambda: all(self.seen[i] == tick for i in live), f"delta {tick}")
                if tick == self.ticks // 2:
                    await self.sample("midpoint", len(live))
                    if not self.args.steady:
                        await self.publish()
                if tick == self.cancel_tick - 1:
                    await self.sample("beforeCancel", len(live))
                if tick == self.cancel_tick:
                    live = all_ids - self.cancel
                    await self.wait(lambda: all(self.peers[i][0].at_eof() or self.peers[i][0].exception()
                                                for i in self.cancel), "upstream cancellation")
                    await self.sample("afterCancel", len(live))
            elif time.monotonic() >= self.sample_at:
                await self.sample("load", len(live))
        elapsed = time.monotonic() - started
        await self.sample("beforeTerminal", len(live))
        if self.call:
            rest = await self.send_snapshots(live)
        else:
            tail = ending(self.mode)
            split = tail.index(b"tokens") + 2
            await self.send(chunk(HEARTBEAT) + chunk(tail[:split]), live)
            rest = chunk(tail[split:]) + (b"" if self.mode in RESPONSES else chunk(DONE))
        self.tail_start = time.monotonic()
        await self.send(rest + b"0\r\n\r\n", live)
        for writer in self.writers:
            writer.close()
        await self.wait(lambda: all(t.done() for t in clients), "terminal frames")
        if self.tls is not None:
            check(len(self.writers) == self.n and sum(self.tls_versions.values()) == self.n,
                  "unexpected extra upstream TLS connection")
            await self.close_tls()
        await self.sample("drained", 0)
        end_idle = time.monotonic() + self.args.idle
        while time.monotonic() < end_idle:
            await asyncio.sleep(min(.25, end_idle - time.monotonic()))
            self.check()
            if time.monotonic() >= self.sample_at:
                await self.sample("cooldown", 0)
        final = await self.sample("idle", 0)
        check((await asyncio.to_thread(self.admin.call, "/config"))["revision"] == self.revision,
              "final revision mismatch")
        for key, value in self.traffic.items():
            self.cumulative[key] += value
        totals = accounting(final, self.mode, self.n, len(self.cancel), not self.args.steady,
                            self.cycle, self.cumulative, self.probe_bytes)
        row = {"mode": self.mode, "cycle": self.cycle, "traffic": self.traffic,
               "headKiB": self.head_kib, "streams": self.n,
               "slowReaders": len(self.slow), "cancelled": len(self.cancel), "completed": len(live),
               "shortDeltasPerCompletedStream": self.ticks, "shortDeltaSeconds": round(elapsed, 3),
               "samples": self.samples, "peakSampledRssMiB": self.peak_rss, "peakOpenFds": self.peak_fds,
               "phases": self.phases, "llm": totals, "revision": self.revision}
        if self.tls is not None:
            row["upstreamTls"] = {"alpn": HTTP1, "handshakes": sum(self.tls_versions.values()),
                                  "versions": self.tls_versions, "registeredPoolKeys": self.pool_keys}
        if self.scaled:
            row.update(peakSampledDriverRssMiB=self.peak_driver_rss, peakDriverOpenFds=self.peak_driver_fds)
            if sys.platform.startswith("linux"):
                row.update(maxProcessHighWaterMiB=self.max_gateway_hwm, maxDriverHighWaterMiB=self.max_driver_hwm)
        if self.proxy or self.mode in RESPONSES:
            def timing(samples, expected):
                check(len(samples) == expected, "wrong timing sample count")
                return {"count": len(samples), "median": round(statistics.median(samples), 3),
                        "max": round(max(samples), 3)}
            if self.proxy:
                row["proxyTiming"] = {"firstByteMs": timing(self.first_bytes, self.n),
                                      "terminalByteMs": timing(self.terminal_bytes, len(live))}
            else:
                row["responseTiming"] = {"firstContentMs": timing(self.first_bytes, self.n),
                                         "terminalEventMs": timing(self.terminal_bytes, len(live))}
        if self.call:
            row["argumentBytesPerCompletedStream"] = self.argument_bytes
        return row

    async def serve(self, rows, version):
        timeout = self.args.duration * 2 + self.args.idle + (120 if self.scaled else 90)
        options = {"ssl": self.tls, "ssl_handshake_timeout": 10} if self.tls is not None else {}
        async with await asyncio.start_server(self.accept, LOCAL, 0, backlog=max(256, self.n), **options) as server:
            self.upstream = server.sockets[0].getsockname()[1]
            self.port = unused_port()
            for cycle in range(1, self.args.cycles + 1):
                self.begin(cycle)
                try:
                    row = await asyncio.wait_for(self.run(), timeout)
                    rows.append(dict(row, version=version))
                finally:
                    for task in self.tasks:
                        task.cancel()
                    if self.tls is not None and self.writers:
                        await self.close_tls(abort=True)
                    else:
                        for writer in self.writers:
                            writer.close()
                    await asyncio.gather(*self.tasks, return_exceptions=True)
                    self.tasks.clear()
                    self.peers.clear()
                    self.writers.clear()


def unused_port():
    with socket.socket() as probe:
        probe.bind((LOCAL, 0))
        return probe.getsockname()[1]


def digest(binary):
    sha = hashlib.sha256()
    with binary.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            sha.update(block)
    return sha.hexdigest()


def cli():
    args = parse()
    monitor = bench.Monitor(args)
    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, monitor.interrupt)
    result = {"ok": False, "platform": platform.system(), "arch": platform.machine(),
              "workers": os.environ.get("TOKIO_WORKER_THREADS"), "python": platform.python_version(),
              "parameters": {k: v for k, v in vars(args).items() if k != "binary"},
              "runs": [], "summaries": []}
    mode = args.mode
    try:
        if args.streams > STANDARD_LIMIT:
            result["scale"] = scale_plan(args.streams)
        binary = args.binary.resolve(strict=True)
        result["binarySha256"] = digest(binary)
        for mode in modes(args.mode):
            monitor.check()
            monitor.cycle = 0
            key = random_password()
            with tempfile.TemporaryDirectory(prefix="gatepine-stream-") as folder:
                tls, ca = origin_tls(folder) if getattr(args, "upstream_tls", False) else (None, None)
                monitor.check()
                with gateway(binary, folder, unused_port(), args.streams, key, monitor, upstream_ca=ca) as child:
                    proc, session, version = child
                    work = Round(args, mode, key, proc, session, monitor, tls=tls)
                    asyncio.run(work.serve(result["runs"], version))
                    result["summaries"].append(summary(result["runs"][-args.cycles:]))
        monitor.check()
        result["ok"] = True
    except Exception as exc:
        result.update(mode=mode, cycle=monitor.cycle, error=f"{type(exc).__name__}: {exc}")
    print(json.dumps(result, ensure_ascii=False, indent=2))
    if monitor.signal:
        return 128 + monitor.signal
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(cli())
