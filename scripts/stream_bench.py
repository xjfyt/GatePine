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

RAW = "passthrough"
MODES = ("chat", "responses", RAW)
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
    parser.add_argument("--mode", choices=("all", *MODES), default="all")
    timing = parser.add_mutually_exclusive_group()
    timing.add_argument("--quick", action="store_true", help="2 s, default 8 streams")
    timing.add_argument("--duration", type=int, help="short-delta phase in seconds (default 180)")
    parser.add_argument("--streams", type=int, help="concurrent streams per mode (default 32)")
    parser.add_argument("--head-kib", type=int, help="first delta in KiB (default AI 248, raw 60)")
    parser.add_argument("--steady", action="store_true", help="no slow readers, swap or cancellations")
    parser.add_argument("--idle", type=int, default=2, help="seconds after drain")
    parser.add_argument("--stop-rss-mib", type=int, default=256)
    args = parser.parse_args(argv)
    if args.duration is None:
        args.duration = 2 if args.quick else 180
    if args.streams is None:
        args.streams = 8 if args.quick else 32
    for name, low, high in (("streams", 1, 128), ("duration", 2, 3600), ("idle", 0, 120),
                            ("stop_rss_mib", 1, 1_048_576),
                            ("head_kib", 1, 63 if args.mode in ("all", RAW) else 255)):
        value = getattr(args, name)
        if value is not None and not low <= value <= high:
            parser.error(f"--{name.replace('_', '-')} must be {low}..{high}")
    return args


def config(port, upstream, mode, streams, swapped=False):
    route = {"id": "stream", "host": HOST, "listenerId": "http", "pathPrefix": "/"}
    cfg = {"listeners": [{"id": "http", "bind": LOCAL, "port": port, "protocol": "http"}],
           "services": [{"id": "backend", "protocol": "http", "llm": mode == RAW,
                         "endpoints": [{"host": LOCAL, "port": upstream}]}],
           "routes": [route]}
    if mode == RAW:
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


async def events(reader, separator):
    """Read only our known HTTP/1.1 chunked fixture, retaining at most one event plus 16 KiB."""
    buf = bytearray()
    while True:
        size = int(await reader.readuntil(b"\r\n"), 16)
        check(0 <= size <= 1024 * 1024, "invalid response chunk size")
        left = size
        while left:
            piece = await reader.readexactly(min(16384, left))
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


def accounting(metrics, mode, count, cancelled, swapped):
    done = count - cancelled
    check(metrics["requests"] == count + int(swapped) and metrics["errors"] == cancelled,
          "unexpected gateway request/error totals")
    check(metrics["active"] == metrics["connections"]["active"] == 0, "incomplete drain")
    llm = metrics["llm"]
    check(llm["streams"] == count, "wrong stream count")
    rows = [llm]
    if mode != RAW:
        target, = metrics["ai"]["targets"]
        check(target["active"] == target["limited"] == 0, "deployment still active or limited")
        rows.append(target)
    for row in rows:
        for key, expected in (("requests", count), ("errors", cancelled), ("usageSamples", done),
                              ("inputTokens", done * INPUT), ("outputTokens", done * OUTPUT)):
            check(row[key] == expected, f"{key}: expected {expected}, got {row[key]}")
    for key, expected in (("activeStreams", 0), ("peakStreams", count), ("completedStreams", done),
                          ("cancelledStreams", cancelled), ("failedStreams", 0),
                          ("usageUnknown", cancelled), ("firstContentSamples", 0 if mode == RAW else count)):
        if key in llm:  # Earlier binaries do not report the split stream metrics.
            check(llm[key] == expected, f"{key}: expected {expected}, got {llm[key]}")
    keys = ("requests", "errors", "usageSamples", "inputTokens", "outputTokens", "usageUnknown",
            "completedStreams", "cancelledStreams", "failedStreams", "peakStreams", "firstContentSamples")
    return {k: llm[k] for k in keys if k in llm}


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
        admin = guest.session("streambench", random_password(), "admin", bootstrap=True)
        yield proc, admin, initial["version"]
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
    def __init__(self, args, mode, key, proc, admin, monitor):
        self.args, self.mode, self.key = args, mode, key
        self.proc, self.admin, self.monitor = proc, admin, monitor
        self.path = "/v1/responses" if mode == "responses" else "/v1/chat/completions"
        self.n, self.ticks = args.streams, args.duration * HZ
        self.head_kib = args.head_kib or (60 if mode == RAW else 248)
        self.text = "松" + "x" * (1024 * self.head_kib - 3)
        self.head = delta(mode, self.text)
        self.cancel_tick = self.ticks * 2 // 3
        self.cancel = set() if args.steady else set(range(7, self.n, 8))
        self.slow = set() if args.steady else set(range(3, self.n, 8))
        self.tasks, self.peers, self.writers = [], {}, set()
        self.seen = [-1] * self.n
        self.revision = self.samples = self.peak_rss = 0
        self.peak_fds = None
        self.phases = {}
        self.start = time.monotonic()
        self.sample_at = self.start

    async def origin(self, reader, writer):
        line, fields = await headers(reader)
        check(line == f"POST {self.path} HTTP/1.1".encode(), "unexpected upstream target")
        check(b"authorization" not in fields and b"x-api-key" not in fields, "unexpected credential")
        length = int(fields[b"content-length"])
        check(0 < length <= 4096, "wrong upstream body length")
        body = json.loads(await reader.readexactly(length))
        model = ALIAS if self.mode == RAW else "local-model"
        check(body["model"] == model and body["stream"] is True, "unexpected upstream body")
        i = int(body["input"] if self.mode == "responses" else body["messages"][0]["content"])
        check(0 <= i < self.n and i not in self.peers, "unknown or retried stream")
        self.peers[i] = (reader, writer)
        # All writers remain owned by this round. The coordinator controls
        # completion so a fast origin can never remove a stream before a sample.
        writer.write(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n"
                     b"Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
        await writer.drain()

    def accept(self, reader, writer):
        self.writers.add(writer)
        self.tasks.append(asyncio.create_task(self.origin(reader, writer)))

    async def client(self, i):
        reader, writer = await asyncio.open_connection(LOCAL, self.port, limit=16384)
        try:
            if i in self.slow:
                writer.get_extra_info("socket").setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 32768)
            payload = {"model": ALIAS, "stream": True}
            if self.mode == "responses":
                payload["input"] = str(i)
            else:
                payload["messages"] = [{"role": "user", "content": str(i)}]
            body = encoded(payload)
            auth = "" if self.mode == RAW else f"X-API-Key: {self.key}\r\n"
            writer.write((f"POST {self.path} HTTP/1.1\r\nHost: {HOST}\r\n{auth}"
                          f"Content-Type: application/json\r\nContent-Length: {len(body)}\r\n\r\n").encode() + body)
            await writer.drain()
            line, fields = await headers(reader)
            check(line.split()[1] == b"200", f"stream {i}: HTTP {line.split()[1].decode()}")
            check(fields[b"content-type"].startswith(b"text/event-stream")
                  and fields[b"transfer-encoding"] == b"chunked", "wrong downstream response type")
            if i in self.slow:
                await asyncio.sleep(.4)
            raw = self.mode == RAW
            frames = events(reader, b"\r\n\r\n" if raw else b"\n\n")
            for tick in range(self.ticks + 1):
                if raw and tick and tick % HZ == 0:
                    check(await frames.__anext__() == HEARTBEAT, "modified heartbeat")
                expected = f"{i}/{tick}" if tick else self.text
                frame = await frames.__anext__()
                if raw:
                    check(frame == (delta(RAW, expected) if tick else self.head), "changed proxy bytes")
                else:
                    check(translated(frame, self.mode, tick) == expected, "wrong model delta")
                del frame
                self.seen[i] = tick
                if i in self.cancel and tick == self.cancel_tick:
                    return
                if i in self.slow and tick % HZ == 1:
                    await asyncio.sleep(.35)
            if raw:
                check(await frames.__anext__() == HEARTBEAT, "missing final heartbeat")
                check(await frames.__anext__() == ending(RAW), "changed usage bytes")
            else:
                counts = translated(await frames.__anext__(), self.mode, self.ticks + 1, True)
                check(counts == (INPUT, OUTPUT), "wrong final usage")
            if self.mode != "responses":
                check(await frames.__anext__() == (DONE if raw else b"data: [DONE]\n\n"), "missing DONE")
            async for _ in frames:
                raise AssertionError("data after terminal event")
        except StopAsyncIteration as exc:
            raise AssertionError(f"early EOF for stream {i} at tick {self.seen[i]}") from exc
        finally:
            writer.close()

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
        result = await asyncio.to_thread(self.admin.call, "/publish", {
            "baseRevision": self.revision, "reason": "Local SSE lifetime fixture",
            "config": config(self.port, self.upstream, self.mode, self.n, self.revision != 0),
        })
        self.revision += 1
        check(result["revision"] == self.revision, "publication mismatch")
        if self.revision == 2:
            fields, _ = await asyncio.to_thread(fetch, self.port, "/cutover", 307)
            check(fields["Location"] == "/after", "new route not effective")

    async def sample(self, phase, active):
        self.check()
        # Last-byte/close notifications can race with a metrics snapshot.
        end = time.monotonic() + 5
        while True:
            stats = await asyncio.to_thread(self.admin.call, "/metrics")
            streams = stats.get("llm", {}).get("activeStreams")
            slots = stats["ai"]["targets"][0]["active"] if self.mode != RAW else active
            if (stats["active"] == stats["connections"]["active"] == active == slots
                    and (streams is None or phase == "admitted" or streams == active)):
                break
            self.check()
            check(time.monotonic() < end, f"wrong active counts at {phase}, expected {active}")
            await asyncio.sleep(.04)
        rss = bench.memory(self.proc.pid)
        self.peak_rss = max(self.peak_rss, rss)
        point = {"mode": self.mode, "phase": phase, "revision": self.revision,
                 "elapsedSeconds": round(time.monotonic() - self.start, 3),
                 "rssMiB": rss, "active": stats["active"]}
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
        return stats

    async def send(self, packet, indexes):
        for i in indexes:
            self.peers[i][1].write(packet)
        pending = asyncio.gather(*(self.peers[i][1].drain() for i in indexes))
        await asyncio.wait_for(pending, 10)
        self.check()

    async def run(self):
        await self.publish()
        await self.sample("baseline", 0)
        all_ids = set(range(self.n))
        clients = [asyncio.create_task(self.client(i)) for i in range(self.n)]
        self.tasks.extend(clients)
        await self.wait(lambda: len(self.peers) == self.n, "simultaneous upstream requests")
        await self.sample("admitted", self.n)
        # Force UTF-8 and CRLF splits, independently of TCP coalescing.
        split = self.head.index("松".encode()) + 1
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
                packet += chunk(delta(self.mode, f"{i}/{tick}"))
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
        totals = accounting(final, self.mode, self.n, len(self.cancel), not self.args.steady)
        return {"mode": self.mode, "headKiB": self.head_kib, "streams": self.n,
                "slowReaders": len(self.slow), "cancelled": len(self.cancel), "completed": len(live),
                "shortDeltasPerCompletedStream": self.ticks, "shortDeltaSeconds": round(elapsed, 3),
                "samples": self.samples, "peakSampledRssMiB": self.peak_rss, "peakOpenFds": self.peak_fds,
                "phases": self.phases, "llm": totals, "revision": self.revision}

    async def serve(self):
        async with await asyncio.start_server(self.accept, LOCAL, 0, backlog=256) as server:
            self.upstream = server.sockets[0].getsockname()[1]
            self.port = unused_port()
            try:
                return await self.run()
            finally:
                server.close()
                for task in self.tasks:
                    task.cancel()
                for writer in self.writers:
                    writer.close()
                await asyncio.gather(*self.tasks, return_exceptions=True)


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
              "parameters": {k: v for k, v in vars(args).items() if k != "binary"}, "runs": []}
    mode = args.mode
    try:
        binary = args.binary.resolve(strict=True)
        result["binarySha256"] = digest(binary)
        for mode in (MODES if args.mode == "all" else (args.mode,)):
            monitor.check()
            key = random_password()
            with tempfile.TemporaryDirectory(prefix="gatepine-stream-") as folder:
                with gateway(binary, folder, unused_port(), args.streams, key, monitor) as child:
                    proc, admin, version = child
                    work = Round(args, mode, key, proc, admin, monitor)
                    timeout = args.duration * 2 + args.idle + 90
                    row = asyncio.run(asyncio.wait_for(work.serve(), timeout))
                    result["runs"].append(dict(row, version=version))
        monitor.check()
        result["ok"] = True
    except Exception as exc:
        result.update(mode=mode, error=f"{type(exc).__name__}: {exc}")
    print(json.dumps(result, ensure_ascii=False, indent=2))
    if monitor.signal:
        return 128 + monitor.signal
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(cli())
