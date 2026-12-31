# /// script
# requires-python = ">=3.9"
# dependencies = ["grpcio==1.76.0", "websockets==15.0.1"]
# ///
"""GATEPINE_TEST_BINARY=target/debug/gatepine uv run --script tests/test_grpc_metrics.py"""

import asyncio
import os
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from smoke import HOST, LOCAL, TIMEOUT, fixture_ports, gateway, random_password  # noqa: E402

try:
    import grpc
    import protocols
except ModuleNotFoundError as error:
    if error.name.split(".")[0] not in {"grpc", "websockets"}:
        raise
    grpc = None

BINARY = os.environ.get("GATEPINE_TEST_BINARY")


@unittest.skipUnless(BINARY and grpc, "requires a GatePine binary and the protocols.py dependencies")
class GrpcMetrics(unittest.TestCase):
    def test_live_payload_business_failure_and_cancellation(self):
        ports = fixture_ports()
        with tempfile.TemporaryDirectory() as folder, gateway(
                BINARY, folder, ports["admin"], False) as guest:
            admin = guest.session("owner", random_password(), "admin", bootstrap=True)
            asyncio.run(asyncio.wait_for(self.exercise(admin, ports["web"]), timeout=60))

    async def exercise(self, admin, port):
        async with protocols.origin("echo") as (_, rpc_port, stopped):
            await protocols.publish(admin, 0, {
                "listeners": [{"id": "web", "protocol": "http", "bind": LOCAL, "port": port}],
                "routes": [{"id": "rpc", "listenerId": "web", "host": HOST, "pathPrefix": "/",
                            "action": "proxy", "serviceId": "origin"}],
                "services": [{"id": "origin", "protocol": "h2c", "maxInFlight": 1,
                              "endpoints": [{"host": LOCAL, "port": rpc_port}]}],
            })
            async with protocols.channel(port) as channel:
                held = protocols.rpc(channel)
                await protocols.exchange(held, "echo", b"ping")
                live = await asyncio.to_thread(admin.call, "/metrics")
                # The five-byte gRPC message prefix belongs to the HTTP payload.
                self.assertEqual((live["bytesIn"], live["bytesOut"]), (9, 13))
                self.assertEqual((live["requests"], live["grpc"]["requests"]), (0, 0))
                busy = protocols.rpc(channel)
                with self.assertRaises(grpc.aio.AioRpcError) as denied:
                    await asyncio.wait_for(busy.read(), TIMEOUT)
                self.assertEqual(denied.exception.code(), grpc.StatusCode.UNAVAILABLE)
                await protocols.finish(held, "echo")
                # An unregistered method returns a real Trailers-Only block.
                with self.assertRaises(grpc.aio.AioRpcError) as unimplemented:
                    await channel.unary_unary("/unknown.Service/Missing")(b"", timeout=TIMEOUT)
                self.assertEqual(unimplemented.exception.code(), grpc.StatusCode.UNIMPLEMENTED)
                await protocols.check_errors(channel, stopped, "echo")

            while True:
                view = await asyncio.to_thread(admin.call, "/metrics")
                if view["active"] == 0:
                    break
                await asyncio.sleep(0.02)
            self.assertEqual((view["requests"], view["errors"]), (5, 4))
            self.assertEqual((view["grpc"]["requests"], view["grpc"]["errors"]), (5, 4))
            self.assertEqual({item["status"]: item["requests"] for item in view["grpc"]["statuses"]},
                             {"0": 1, "3": 1, "12": 1, "14": 1, "cancelled": 1})
            self.assertEqual({row["grpcStatus"]: row["status"] for row in view["logs"]},
                             {"0": 200, "3": 200, "12": 200, "14": 503, "cancelled": 499})
            for key in ("bytesIn", "bytesOut", "requests", "errors"):
                self.assertEqual(sum(p[key] for p in view["series"]), view[key])
                for group in ("services", "routes", "apis"):
                    self.assertEqual(view[group][0][key], view[key])


if __name__ == "__main__":
    unittest.main()
