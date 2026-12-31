#!/usr/bin/env python3
# /// script
# requires-python = ">=3.9"
# dependencies = ["grpcio==1.76.0", "websockets==15.0.1"]
# ///
"""Real WebSocket and gRPC streams across a live GatePine publication.

Run after cargo build with an openssl executable on PATH:
    uv run --script scripts/protocols.py --binary target/debug/gatepine
Or install the two pinned dependencies into an isolated Python environment
and invoke this script with that interpreter. All traffic stays on loopback.
"""
import argparse
import asyncio
from contextlib import AsyncExitStack, asynccontextmanager
from pathlib import Path
import shutil
import tempfile

import grpc
from websockets.asyncio.client import connect
from websockets.asyncio.server import serve

from smoke import (
    HOST, LOCAL, ROOT, TIMEOUT, check, fixture_ports, gateway, make_cert,
    passed, random_password,
)

RPC_PATH = "/gatepine.Probe/Exchange"
SUBPROTOCOL = "gatepine.v1"
SOCKET_PATH = "/socket/events?type=probe"


@asynccontextmanager
async def origin(label):
    """Two independent protocols share a label, but never the listener."""
    stopped = asyncio.Event()

    async def websocket(peer):
        check(peer.request.path == SOCKET_PATH, "upstream WebSocket path")
        check(peer.subprotocol == SUBPROTOCOL, "upstream WebSocket subprotocol")
        async for message in peer:
            if isinstance(message, bytes):
                await peer.send(label.encode() + message)
            else:
                await peer.send(label + message)

    async def exchange(requests, ctx):
        # Generic handlers exercise grpcio's real framing and HTTP/2 metadata
        # without needing generated protobuf code in this repository.
        marker = dict(ctx.invocation_metadata()).get("x-probe")
        await ctx.send_initial_metadata((("x-source", label),))
        async for payload in requests:
            if payload == b"reject":
                await ctx.abort(grpc.StatusCode.INVALID_ARGUMENT, "probe rejected")
            yield label.encode() + payload
            if marker == "cancel":
                # A plain client half-close would not cancel this handler.
                # Require the upstream RPC itself to terminate before its deadline.
                try:
                    await asyncio.Event().wait()
                except asyncio.CancelledError:
                    stopped.set()
                    raise
        ctx.set_trailing_metadata((("x-trailer", label), ("x-probe-bin", b"\x00\xff")))

    handler = grpc.method_handlers_generic_handler(
        "gatepine.Probe", {"Exchange": grpc.stream_stream_rpc_method_handler(exchange)}
    )
    server = grpc.aio.server(options=(("grpc.so_reuseport", 0),))
    server.add_generic_rpc_handlers((handler,))
    rpc_port = server.add_insecure_port(f"{LOCAL}:0")
    check(rpc_port > 0, "could not start h2c upstream")
    await server.start()
    try:
        async with serve(
            websocket, LOCAL, 0, subprotocols=[SUBPROTOCOL], close_timeout=2
        ) as ws:
            yield (ws.sockets[0].getsockname()[1], rpc_port, stopped)
    finally:
        await server.stop(0)


def configuration(ports, cert, upstream):
    ws_port, rpc_port, _ = upstream
    listeners = [
        {"id": "plain", "protocol": "http", "bind": LOCAL, "port": ports["web"]},
        {"id": "secure", "protocol": "https", "bind": LOCAL,
         "port": ports["secure"], "certificateIds": [cert["id"]]},
    ]

    def target(name, protocol, port):
        return {"id": name, "protocol": protocol, "endpoints": [
            {"host": LOCAL, "port": port, "weight": 1}
        ]}

    def route(listener, service, prefix):
        return {"id": listener + "-" + service, "listenerId": listener, "host": HOST,
                "pathPrefix": prefix, "action": "proxy", "serviceId": service}

    return {
        "listeners": listeners,
        "certificates": [cert],
        "services": [target("ws", "http", ws_port), target("rpc", "h2c", rpc_port)],
        "routes": [route("plain", "ws", "/socket"),
                   route("plain", "rpc", "/gatepine.Probe"),
                   route("secure", "rpc", "/gatepine.Probe")],
    }


async def publish(admin, revision, config):
    response = await asyncio.to_thread(admin.call, "/publish", {
        "baseRevision": revision, "config": config,
        "reason": f"Isolated protocol test {revision + 1}",
    })
    check(response["revision"] == revision + 1, "unexpected publication revision")


def ws_client(port):
    # Override only the TCP destination. Preserve the Host in the HTTP upgrade.
    return connect(f"ws://{HOST}:{port}{SOCKET_PATH}", host=LOCAL, port=port,
                   subprotocols=[SUBPROTOCOL], proxy=None, open_timeout=TIMEOUT,
                   close_timeout=2)


def channel(port, root=None):
    target = f"{LOCAL}:{port}"
    options = [("grpc.enable_http_proxy", 0), ("grpc.default_authority", HOST)]
    if root is None:
        return grpc.aio.insecure_channel(target, options=options)
    options.append(("grpc.ssl_target_name_override", HOST))
    return grpc.aio.secure_channel(target, grpc.ssl_channel_credentials(root), options)


async def ws_echo(ws, label, content):
    check(ws.subprotocol == SUBPROTOCOL, "client WebSocket subprotocol")
    await ws.send(content)
    prefix = label.encode() if isinstance(content, bytes) else label
    check(await asyncio.wait_for(ws.recv(), TIMEOUT) == prefix + content, "WebSocket echo")


def rpc(stream, marker="exchange", timeout=TIMEOUT * 3):
    return stream.stream_stream(RPC_PATH)(
        timeout=timeout, metadata=(("x-probe", marker),)
    )


async def exchange(call, label, content):
    # Wait for a reply *before* half-closing, so buffering either direction fails.
    await call.write(content)
    reply = await call.read()
    check(reply == label.encode() + content, f"RPC response from {label}")
    check((await call.initial_metadata())["x-source"] == label, "gRPC initial metadata")


async def finish(call, label):
    await call.done_writing()
    check(await call.read() is grpc.aio.EOF, "unexpected RPC data")
    check(await call.code() == grpc.StatusCode.OK, "missing OK status trailer")
    trailers = await call.trailing_metadata()
    check(trailers["x-trailer"] == label, "text trailer")
    check(trailers["x-probe-bin"] == b"\x00\xff", "binary trailer")


async def check_errors(stream, stopped, label):
    rejected = rpc(stream)
    await rejected.write(b"reject")
    try:
        await rejected.read()
    except grpc.aio.AioRpcError as err:
        check(err.code() == grpc.StatusCode.INVALID_ARGUMENT, "gRPC failure status")
        check(err.details() == "probe rejected", "gRPC failure details")
    else:
        raise AssertionError("gRPC failure reported as success")
    cancelled = rpc(stream, "cancel")
    await exchange(cancelled, label, b"before-cancel")
    cancelled.cancel()
    await asyncio.wait_for(stopped.wait(), TIMEOUT)
    passed("gRPC error trailers and downstream cancellation reaching the upstream")


async def run(admin, certificate, root, reloads):
    async with AsyncExitStack() as stack:
        old = await stack.enter_async_context(origin("old"))
        new = await stack.enter_async_context(origin("new"))
        ports = fixture_ports()
        await publish(admin, 0, configuration(ports, certificate, old))

        socket = await stack.enter_async_context(ws_client(ports["web"]))
        await ws_echo(socket, "old", "hello")
        passed("HTTP/1.1 WebSocket upgrade, subprotocol, query and text frames")

        plain = await stack.enter_async_context(channel(ports["web"]))
        initial = rpc(plain, timeout=TIMEOUT * 3 + reloads)
        await exchange(initial, "old", b"before-release")
        secure = await stack.enter_async_context(channel(ports["secure"], root))
        encrypted = rpc(secure)
        await exchange(encrypted, "old", bytes(range(256)) * 1024)
        await finish(encrypted, "old")
        passed("H2 prior knowledge, TLS ALPN, bidirectional gRPC to h2c and 256 KiB message")

        for step in range(1, reloads + 1):
            label, current = ("new", new) if step % 2 else ("old", old)
            await publish(admin, step, configuration(ports, certificate, current))
            async with ws_client(ports["web"]) as fresh:
                await ws_echo(fresh, label, b"new-binary")
                await ws_echo(socket, "old", b"old-binary")

            # Interleave two RPCs on one client channel across the configuration swap.
            second = rpc(plain)
            await exchange(second, label, b"next-stream")
            await exchange(initial, "old", b"after-release")
            await finish(second, label)

        await finish(initial, "old")
        passed(f"existing WebSocket survives {reloads} swaps, new sessions select live targets")
        passed("existing and new gRPC streams select their own revision and preserve trailers")
        await check_errors(secure, current[2], label)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/gatepine")
    parser.add_argument("--reloads", type=int, default=1, help="live configuration swaps (1–100)")
    args = parser.parse_args()
    if not 1 <= args.reloads <= 100:
        parser.error("--reloads must be in 1–100")
    executable = shutil.which("openssl")
    if not executable or not args.binary.is_file():
        parser.error("requires openssl on PATH and a built GatePine binary")
    with tempfile.TemporaryDirectory(prefix="gatepine-protocols-") as directory:
        folder = Path(directory)
        (folder / "data").mkdir()
        _, _, material = make_cert(folder, executable)
        ports = fixture_ports()
        with gateway(args.binary.resolve(), folder / "data", ports["admin"], False) as guest:
            admin = guest.session("protocols", random_password(), "admin", bootstrap=True)
            cert = admin.call("/certificates/import", material)
            root = (folder / "root.ca").read_bytes()
            asyncio.run(asyncio.wait_for(
                run(admin, cert, root, args.reloads), timeout=90 + args.reloads
            ))


if __name__ == "__main__":
    main()
