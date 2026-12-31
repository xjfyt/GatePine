#!/usr/bin/env python3
# /// script
# requires-python = ">=3.9"
# dependencies = ["grpcio==1.76.0", "websockets==15.0.1"]
# ///
"""Exercise HTTP service limits on real upgraded and multiplexed loopback streams.

Run with the interpreter used by scripts/protocols.py and an openssl executable:
    python3 -B scripts/limiter-protocols.py --binary target/debug/gatepine
"""
import argparse
import asyncio
from pathlib import Path
import shutil
import tempfile

import grpc
from websockets.exceptions import InvalidStatus

from protocols import (RPC_PATH, channel, configuration, exchange, finish, origin,
                       publish, rpc, ws_client, ws_echo)
from smoke import (ROOT, TIMEOUT, check, fixture_ports, gateway, make_cert, passed,
                   random_password)


async def expect(admin, service, active, denied=0, idle=0):
    deadline = asyncio.get_running_loop().time() + 3
    while True:
        metrics = await asyncio.to_thread(admin.call, "/metrics")
        row = next(r for r in metrics["serviceLimits"] if r["service"] == service)
        counts = row["inFlight"], row["rejected"], row["idleTimeouts"]
        if counts == (active, denied, idle):
            return
        if asyncio.get_running_loop().time() > deadline:
            raise AssertionError(f"{service} expected {(active, denied, idle)}, got {counts}")
        await asyncio.sleep(.025)


async def check_socket(admin, port):
    async with ws_client(port) as established:
        await ws_echo(established, "origin", "before")
        await expect(admin, "ws", 1)
        try:
            async with ws_client(port):
                raise AssertionError("upgraded tunnel released its slot at HTTP 101")
        except InvalidStatus as err:
            check(err.response.status_code == 503, "busy WebSocket upgrade status")
        await expect(admin, "ws", 1, denied=1)
        # No HTTP body remains after upgrade. The short HTTP idle timer must
        # neither cut off a quiet tunnel nor release its service admission.
        await asyncio.sleep(.35)
        await ws_echo(established, "origin", b"after")
    await expect(admin, "ws", 0, denied=1)
    async with ws_client(port) as reopened:
        await ws_echo(reopened, "origin", "reopened")
    await expect(admin, "ws", 0, denied=1)
    passed("WebSocket tunnel retains admission across idle periods until close")


async def check_grpc(admin, ports, root, config, stopped):
    async with channel(ports["web"]) as plain, channel(ports["secure"], root) as secure:
        current = rpc(plain, marker="cancel")
        await exchange(current, "origin", b"holding")
        await expect(admin, "rpc", 1)
        # Different listeners and different sockets, one service-wide limit.
        busy = secure.stream_stream(RPC_PATH)(iter([b"busy"]), timeout=TIMEOUT)
        try:
            await busy.read()
        except grpc.aio.AioRpcError as err:
            check(err.code() == grpc.StatusCode.UNAVAILABLE,
                  f"expected gRPC UNAVAILABLE on admission rejection, got {err.code()}")
        else:
            raise AssertionError("unexpected success while the gRPC service was busy")
        await expect(admin, "rpc", 1, denied=1)
        logs = (await asyncio.to_thread(admin.call, "/metrics"))["logs"]
        check(any(row.get("service") == "rpc" and row.get("reason") == "service_busy"
                  and row["status"] == 503 for row in logs), "busy RPC keeps its local 503 diagnosis")
        # The peer may wait for server data before sending any message.
        # A busy gateway must not wait for an upload or stream half-close.
        quiet = rpc(plain)
        try:
            await asyncio.wait_for(quiet.read(), 2)
        except grpc.aio.AioRpcError as err:
            check(err.code() == grpc.StatusCode.UNAVAILABLE, "silent RPC did not receive UNAVAILABLE")
        else:
            raise AssertionError("unexpected success for a silent RPC on a saturated service")
        await expect(admin, "rpc", 1, denied=2)
        current.cancel()
        await asyncio.wait_for(stopped.wait(), TIMEOUT)
        await expect(admin, "rpc", 0, denied=2)
        completed = rpc(secure)
        await exchange(completed, "origin", b"reopened")
        await finish(completed, "origin")
        await expect(admin, "rpc", 0, denied=2)
        passed("gRPC admission shared across HTTP and HTTPS, release on cancellation and trailers")

        stopped.clear()
        config["services"][1]["responseIdleMs"] = 500
        await publish(admin, 1, config)
        idle = rpc(secure, marker="cancel")
        await exchange(idle, "origin", b"before-idle")
        try:
            await asyncio.wait_for(idle.read(), TIMEOUT)
        except grpc.aio.AioRpcError as err:
            check(err.code() != grpc.StatusCode.DEADLINE_EXCEEDED, "gateway timed out before client")
        else:
            raise AssertionError("stalled stream ended without an error")
        await asyncio.wait_for(stopped.wait(), TIMEOUT)
        await expect(admin, "rpc", 0, denied=2, idle=1)
        fresh = rpc(secure)
        await exchange(fresh, "origin", b"after-idle")
        await finish(fresh, "origin")
        await expect(admin, "rpc", 0, denied=2, idle=1)
        passed("stalled gRPC stream cancelled upstream, later stream succeeds on the same channel")


async def run(admin, certificate, root):
    async with origin("origin") as upstream:
        ports = fixture_ports()
        config = configuration(ports, certificate, upstream)
        config["services"][0].update(maxInFlight=1, responseIdleMs=150)
        config["services"][1]["maxInFlight"] = 1
        await publish(admin, 0, config)
        await check_socket(admin, ports["web"])
        await check_grpc(admin, ports, root, config, upstream[2])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/gatepine")
    args = parser.parse_args()
    executable = shutil.which("openssl")
    if not executable or not args.binary.is_file():
        parser.error("requires openssl on PATH and a built GatePine binary")
    with tempfile.TemporaryDirectory(prefix="gatepine-protocol-limits-") as directory:
        folder = Path(directory)
        (folder / "data").mkdir()
        _, _, material = make_cert(folder, executable)
        ports = fixture_ports()
        with gateway(args.binary.resolve(), folder / "data", ports["admin"], False) as guest:
            admin = guest.session("protocols", random_password(), "admin", bootstrap=True)
            cert = admin.call("/certificates/import", material)
            root = (folder / "root.ca").read_bytes()
            asyncio.run(asyncio.wait_for(run(admin, cert, root), timeout=60))


if __name__ == "__main__":
    main()
