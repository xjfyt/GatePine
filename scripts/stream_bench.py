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
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import time

if __package__:
    from . import bench
    from .smoke import Admin, HOST, LOCAL, check, fetch, random_password
else:
    import bench
    from smoke import Admin, HOST, LOCAL, check, fetch, random_password

OBSERVED = "passthrough"
RAW = "raw"
PROXIES = (OBSERVED, RAW)
# Keep historical "all" campaigns comparable. Raw is an opt-in control.
MODES = ("chat", "responses", OBSERVED)
HZ = 5
MAX_EVENT = 320 * 1024
HEARTBEAT = b": ping\r\n\r\n"
DONE = b"data: [DONE]\r\n\r\n"
INPUT, OUTPUT = 11, 7
ALIAS = "stream-test"
KEY = "GATEPINE_KEY_STREAM_TEST"


def parse(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=bench.ROOT / "target/release/gatepine")
    parser.add_argument("--mode", choices=("all", *MODES, RAW), default="all",
                        help="all runs chat, responses and passthrough. Select raw to disable LLM observation.")
    timing = parser.add_mutually_exclusive_group()
    timing.add_argument("--quick", action="store_true", help="2 s, default 8 streams")
    timing.add_argument("--duration", type=int, help="short-delta phase in seconds (default 180)")
    parser.add_argument("--streams", type=int, help="concurrent streams per mode (default 32)")
    parser.add_argument("--cycles", type=int, default=1, help="successive rounds per process (1..20)")
    parser.add_argument("--head-kib", type=int, help="first delta in KiB (default AI 248, both proxy modes 60)")
    parser.add_argument("--steady", action="store_true", help="no slow readers, swap or cancellations")
    parser.add_argument("--idle", type=int, default=2, help="seconds after drain")
    parser.add_argument("--stop-rss-mib", type=int, default=256)
    parser.add_argument("--stop-open-fds", type=int, help="optional Linux descriptor ceiling")
    args = parser.parse_args(argv)
    if args.duration is None:
        args.duration = 2 if args.quick else 180
    if args.streams is None:
        args.streams = 8 if args.quick else 32
    for name, low, high in (("streams", 1, 128), ("duration", 2, 3600), ("idle", 0, 120),
                            ("cycles", 1, 20), ("stop_rss_mib", 1, 1_048_576),
                            ("stop_open_fds", 1, 1_048_576),
                            ("head_kib", 1, 63 if args.mode in ("all", *PROXIES) else 255)):
        value = getattr(args, name)
        if value is not None and not low <= value <= high:
            parser.error(f"--{name.replace('_', '-')} must be {low}..{high}")
    if args.stop_open_fds is not None and not sys.platform.startswith("linux"):
        parser.error("--stop-open-fds requires Linux /proc")
    return args


def config(port, upstream, mode, streams, swapped=False):
    route = {"id": "stream", "host": HOST, "listenerId": "http", "pathPrefix": "/"}
    cfg = {"listeners": [{"id": "http", "bind": LOCAL, "port": port, "protocol": "http"}],
           "services": [{"id": "backend", "protocol": "http", "llm": mode == OBSERVED,
                         "endpoints": [{"host": LOCAL, "port": upstream}]}],
           "routes": [route]}
    if mode in PROXIES:
        route.update(action="proxy", serviceId="backend")
    else:
        route.update(action="ai", policyIds=["local"])
        cfg["policies"] = [{"id": "local", "apiKeyEnv": KEY}]
        cfg["aiTargets"] = [{"id": "model", "provider": "openai", "task": mode,
                             "serviceId": "backend", "routeId": route["id"], "alias": ALIAS,
                             "model": "local-model", "maxConcurrency": streams}]
    if swapped:
        cfg["routes"].append({"id": "probe", "host": HOST, "listenerId": "http",
                              "pathPrefix": "/cutover", "action": "redirect", "redirect": "/after"})
    return cfg


def encoded(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode()


def request_body(mode, label):
    payload = {"model": ALIAS, "stream": True}
    if mode == "responses":
        payload["input"] = label
    else:
        payload["messages"] = [{"role": "user", "content": label}]
    return encoded(payload)


def delta(mode, content):
    if mode == "responses":
        name = "response.output_text.delta"
        event = {"type": name, "delta": content}
        return b"event: " + name.encode() + b"\r\ndata: " + encoded(event) + b"\r\n\r\n"
    event = {"choices": [{"index": 0, "delta": {"content": content}}]}
    return b"data: " + encoded(event) + b"\r\n\r\n"


def ending(mode):
    # Joining the two data lines with LF must produce a single valid document.
    if mode == "responses":
        response = {"object": "response", "status": "completed", "output": [],
                    "usage": {"input_tokens": INPUT, "output_tokens": OUTPUT}}
        return (b'event: response.completed\r\ndata: {"type":"response.completed",\r\n'
                b'data: "response":' + encoded(response) + b"}\r\n\r\n")
    usage = {"prompt_tokens": INPUT, "completion_tokens": OUTPUT, "total_tokens": INPUT + OUTPUT}
    return b'data: {"choices":[],\r\ndata: "usage":' + encoded(usage) + b"}\r\n\r\n"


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
            while True:
                pos = buf.find(separator, search)
                if pos < 0:
                    break
                end = pos + len(separator)
                check(end <= MAX_EVENT, "oversized downstream SSE event")
                frame = bytes(buf[:end])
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


def translated(frame, mode, seq, terminal=False):
    if mode == "responses":
        name = "response.completed" if terminal else "response.output_text.delta"
        prefix = b"event: " + name.encode() + b"\ndata: "
        check(frame.startswith(prefix), "wrong Responses event")
        event = json.loads(frame[len(prefix):])
        check(event["sequence_number"] == seq and event["type"] == name, "wrong event sequence")
        if not terminal:
            return event["delta"]
        response = event["response"]
        check(response["status"] == "completed" and response["model"] == ALIAS, "wrong terminal")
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
    for key, expected in (("activeStreams", 0), ("peakStreams", concurrency), ("completedStreams", done),
                          ("cancelledStreams", cancelled), ("failedStreams", 0),
                          ("usageUnknown", cancelled), ("firstContentSamples", 0 if mode == OBSERVED else count)):
        if key in llm:  # Earlier binaries do not report the split stream metrics.
            check(llm[key] == expected, f"{key}: expected {expected}, got {llm[key]}")
    keys = ("requests", "errors", "usageSamples", "inputTokens", "outputTokens", "usageUnknown",
            "completedStreams", "cancelledStreams", "failedStreams", "peakStreams", "firstContentSamples",
            "bytesIn", "bytesOut")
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


@contextlib.contextmanager
def gateway(binary, folder, port, streams, key, monitor):
    # The isolated child must receive the synthetic key even for a baseline
    # binary. Do not forward any of the caller's GatePine environment.
    env = {k: v for k, v in os.environ.items() if not k.startswith("GATEPINE_")}
    env.update({KEY: key, "GATEPINE_AI_MAX_INFLIGHT": str(streams), "RUST_LOG": "error"})
    command = [str(binary), "--data-dir", folder, "--admin", f"{LOCAL}:{port}"]
    proc = subprocess.Popen(command, cwd=folder, env=env, start_new_session=True,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        guest = Admin(port)
        deadline = time.monotonic() + 20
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
    def __init__(self, args, mode, key, proc, session, monitor):
        self.args, self.mode, self.key = args, mode, key
        self.proc, self.session, self.monitor = proc, session, monitor
        self.path = "/v1/responses" if mode == "responses" else "/v1/chat/completions"
        self.n, self.ticks = args.streams, args.duration * HZ
        self.proxy = mode in PROXIES
        self.head_kib = args.head_kib or (60 if self.proxy else 248)
        self.text = "松" + "x" * (1024 * self.head_kib - 3)
        self.head = delta(mode, self.text)
        self.cancel_tick = self.ticks * 2 // 3
        self.cancel = set() if args.steady else set(range(7, self.n, 8))
        self.slow = set() if args.steady else set(range(3, self.n, 8))
        self.revision = self.probe_bytes = 0
        self.cumulative = {"bytesIn": 0, "bytesOut": 0}
        self.mode_start = time.monotonic()

    def begin(self, cycle):
        self.cycle = self.monitor.cycle = cycle
        self.offset = (cycle - 1) * self.n
        self.traffic = {"bytesIn": 0, "bytesOut": 0}
        self.first_bytes, self.terminal_bytes = [], []
        self.tasks, self.peers, self.writers = [], {}, set()
        self.seen = [-1] * self.n
        self.samples = self.peak_rss = 0
        self.peak_fds = None
        self.phases = {}
        self.start = time.monotonic()
        self.sample_at = self.start

    def label(self, i):
        # Disjoint IDs catch late retries from a previous cycle. Equal width
        # keeps both the request size and every short delta comparable.
        return f"{self.offset + i:04d}" if self.args.cycles > 1 else str(i)

    async def origin(self, reader, writer):
        line, fields = await headers(reader)
        check(line == f"POST {self.path} HTTP/1.1".encode(), "unexpected upstream target")
        check(b"authorization" not in fields and b"x-api-key" not in fields, "unexpected credential")
        length = int(fields[b"content-length"])
        check(0 < length <= 4096, "wrong upstream body length")
        request = await reader.readexactly(length)
        body = json.loads(request)
        model = ALIAS if self.proxy else "local-model"
        check(body["model"] == model and body["stream"] is True, "unexpected upstream body")
        label = body["input"] if self.mode == "responses" else body["messages"][0]["content"]
        i = int(label) - self.offset
        check(0 <= i < self.n and label == self.label(i) and i not in self.peers,
              "unknown or retried stream")
        if self.proxy:
            check(request == request_body(self.mode, label), "changed proxy request bytes")
        self.peers[i] = (reader, writer)
        # All writers remain owned by this round. The coordinator controls
        # completion so a fast origin can never remove a stream before a sample.
        writer.write(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n"
                     b"Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
        await writer.drain()

    def accept(self, reader, writer):
        self.writers.add(writer)
        self.tasks.append(asyncio.create_task(self.origin(reader, writer)))

    def first_byte(self):
        self.first_bytes.append((time.monotonic() - self.head_start) * 1000)

    async def client(self, i):
        reader, writer = await asyncio.open_connection(LOCAL, self.port, limit=16384)
        frames = None
        try:
            if i in self.slow:
                writer.get_extra_info("socket").setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 32768)
            label = self.label(i)
            body = request_body(self.mode, label)
            self.traffic["bytesIn"] += len(body)
            auth = "" if self.proxy else f"X-API-Key: {self.key}\r\n"
            writer.write((f"POST {self.path} HTTP/1.1\r\nHost: {HOST}\r\n{auth}"
                          f"Content-Type: application/json\r\nContent-Length: {len(body)}\r\n\r\n").encode() + body)
            await writer.drain()
            line, fields = await headers(reader)
            check(line.split()[1] == b"200", f"stream {i}: HTTP {line.split()[1].decode()}")
            check(fields[b"content-type"].startswith(b"text/event-stream")
                  and fields[b"transfer-encoding"] == b"chunked", "wrong downstream response type")
            if i in self.slow:
                await asyncio.sleep(.4)
            frames = events(reader, b"\r\n\r\n" if self.proxy else b"\n\n", self.traffic,
                            self.first_byte if self.proxy else None)
            for tick in range(self.ticks + 1):
                if self.proxy and tick and tick % HZ == 0:
                    check(await frames.__anext__() == HEARTBEAT, "modified heartbeat")
                expected = f"{label}/{tick}" if tick else self.text
                frame = await frames.__anext__()
                if self.proxy:
                    check(frame == (delta(self.mode, expected) if tick else self.head), "changed proxy bytes")
                else:
                    check(translated(frame, self.mode, tick) == expected, "wrong model delta")
                del frame
                self.seen[i] = tick
                if i in self.cancel and tick == self.cancel_tick:
                    return
                if i in self.slow and tick % HZ == 1:
                    await asyncio.sleep(.35)
            if self.proxy:
                check(await frames.__anext__() == HEARTBEAT, "missing final heartbeat")
                check(await frames.__anext__() == ending(self.mode), "changed usage bytes")
            else:
                counts = translated(await frames.__anext__(), self.mode, self.ticks + 1, True)
                check(counts == (INPUT, OUTPUT), "wrong final usage")
            if self.mode != "responses":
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

    async def wait(self, predicate, phase):
        end = time.monotonic() + 20
        while True:
            self.check()
            if predicate():
                return
            check(time.monotonic() < end, f"timeout waiting for {phase}")
            await asyncio.sleep(.02)

    async def publish(self):
        cfg = config(self.port, self.upstream, self.mode, self.n, self.revision != 0)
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
            if (stats["active"] == stats["connections"]["active"] == active == slots
                    and (streams is None or phase == "admitted" or streams == active)):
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
        if sys.platform.startswith("linux"):
            point["openFds"] = bench.open_fds(self.proc.pid)
            self.peak_fds = max(self.peak_fds or 0, point["openFds"])
        print(json.dumps(point), file=sys.stderr, flush=True)
        if phase not in ("load", "cooldown"):
            self.phases[phase] = point
        self.samples += 1
        self.sample_at = time.monotonic() + (0.25 if self.args.quick else 2)
        check(rss <= self.args.stop_rss_mib, f"RSS {rss} MiB exceeds stop threshold")
        if self.args.stop_open_fds is not None:
            check(point["openFds"] <= self.args.stop_open_fds,
                  f"open FDs {point['openFds']} exceed stop threshold")
        return stats

    async def send(self, packet, indexes):
        for i in indexes:
            self.peers[i][1].write(packet)
        pending = asyncio.gather(*(self.peers[i][1].drain() for i in indexes))
        await asyncio.wait_for(pending, 10)
        self.check()

    async def run(self):
        self.admin = await asyncio.to_thread(self.session)
        if not self.revision:
            await self.publish()
        await self.sample("baseline", 0)
        all_ids = set(range(self.n))
        clients = [asyncio.create_task(self.client(i)) for i in range(self.n)]
        self.tasks.extend(clients)
        await self.wait(lambda: len(self.peers) == self.n, "simultaneous upstream requests")
        await self.sample("admitted", self.n)
        # Force UTF-8 and CRLF splits, independently of TCP coalescing.
        split = self.head.index("松".encode()) + 1
        self.head_start = time.monotonic()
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
            for i in live:
                check(tick - self.seen[i] <= 10 * HZ, f"stream {i} stalled at {self.seen[i]}")
                packet = chunk(HEARTBEAT) if tick % HZ == 0 else b""
                packet += chunk(delta(self.mode, f"{self.label(i)}/{tick}"))
                self.peers[i][1].write(packet)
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
        tail = ending(self.mode)
        split = tail.index(b"tokens") + 2
        await self.send(chunk(HEARTBEAT) + chunk(tail[:split]), live)
        rest = chunk(tail[split:]) + (b"" if self.mode == "responses" else chunk(DONE))
        self.tail_start = time.monotonic()
        await self.send(rest + b"0\r\n\r\n", live)
        for writer in self.writers:
            writer.close()
        await self.wait(lambda: all(t.done() for t in clients), "terminal frames")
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
        if self.proxy:
            def timing(samples, expected):
                check(len(samples) == expected, "wrong proxy byte timing sample count")
                return {"count": len(samples), "median": round(statistics.median(samples), 3),
                        "max": round(max(samples), 3)}
            row["proxyTiming"] = {"firstByteMs": timing(self.first_bytes, self.n),
                                  "terminalByteMs": timing(self.terminal_bytes, len(live))}
        return row

    async def serve(self, rows, version):
        timeout = self.args.duration * 2 + self.args.idle + 90
        async with await asyncio.start_server(self.accept, LOCAL, 0, backlog=256) as server:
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
        binary = args.binary.resolve(strict=True)
        result["binarySha256"] = digest(binary)
        for mode in (MODES if args.mode == "all" else (args.mode,)):
            monitor.check()
            monitor.cycle = 0
            key = random_password()
            with tempfile.TemporaryDirectory(prefix="gatepine-stream-") as folder:
                with gateway(binary, folder, unused_port(), args.streams, key, monitor) as child:
                    proc, session, version = child
                    work = Round(args, mode, key, proc, session, monitor)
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
