"""SSE lifetime invariants, including the optional unobserved proxy control."""
import asyncio
import contextlib
import io
import json
import os
from pathlib import Path
import shutil
import ssl
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import AsyncMock, Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts import stream_bench as bench  # noqa: E402


class Limits(unittest.TestCase):
    def test_defaults_and_bounds(self):
        args = bench.parse([])
        self.assertEqual((args.streams, args.duration, args.cycles), (32, 180, 1))
        args = bench.parse(["--quick", "--streams", "128"])
        self.assertEqual((args.streams, args.duration), (128, 2))
        self.assertEqual(bench.MODES, ("chat", "responses", "passthrough"))
        self.assertEqual(bench.parse(["--mode", "raw", "--head-kib", "63"]).mode, "raw")
        self.assertEqual(bench.parse(["--mode", "responses", "--head-kib", "255"]).head_kib, 255)
        self.assertEqual(bench.parse(["--cycles", "20"]).cycles, 20)
        for invalid in (["--streams", "0"], ["--streams", "129"], ["--duration", "1"],
                        ["--duration", "3601"], ["--quick", "--duration", "2"],
                        ["--cycles", "0"], ["--cycles", "21"], ["--stop-open-fds", "0"],
                        ["--stop-rss-mib", "0"], ["--head-kib", "64"],
                        ["--mode", "raw", "--head-kib", "64"], ["--mode", "passthrough", "--head-kib", "64"],
                        ["--mode", "chat", "--head-kib", "256"], ["--idle", "-1"]):
            with self.subTest(invalid=invalid), contextlib.redirect_stderr(io.StringIO()), \
                    self.assertRaises(SystemExit):
                bench.parse(invalid)

    def test_scale_requires_an_explicit_mode_with_complete_accounting(self):
        for mode in ("chat", "responses", "raw"):
            for count in (129, 512):
                args = bench.parse(["--mode", mode, "--streams", str(count)])
                self.assertEqual((bench.modes(args.mode), args.streams, args.stop_rss_mib),
                                 ((mode,), count, 256))
                config = bench.config(8123, 8124, mode, count)
                self.assertFalse(config["services"][0]["llm"])
                if mode != "raw":
                    self.assertEqual(config["aiTargets"][0]["maxConcurrency"], count)
        for mode in ("all", *bench.MODES, "tools", *bench.TOOLS, "raw"):
            self.assertEqual(bench.parse(["--mode", mode, "--streams", "128"]).streams, 128)
            first_invalid = 513 if mode in ("chat", "responses", "raw") else 129
            with self.subTest(mode=mode), contextlib.redirect_stderr(io.StringIO()), \
                    self.assertRaises(SystemExit):
                bench.parse(["--mode", mode, "--streams", str(first_invalid)])

    def test_scaled_fd_budget_is_checked_before_starting_a_gateway(self):
        resource = Mock(RLIMIT_NOFILE=7, RLIM_INFINITY=-1)
        with patch.dict(sys.modules, resource=resource):
            resource.getrlimit.return_value = (1152, 8192)
            plan = bench.scale_plan(512)
            self.assertEqual((plan["fdBudgetPerProcess"], plan["requestedBacklog"]), (1152, 512))
            self.assertEqual(bench.scale_plan(129)["requestedBacklog"], 256)
            resource.getrlimit.return_value = (-1, -1)
            self.assertIsNone(bench.scale_plan(512)["openFilesSoftLimit"])
            resource.getrlimit.return_value = (1151, 8192)
            output = io.StringIO()
            argv = ["stream_bench.py", "--mode", "raw", "--streams", "512"]
            with patch.object(sys, "argv", argv), patch.object(bench.signal, "signal"), \
                    patch.object(bench, "gateway") as gateway, contextlib.redirect_stdout(output):
                self.assertEqual(bench.cli(), 1)
                gateway.assert_not_called()
            self.assertIn("RLIMIT_NOFILE", json.loads(output.getvalue())["error"])
            resource.setrlimit.assert_not_called()

    def test_descriptor_threshold_requires_linux(self):
        options = ["--stop-open-fds", "300"]
        with patch.object(sys, "platform", "linux"):
            self.assertEqual(bench.parse(options).stop_open_fds, 300)
        with patch.object(sys, "platform", "darwin"), contextlib.redirect_stderr(io.StringIO()), \
                self.assertRaises(SystemExit):
            bench.parse(options)

    def test_long_campaign_refreshes_session_between_rounds(self):
        with patch.object(bench.subprocess, "Popen") as start, patch.object(bench, "Admin") as factory, \
                patch.object(bench.time, "monotonic", return_value=50) as clock:
            start.return_value.poll.side_effect = [None, 0]
            admin = factory.return_value
            admin.call.return_value = {"initialized": False, "version": "test"}
            admin.session.side_effect = ["first", "second"]
            with bench.gateway("gatepine", ".", 8080, 8, "fixture", Mock()) as child:
                _, current, _ = child
                self.assertEqual(current(), "first")
                clock.return_value += 8 * 3600
                self.assertEqual(current(), "second")
                self.assertEqual(current(), "second")
            self.assertEqual(admin.session.call_count, 2)
            first, second = admin.session.call_args_list
            self.assertEqual(first.args, second.args)
            self.assertTrue(first.kwargs["bootstrap"])
            self.assertNotIn("bootstrap", second.kwargs)

    def test_every_origin_is_loopback_and_only_translated_routes_enable_ai(self):
        for mode in (*bench.MODES, bench.RAW):
            cfg = bench.config(8021, 8022, mode, 128, True)
            self.assertEqual(cfg["listeners"][0]["bind"], "127.0.0.1")
            self.assertEqual(cfg["services"][0]["endpoints"], [{"host": "127.0.0.1", "port": 8022}])
            self.assertEqual(cfg["routes"][1]["redirect"], "/after")
            self.assertEqual(cfg["services"][0]["llm"], mode == "passthrough")
            if mode in ("passthrough", "raw"):
                self.assertNotIn("aiTargets", cfg)
                self.assertNotIn("policies", cfg)
                self.assertEqual(cfg["routes"][0]["action"], "proxy")
            else:
                self.assertEqual(cfg["aiTargets"][0]["task"], mode)
                self.assertEqual(cfg["aiTargets"][0]["maxConcurrency"], 128)
                self.assertEqual(cfg["policies"][0]["apiKeyEnv"], bench.KEY)

    def test_raw_and_observed_configurations_only_differ_in_one_flag(self):
        for swapped in (False, True):
            raw = bench.config(8021, 8022, "raw", 128, swapped)
            observed = bench.config(8021, 8022, "passthrough", 128, swapped)
            raw["services"][0]["llm"] = True
            self.assertEqual(raw, observed)
        self.assertEqual(bench.request_body("raw", "0008"), bench.request_body("passthrough", "0008"))
        self.assertEqual(bench.delta("raw", "松"), bench.delta("passthrough", "松"))
        self.assertEqual(bench.ending("raw"), bench.ending("passthrough"))

    def test_linux_process_counters_exclude_child_cpu_and_handle_missing_fields(self):
        stat = b"123 (gateway (testing) 3) S 0 0 0 0 0 0 0 0 0 0 120 45 40 50 0"
        status = b"VmRSS: 123 kB\nVmHWM:\t6144 kB\n"
        with patch.object(Path, "read_bytes", side_effect=[stat, status]), \
                patch.object(os, "sysconf", return_value=100):
            self.assertEqual(bench.process_cost(123),
                             {"processCpuSeconds": 1.65, "processHighWaterMiB": 6.0})
        with patch.object(Path, "read_bytes", side_effect=[b"truncated", OSError()]):
            self.assertEqual(bench.process_cost(123), {})
        with patch.object(Path, "read_bytes", side_effect=[OSError(), status]):
            self.assertEqual(bench.process_cost(123), {"processHighWaterMiB": 6.0})

    def test_proxy_head_profiles_keep_the_wire_budget(self):
        for mode in bench.PROXIES:
            default = bench.parse(["--mode", mode])
            self.assertNotIn("proxy_head", vars(default))
            work = bench.Round(default, mode, None, None, None, Mock())
            self.assertEqual(work.text, "松" + "x" * (60 * 1024 - 3))
        for mode in ("all", "chat", "responses", "tools", *bench.TOOLS):
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                bench.parse(["--mode", mode, "--proxy-head", "utf8"])
        for pattern, markers in (("utf8", ("🌲".encode(),)), ("escaped", (b'\\"', b'\\\\', b'\\n')),
                                 ("unicode", (br"\u677e", br"\ud83c\udf32"))):
            for size in (1, 60, 63):
                heads = []
                for mode in bench.PROXIES:
                    args = bench.parse(["--mode", mode, "--head-kib", str(size), "--proxy-head", pattern])
                    work = bench.Round(args, mode, None, None, None, Mock())
                    heads.append(work.head)
                    for marker in markers:
                        self.assertIn(marker, work.head)
                    self.assertEqual(len(work.head), len(bench.delta(mode, "")) + size * 1024)
                    self.assertLess(len(work.head), 64 * 1024)
                    data = json.loads(work.head.removeprefix(b"data: "))
                    self.assertEqual(data["choices"][0]["delta"]["content"], work.text)
                    if pattern == "unicode":
                        self.assertTrue(work.head.isascii())
                        self.assertTrue(work.text.startswith(bench.PROXY_HEADS["utf8"]))
                        split = work.head_split
                        self.assertEqual(work.head[split - 6:split + 6], br"\ud83c\udf32")
                self.assertEqual(*heads)


class UpstreamTls(unittest.TestCase):
    def test_opt_in_changes_only_the_origin_across_publications(self):
        self.assertNotIn("upstream_tls", vars(bench.parse([])))
        for mode in (*bench.MODES, bench.RAW, *bench.TOOLS):
            for swapped in (False, True):
                plain = bench.config(8081, 8082, mode, 128, swapped)
                secure = bench.config(8081, 8082, mode, 128, swapped, upstream_tls=True)
                self.assertEqual(secure["services"][0]["endpoints"], [{"host": bench.LOCAL, "port": 8082}])
                self.assertEqual(secure["listeners"][0]["protocol"], "http")
                self.assertNotIn("serverName", secure["services"][0])
                plain["services"][0]["protocol"] = "https"
                self.assertEqual(plain, secure)
        for mode in bench.SCALE_MODES:
            args = bench.parse(["--mode", mode, "--streams", "512", "--upstream-tls"])
            self.assertTrue(args.upstream_tls)
        for mode in ("all", bench.OBSERVED, "tools", *bench.TOOLS):
            with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
                bench.parse(["--mode", mode, "--streams", "129", "--upstream-tls"])
        with self.assertRaisesRegex(AssertionError, "setup mismatch"):
            bench.Round(args, args.mode, None, None, None, None)

    def test_only_the_gateway_child_receives_the_generated_ca(self):
        name = "GATEPINE_UPSTREAM_CA"
        with patch.dict(os.environ, {name: "host-ca", "GATEPINE_KEY_OUTSIDE": "excluded"}):
            for ca in (None, Path("fixture-ca.pem")):
                with patch.object(bench.subprocess, "Popen") as start, patch.object(bench, "Admin") as admin:
                    start.return_value.poll.side_effect = [None, 0]
                    admin.return_value.call.return_value = {"initialized": False, "version": "test"}
                    with bench.gateway("gateway", ".", 8001, 8, "fixture", Mock(), upstream_ca=ca):
                        env = start.call_args.kwargs["env"]
                        self.assertNotIn("GATEPINE_KEY_OUTSIDE", env)
                        self.assertEqual(env.get(name), str(ca) if ca else None)
                        self.assertEqual(os.environ[name], "host-ca")

    def test_missing_openssl_or_failed_issuance_never_starts_plaintext(self):
        argv = ["stream_bench.py", "--binary", __file__, "--upstream-tls"]
        for executable, expected in ((None, "requires openssl"), ("openssl", "temporary upstream TLS")):
            output = io.StringIO()
            with tempfile.TemporaryDirectory() as root, patch.object(tempfile, "tempdir", root), \
                    patch.object(bench.shutil, "which", return_value=executable), \
                    patch.object(bench, "make_cert", side_effect=subprocess.CalledProcessError(1, "private-input")), \
                    patch.object(sys, "argv", argv), patch.object(bench.signal, "signal"), \
                    patch.object(bench, "gateway") as start, contextlib.redirect_stdout(output):
                self.assertEqual(bench.cli(), 1)
                start.assert_not_called()
                self.assertFalse(list(Path(root).iterdir()))
            result = json.loads(output.getvalue())
            self.assertFalse(result["ok"])
            self.assertEqual((result["cycle"], result["runs"]), (0, []))
            self.assertIn(expected, result["error"])
            self.assertNotIn("private-input", output.getvalue())

    def test_each_handshake_needs_the_expected_peer_sni_and_alpn(self):
        def verify(peer=bench.LOCAL, server=True, sni=None, alpn=bench.HTTP1, version="TLSv1.3"):
            obj = Mock(server_side=server, fixture_sni=sni)
            obj.selected_alpn_protocol.return_value = alpn
            obj.version.return_value = version
            fields = {"peername": (peer, 8081), "ssl_object": obj if server is not None else None}
            return bench.handshake(Mock(get_extra_info=fields.get))

        for version in ("TLSv1.2", "TLSv1.3"):
            self.assertEqual(verify(version=version), version)
        for changes in (dict(peer="192.0.2.1"), dict(server=None), dict(server=False), dict(sni=bench.HOST),
                        dict(sni="other.example.test"), dict(alpn="h2"), dict(alpn=None), dict(version=None)):
            with self.subTest(changes=changes), self.assertRaises(AssertionError):
                verify(**changes)


class TlsOrigin(unittest.IsolatedAsyncioTestCase):
    async def test_real_pool_and_one_handshake_per_stream_required_on_each_round(self):
        args = bench.parse(["--mode", "raw", "--upstream-tls", "--streams", "1", "--cycles", "4"])
        proc = Mock()
        proc.poll.return_value = None
        work = bench.Round(args, "raw", None, proc, None, Mock(), tls=Mock())

        async def client(i):
            work.peers[i] = (None, None)

        work.client = client
        for cycle, (count, keys, error) in enumerate([(1, 0, "pool"), (0, 1, "handshake"),
                                                       (2, 1, "handshake"), (1, 1, None)], 1):
            work.begin(cycle)
            self.assertFalse(work.tls_versions)
            work.tls_versions["TLSv1.3"] = count
            work.sample = AsyncMock(return_value={"upstreamPools": {"registered": keys}})
            with self.assertRaisesRegex(AssertionError, error) if error else contextlib.nullcontext():
                await work.admit()
            await asyncio.gather(*work.tasks)

    async def test_h1_and_authority_checked_even_after_successful_handshake(self):
        args = bench.parse(["--mode", "raw", "--upstream-tls"])
        work = bench.Round(args, "raw", None, None, None, Mock(), tls=Mock())
        work.begin(1)
        work.upstream = 8082
        for version, host, failure in (("HTTP/1.0", bench.LOCAL + ":8082", "target"),
                                       ("HTTP/1.1", bench.HOST + ":8082", "Host")):
            reader = asyncio.StreamReader()
            reader.feed_data(f"POST {work.path} {version}\r\nHost: {host}\r\n\r\n".encode())
            reader.feed_eof()
            with patch.object(bench, "handshake", return_value="TLSv1.3"), \
                    self.assertRaisesRegex(AssertionError, failure):
                await work.origin(reader, Mock())

    @unittest.skipUnless(shutil.which("openssl") and ssl.HAS_ALPN and ssl.HAS_SNI,
                         "requires openssl and Python TLS with ALPN and SNI")
    async def test_real_loopback_certificate_and_h1_without_a_gateway(self):
        args = bench.parse(["--mode", "raw", "--upstream-tls", "--streams", "1"])
        with tempfile.TemporaryDirectory() as folder:
            server, ca = await asyncio.to_thread(bench.origin_tls, folder)
            self.assertEqual(list(Path(folder).resolve().iterdir()), [ca])
            self.assertNotIn("PRIVATE KEY", ca.read_text())
            client = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
            client.load_verify_locations(cafile=str(ca))
            client.set_alpn_protocols(["h2", bench.HTTP1])
            self.assertTrue(client.check_hostname)
            self.assertEqual(client.verify_mode, ssl.CERT_REQUIRED)
            work = bench.Round(args, "raw", None, None, None, Mock(), tls=server)

            async def exchange():
                reader, writer = await asyncio.open_connection(bench.LOCAL, work.upstream, ssl=client,
                                                               server_hostname=bench.LOCAL)
                try:
                    peer = writer.get_extra_info("ssl_object")
                    self.assertEqual(peer.selected_alpn_protocol(), bench.HTTP1)
                    self.assertEqual(peer.getpeercert()["subjectAltName"], (("IP Address", bench.LOCAL),))
                    data = bench.request_body("raw", "0")
                    writer.write((f"POST {work.path} HTTP/1.1\r\nHost: {bench.LOCAL}:{work.upstream}\r\n"
                                  f"Content-Length: {len(data)}\r\n\r\n").encode() + data)
                    await writer.drain()
                    self.assertEqual((await bench.headers(reader))[0], b"HTTP/1.1 200 OK")
                    self.assertEqual(work.tls_versions, {peer.version(): 1})
                    upstream = work.peers[0][1]
                    upstream.write(b"0\r\n\r\n")
                    await upstream.drain()
                    upstream.close()
                    self.assertEqual(await reader.read(), b"0\r\n\r\n")
                    await work.close_tls()
                    self.assertTrue(upstream.is_closing())
                finally:
                    writer.close()
                    await writer.wait_closed()
                return {}

            work.run = exchange
            rows = []
            await asyncio.wait_for(work.serve(rows, "unit"), 10)
            self.assertEqual(rows, [{"version": "unit"}])
            self.assertFalse(work.writers or work.peers or work.tasks)

    async def test_failed_cycle_aborts_open_tls_streams_and_retains_original_error(self):
        args = bench.parse(["--mode", "chat", "--upstream-tls"])
        work = bench.Round(args, "chat", None, None, None, Mock(), tls=Mock())
        writer = Mock(wait_closed=AsyncMock(side_effect=ConnectionResetError))

        async def fail():
            work.writers.add(writer)
            work.tasks.append(asyncio.create_task(asyncio.sleep(60)))
            raise AssertionError("stop threshold")

        work.run = fail
        listener = Mock(sockets=[Mock(getsockname=lambda: (bench.LOCAL, 8001))])
        rows = []
        with patch.object(asyncio, "start_server", new_callable=AsyncMock) as start:
            start.return_value.__aenter__.return_value = listener
            with self.assertRaisesRegex(AssertionError, "stop threshold"):
                await work.serve(rows, "unit")
            self.assertIs(start.call_args.kwargs["ssl"], work.tls)
            self.assertEqual(start.call_args.kwargs["ssl_handshake_timeout"], 10)
        writer.transport.abort.assert_called_once()
        writer.wait_closed.assert_awaited_once()
        self.assertFalse(work.writers or work.peers or work.tasks or rows)


class Tools(unittest.TestCase):
    def test_driver_and_limited_cgroup_do_not_override_gateway_rss(self):
        driver = {"driverRssMiB": 42}
        with patch.object(bench.bench, "memory", return_value=42), patch.object(sys, "platform", "linux"):
            with patch.object(Path, "read_text", side_effect=["0::/\n", "1073741824", "134217728"]):
                self.assertEqual(bench.driver_memory(), dict(driver, cgroupMiB=128, cgroupLimitMiB=1024))
            for data in (["0::/host.slice/client"], ["0::/", "max"], ["0::/", "1024", OSError()]):
                with patch.object(Path, "read_text", side_effect=data):
                    self.assertEqual(bench.driver_memory(), driver)

    def test_opt_in_and_identical_text_control(self):
        self.assertEqual(bench.modes("all"), ("chat", "responses", "passthrough"))
        self.assertEqual(bench.modes("tools"), ("responses", "tools-text", "tools-args", "tools-snapshot"))
        for mode in bench.TOOLS:
            self.assertEqual(bench.modes(mode), (mode,))
            target, = bench.config(8021, 8022, mode, 32)["aiTargets"]
            self.assertEqual((target["task"], target["capabilities"]), ("responses", ["stream", "tools"]))
            payload = bench.request_body(mode, "0007")
            self.assertGreater(len(payload), 60 * 1024)
            self.assertLess(len(payload), 64 * 1024)
            self.assertEqual(payload, bench.request_body("tools-text", "0007"))
        self.assertNotIn("tools", json.loads(bench.request_body("responses", "0007")))
        self.assertEqual(bench.delta("tools-text", "松"), bench.delta("responses", "松"))
        self.assertEqual(bench.ending("tools-text"), bench.ending("responses"))

    def test_duration_and_head_share_the_argument_budget(self):
        for mode in ("tools", *bench.CALLS):
            for seconds, maximum in ((2, 62), (180, 60), (3600, 10)):
                options = ["--mode", mode, "--duration", str(seconds), "--head-kib"]
                self.assertEqual(bench.parse([*options, str(maximum)]).head_kib, maximum)
                with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                    bench.parse([*options, str(maximum + 1)])
        self.assertEqual(bench.parse(["--mode", "tools-text", "--head-kib", "255"]).head_kib, 255)
        labels = [str(i) for i in range(128 * 20)]
        fragments = {bench.short_delta("tools-args", label, 18000) for label in labels}
        self.assertEqual(len(fragments), len(labels))
        for mode in bench.CALLS:
            args = bench.parse(["--mode", mode, "--duration", "3600", "--head-kib", "10"])
            work = bench.Round(args, mode, None, None, None, Mock())
            args_json = work.arguments(labels[-1])
            self.assertEqual(len(args_json.encode()), work.argument_bytes)
            self.assertLessEqual(work.argument_bytes, 63 * 1024)
            self.assertTrue(json.loads(args_json)["value"].startswith("松"))

    @staticmethod
    def frame(kind, seq, **fields):
        return bench.named(kind, sequence_number=seq, **fields).replace(b"\r\n", b"\n")

    def test_reject_reused_ids_wrong_indices_and_inconsistent_snapshots(self):
        nonce = "0123456789abcdef" * 2
        local = bench.call_item(nonce=nonce)
        start = self.frame(bench.ITEM + "added", 0, item=local, output_index=0)
        seen = set()
        self.assertEqual(bench.added(start, seen), nonce)
        with self.assertRaisesRegex(AssertionError, "reused"):
            bench.added(start, seen)
        for item in (bench.call_item(), dict(local, call_id="provider-call"), dict(local, arguments="{}")):
            with self.assertRaises(AssertionError):
                bench.added(self.frame(bench.ITEM + "added", 0, item=item, output_index=0), set())
        fields = {"output_index": 0, "item_id": local["id"], "name": "echo", "arguments": "{}"}
        for changes in ({}, {"output_index": 1}, {"item_id": "provider-item"}, {"arguments": '{"x":1}'}):
            frame = self.frame(bench.ARGS + "done", 8, **dict(fields, **changes))
            if changes:
                with self.assertRaises(AssertionError):
                    bench.argument(frame, 8, nonce, "{}", done=True)
            else:
                bench.argument(frame, 8, nonce, "{}", done=True)
        item = bench.call_item("{}", nonce)
        response = {"id": "resp_" + nonce, "model": bench.ALIAS, "status": "completed", "output": [item],
                    "usage": {"input_tokens": 11, "output_tokens": 7}, "tool_choice": "auto",
                    "tools": [{"type": "function", "name": "echo"}], "parallel_tool_calls": False}

        def read(**changes):
            frame = self.frame("response.completed", 10, response=dict(response, **changes))
            return bench.translated(frame, "tools-args", 10, True, item)

        self.assertEqual(read(), (11, 7))
        for changes in ({"output": []}, {"id": "provider-id"}, {"provider_private": "extra"},
                        {"tools": bench.tool_request()["tools"]}, {"parallel_tool_calls": True}):
            with self.assertRaises(AssertionError):
                read(**changes)


class Scale(unittest.IsolatedAsyncioTestCase):
    def work(self, size=129):
        args = bench.parse(["--mode", "raw", "--streams", str(size), "--cycles", "20"])
        proc = Mock(pid=42)
        proc.poll.return_value = None
        work = bench.Round(args, args.mode, None, proc, None, Mock())
        work.begin(1)
        return work

    async def test_multi_round_ids_never_change_width_or_repeat(self):
        work = self.work(512)
        labels = set()
        for cycle in range(1, 21):
            work.begin(cycle)
            labels.update(work.labels)
        self.assertEqual(labels, {f"{i:05d}" for i in range(10240)})
        self.assertEqual((len(work.slow), len(work.cancel), work.ticks), (64, 64, 900))
        self.assertTrue(work.slow.isdisjoint(work.cancel))

    async def test_waves_still_hold_all_clients_and_fan_out_each_piece(self):
        work = self.work()
        samples, writes = [], []
        draining = peak = 0

        class Writer:
            def __init__(self, i):
                self.i = i

            def write(self, data):
                writes.append((self.i, data))

            async def drain(self):
                nonlocal draining, peak
                draining += 1
                peak = max(peak, draining)
                await asyncio.sleep(0)
                draining -= 1

        async def client(i):
            work.peers[i] = (None, Writer(i))
            await work.head_ready.wait()

        async def sample(phase, active):
            self.assertEqual(active, len(work.peers))
            self.assertFalse(any(t.done() for t in work.tasks))
            samples.append((phase, active))

        work.client, work.sample = client, sample
        try:
            clients = await work.admit()
            self.assertEqual(samples, [("admitting", 64), ("admitting", 128), ("admitted", 129)])
            self.assertEqual(len(clients), 129)
            await work.send(b"split", set(range(129)))
            self.assertCountEqual(writes, [(i, b"split") for i in range(129)])
            self.assertTrue(1 <= peak <= 64)
        finally:
            work.head_ready.set()
            await asyncio.gather(*work.tasks)

    async def test_scaled_fixture_keeps_driver_and_gateway_stops_separate(self):
        for gateway, driver, fds, error in [(257, 30, 12, "RSS 257"), (20, 513, 12, "driver RSS"),
                                            (20, 30, 387, "driver open FDs")]:
            work = self.work()
            work.admin = Mock()
            work.admin.call.return_value = dict(active=0, connections={"active": 0}, bytesIn=0, bytesOut=0)
            with patch.object(sys, "platform", "linux"), patch.object(bench, "process_cost", return_value={}), \
                    patch.object(bench.bench, "memory", return_value=gateway), \
                    patch.object(bench.bench, "open_fds", side_effect=[24, fds]), \
                    patch.object(bench, "driver_memory", return_value={"driverRssMiB": driver}), \
                    contextlib.redirect_stderr(io.StringIO()), self.assertRaisesRegex(AssertionError, error):
                await work.sample("baseline", 0)
            point = work.phases["baseline"]
            self.assertEqual((point["rssMiB"], point["driverRssMiB"]), (gateway, driver))
            self.assertEqual((point["openFds"], point["driverOpenFds"]), (24, fds))

    async def test_scaled_linux_stops_on_high_water_between_samples(self):
        for gateway, driver, error in [(257, 32, "gateway VmHWM"), (40, 513, "driver VmHWM"),
                                       (40, 0, "missing VmHWM"), (0, 32, "missing VmHWM"),
                                       (256, 512, None)]:
            work = self.work()
            work.admin = Mock()
            work.admin.call.return_value = dict(active=0, connections={"active": 0}, bytesIn=0, bytesOut=0)
            costs = [{"processHighWaterMiB": v} if v else {} for v in (gateway, driver)]
            expect = self.assertRaisesRegex(AssertionError, error) if error else contextlib.nullcontext()
            with self.subTest(gateway=gateway, driver=driver), patch.object(sys, "platform", "linux"), \
                    patch.object(bench, "process_cost", side_effect=costs), \
                    patch.object(bench.bench, "memory", return_value=20), \
                    patch.object(bench.bench, "open_fds", return_value=24), \
                    patch.object(bench, "driver_memory", return_value={"driverRssMiB": 16}), \
                    contextlib.redirect_stderr(io.StringIO()), expect:
                await work.sample("baseline", 0)
            if error is None:
                self.assertEqual((work.max_gateway_hwm, work.max_driver_hwm), (256, 512))


class Framing(unittest.IsolatedAsyncioTestCase):
    async def decode(self, parts):
        reader = asyncio.StreamReader()
        for piece in parts:
            reader.feed_data(bench.chunk(piece))
        reader.feed_data(b"0\r\n\r\n")
        reader.feed_eof()
        traffic = {"bytesOut": 0}
        got = [frame async for frame in bench.events(reader, b"\r\n\r\n", traffic)]
        self.assertEqual(traffic["bytesOut"], sum(map(len, parts)))
        return got

    async def test_split_utf8_and_usage_with_multiple_events_per_http_chunk(self):
        first = bench.delta("chat", "松" + "x" * (248 * 1024))
        tail = bench.ending("chat")
        parts = [bench.HEARTBEAT, first, tail, bench.DONE]
        split = first.index("松".encode()) + 1
        got = await self.decode([parts[0] + first[:split], first[split:-1],
                                 first[-1:] + tail[:20], tail[20:] + parts[-1]])
        self.assertEqual(got, parts)

    async def test_split_unicode_escapes_and_surrogate_pair_keep_the_original_bytes(self):
        args = bench.parse(["--mode", "passthrough", "--proxy-head", "unicode"])
        work = bench.Round(args, args.mode, None, None, None, Mock())
        first, tail = work.head, bench.ending(args.mode)
        bmp, pair = first.index(br"\u677e") + 3, work.head_split
        got = await self.decode([first[:bmp], first[bmp:pair], first[pair:-1],
                                 first[-1:] + tail[:20], tail[20:] + bench.DONE])
        self.assertEqual(got, [first, tail, bench.DONE])

    async def test_fail_instead_of_silently_ignoring_oversize_or_truncated_frames(self):
        for raw in (b"data: partial\r\n", b"x" * bench.MAX_EVENT + b"\r\n\r\n"):
            with self.assertRaises(AssertionError):
                await self.decode([raw])

    async def test_tail_snapshots_match_every_delta_and_share_only_the_usage_suffix(self):
        for mode in bench.CALLS:
            args = bench.parse(["--quick", "--mode", mode, "--streams", "2"])
            work = bench.Round(args, mode, None, None, None, Mock())
            work.begin(1)
            work.peers = {i: (None, Mock(drain=AsyncMock())) for i in range(2)}
            work.wait, work.sample = AsyncMock(), AsyncMock()
            suffix = await work.send_snapshots({0, 1})
            work.sample.assert_awaited_once_with("partialTerminal", 2)
            for i, (_, writer) in work.peers.items():
                reader = asyncio.StreamReader()
                for part in writer.writelines.call_args.args[0]:
                    reader.feed_data(part)
                reader.feed_data(suffix + b"0\r\n\r\n")
                reader.feed_eof()
                close, done, item, heartbeat, final = [
                    frame async for frame in bench.events(reader, b"\r\n\r\n")]
                self.assertEqual(heartbeat, bench.HEARTBEAT)
                self.assertEqual(close, bench.delta(mode, work.close_args))
                expected = work.arguments(str(i))
                self.assertEqual(json.loads(done.split(b"data: ")[1])["arguments"], expected)
                self.assertEqual(json.loads(item.split(b"data: ")[1])["item"], bench.call_item(expected))
                terminal = json.loads(final.split(b"\r\n", 1)[1].replace(b"data: ", b""))["response"]
                self.assertEqual(terminal["output"], [bench.call_item(expected)])
                self.assertEqual(terminal["usage"], {"input_tokens": 11, "output_tokens": 7})
                if mode == "tools-snapshot":
                    self.assertEqual((len(expected.encode()), len(final)), (63 * 1024, 248 * 1024))
                else:
                    self.assertEqual(len(expected.encode()), 1024 + 3 * 10 + 2)
                    self.assertNotIn("provider_private", terminal)

    async def test_first_byte_is_observed_once_before_the_event_completes(self):
        reader = asyncio.StreamReader()
        seen = asyncio.Event()
        first = Mock(side_effect=seen.set)
        frames = bench.events(reader, b"\r\n\r\n", first_byte=first)
        reader.feed_data(b"4\r\nd")
        pending = asyncio.create_task(frames.__anext__())
        await asyncio.wait_for(seen.wait(), 2)
        self.assertFalse(pending.done())
        reader.feed_data(b"ata\r\n" + bench.chunk(b": ok\r\n\r\n" + bench.DONE) + b"0\r\n\r\n")
        reader.feed_eof()
        self.assertEqual(await pending, b"data: ok\r\n\r\n")
        self.assertEqual([frame async for frame in frames], [bench.DONE])
        first.assert_called_once_with()

    def test_rewritten_alias_and_event_sequence_are_mandatory(self):
        raw = (b'event: response.output_text.delta\ndata: {"type":"response.output_text.delta",'
               b'"delta":"value","sequence_number":3}\n\n')
        self.assertEqual(bench.translated(raw, "responses", 3), "value")
        with self.assertRaisesRegex(AssertionError, "sequence"):
            bench.translated(raw, "responses", 4)
        with self.assertRaisesRegex(AssertionError, "alias"):
            bench.translated(b'data: {"model":"local-model","choices":[]}\n\n', "chat", 0)


class Totals(unittest.TestCase):
    def setUp(self):
        row = {"requests": 8, "errors": 1, "usageSamples": 7, "inputTokens": 77, "outputTokens": 49}
        self.metrics = {"requests": 9, "errors": 1, "active": 0, "connections": {"active": 0},
                        "llm": dict(row, streams=8),
                        "ai": {"targets": [dict(row, active=0, limited=0)]}}

    def test_legacy_fields_and_cancellations(self):
        self.assertEqual(bench.accounting(self.metrics, "chat", 8, 1, True)["usageSamples"], 7)
        self.metrics["llm"].update(activeStreams=0, peakStreams=8, completedStreams=7,
                                   cancelledStreams=1, failedStreams=0, usageUnknown=1,
                                   firstContentSamples=8)
        self.assertEqual(bench.accounting(self.metrics, "responses", 8, 1, True)["usageUnknown"], 1)
        self.metrics["llm"]["cancelledStreams"] = 0
        with self.assertRaisesRegex(AssertionError, "cancelledStreams"):
            bench.accounting(self.metrics, "responses", 8, 1, True)

    def test_scaled_ai_requires_peak_coverage_and_all_per_stream_outcomes(self):
        row = dict(requests=512, errors=64, usageSamples=448, inputTokens=4928, outputTokens=3136)
        llm = dict(row, streams=512, activeStreams=0, peakStreams=512, usageCoverage=448 / 512,
                   completedStreams=448, cancelledStreams=64, failedStreams=0, usageUnknown=64,
                   firstContentSamples=512)
        totals = dict(requests=513, errors=64, active=0, connections={"active": 0},
                      ai={"targets": [dict(row, limited=0, active=0)]})
        for mode in ("chat", "responses"):
            result = bench.accounting(dict(totals, llm=llm), mode, 512, 64, True)
            self.assertEqual(result["usageCoverage"], 448 / 512)
            for field in ("peakStreams", "firstContentSamples", "cancelledStreams", "usageCoverage"):
                missing = llm.copy()
                del missing[field]
                with self.assertRaises(AssertionError):
                    bench.accounting(dict(totals, llm=missing), mode, 512, 64, True)

    def test_overcounted_usage_or_abandoned_lease_fails(self):
        row = self.metrics["ai"]["targets"][0]
        row["inputTokens"] += 11
        with self.assertRaisesRegex(AssertionError, "inputTokens"):
            bench.accounting(self.metrics, "chat", 8, 1, True)
        row["active"] = 1
        with self.assertRaisesRegex(AssertionError, "active"):
            bench.accounting(self.metrics, "chat", 8, 1, True)

    def test_raw_absence_of_model_metrics_does_not_bypass_gateway_checks(self):
        traffic = {"bytesIn": 700, "bytesOut": 4000}
        metrics = {"requests": 9, "errors": 1, "active": 0, "connections": {"active": 0},
                   "bytesIn": 700, "bytesOut": 4004}

        def verify(**changes):
            return bench.accounting(dict(metrics, **changes), "raw", 8, 1, True, 1, traffic, 4)

        self.assertIsNone(verify())
        for changes in ({"llm": {}}, {"ai": {"targets": []}}, {"bytesIn": 699}, {"bytesOut": 4000},
                        {"connections": {"active": 1}}, {"active": 1}, {"errors": 0}, {"requests": 8}):
            with self.subTest(changes=changes), self.assertRaises(AssertionError):
                verify(**changes)

    def test_cumulative_bytes_and_peak_concurrency_are_independent(self):
        traffic = {"bytesIn": 1800, "bytesOut": 78500}
        for row in (self.metrics, self.metrics["llm"], self.metrics["ai"]["targets"][0]):
            for key, value in row.items():
                if isinstance(value, int):
                    row[key] = value * 2
        self.metrics["llm"].update(traffic, peakStreams=8, activeStreams=0, completedStreams=14,
                                   cancelledStreams=2, firstContentSamples=16)
        self.metrics.update(bytesIn=1800, bytesOut=78504)

        def check():
            return bench.accounting(self.metrics, "chat", 8, 1, True, 2, traffic, 4)

        self.assertEqual(check()["inputTokens"], 154)
        self.metrics["llm"]["peakStreams"] = 16
        with self.assertRaisesRegex(AssertionError, "peakStreams"):
            check()
        self.metrics["llm"]["peakStreams"] = 8
        self.metrics["llm"]["bytesIn"] -= 1
        with self.assertRaisesRegex(AssertionError, "LLM bytesIn"):
            check()
        self.metrics["llm"]["bytesIn"] += 1
        self.metrics["bytesOut"] -= 4
        with self.assertRaisesRegex(AssertionError, "gateway bytesOut"):
            check()

    def test_skip_warmup_and_require_disjoint_median_windows(self):
        rows = [{"mode": "chat", "phases": {"idle": {"rssMiB": rss, "openFds": fds}},
                 "peakSampledRssMiB": 111 + i, "peakOpenFds": 34 + i}
                for i, (rss, fds) in enumerate(zip([90, 32, 57, 34, 43, 46, 38],
                                                   [12, 13, 14, 13, 15, 16, 16]))]
        self.assertIsNone(bench.summary(rows[:-1])["postWarmup"])
        summary = bench.summary(rows)
        self.assertEqual(summary["idleOpenFds"], [12, 13, 14, 13, 15, 16, 16])
        self.assertEqual(summary["peakOpenFds"], 40)
        self.assertEqual(summary["postWarmup"]["openFds"]["delta"], 3)
        self.assertEqual(summary["postWarmup"]["rssMiB"],
                         {"earlyMedian": 34, "lateMedian": 43, "delta": 9})
        for row in rows:
            row["phases"]["idle"].pop("openFds")
            row["peakOpenFds"] = None
        summary = bench.summary(rows)
        self.assertIsNone(summary["idleOpenFds"])
        self.assertIsNone(summary["peakOpenFds"])
        self.assertIsNone(summary["postWarmup"]["openFds"])


@unittest.skipUnless(os.environ.get("GATEPINE_TEST_BINARY"), "set GATEPINE_TEST_BINARY for gateway tests")
class LocalGateway(unittest.TestCase):
    def run_fixture(self, *options):
        binary = Path(os.environ["GATEPINE_TEST_BINARY"]).resolve()
        cmd = [sys.executable, "-B", str(ROOT / "scripts/stream_bench.py"),
               "--binary", str(binary), "--quick", "--idle", "0", *options]
        with tempfile.TemporaryDirectory() as folder:
            env = dict(os.environ, TMPDIR=folder, GATEPINE_AI_MAX_INFLIGHT="invalid-host-value")
            with subprocess.Popen(cmd, env=env, cwd=folder, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE, text=True) as proc:
                try:
                    out, err = proc.communicate(timeout=90)
                except subprocess.TimeoutExpired:
                    proc.terminate()
                    proc.communicate(timeout=40)
                    raise
            self.assertFalse(list(Path(folder).glob("gatepine-stream-*")))
        return proc.returncode, json.loads(out), [json.loads(line) for line in err.splitlines()]

    def test_all_modes_with_live_cutover_and_cancellation(self):
        rc, result, samples = self.run_fixture()
        self.assertEqual(rc, 0, result.get("error"))
        self.assertTrue(result["ok"])
        self.assertNotIn("upstream_tls", result["parameters"])
        self.assertEqual([row["mode"] for row in result["runs"]], list(bench.MODES))
        for row in result["runs"]:
            self.assertNotIn("upstreamTls", row)
            self.assertEqual((row["revision"], row["cancelled"], row["completed"]), (2, 1, 7))
            if row["mode"] == "passthrough":
                self.assertEqual(row["proxyTiming"]["firstByteMs"]["count"], 8)
                self.assertEqual(row["proxyTiming"]["terminalByteMs"]["count"], 7)
            else:
                self.assertNotIn("proxyTiming", row)
            self.assertEqual(row["samples"], sum(s["mode"] == row["mode"] for s in samples))
            for stage, active in (("baseline", 0), ("admitted", 8), ("head", 8), ("midpoint", 8),
                                  ("beforeCancel", 8), ("afterCancel", 7), ("beforeTerminal", 7),
                                  ("drained", 0), ("idle", 0)):
                self.assertEqual(row["phases"][stage]["active"], active)
            if sys.platform.startswith("linux"):
                self.assertGreater(row["peakOpenFds"], row["phases"]["idle"]["openFds"])

    @unittest.skipUnless(shutil.which("openssl") and ssl.HAS_ALPN and ssl.HAS_SNI,
                         "requires openssl and Python TLS with ALPN and SNI")
    def test_upstream_tls_uses_live_gateway_and_preserves_stream_semantics(self):
        with patch.dict(os.environ, GATEPINE_UPSTREAM_CA="unused-host-path"):
            for mode in ("all", "raw"):
                rc, result, _ = self.run_fixture("--mode", mode, "--upstream-tls",
                                                 "--cycles", "2", "--head-kib", "1")
                self.assertEqual(rc, 0, result.get("error"))
                self.assertTrue(result["parameters"]["upstream_tls"])
                self.assertEqual(len(result["runs"]), len(bench.modes(mode)) * 2)
                for row in result["runs"]:
                    transport = row["upstreamTls"]
                    self.assertEqual(transport["alpn"], "http/1.1")
                    self.assertEqual(transport["handshakes"], 8)
                    self.assertEqual(sum(transport["versions"].values()), 8)
                    self.assertGreater(transport["registeredPoolKeys"], 0)
                    self.assertEqual((row["completed"], row["slowReaders"], row["cancelled"]), (7, 1, 1))
                    self.assertEqual(row["revision"], row["cycle"] + 1)
                    self.assertEqual(row["phases"]["drained"]["active"], 0)
                    if row["mode"] == "raw":
                        self.assertIsNone(row["llm"])
                    else:
                        self.assertEqual(row["llm"]["usageSamples"], 7 * row["cycle"])
        rc, result, _ = self.run_fixture("--mode", "raw", "--upstream-tls", "--stop-rss-mib", "1")
        self.assertEqual(rc, 1)
        self.assertIn("stop threshold", result["error"])
        self.assertFalse(result["runs"])

    def test_threshold_stops_and_cleans_up_failed_run(self):
        rc, result, samples = self.run_fixture("--mode", "chat", "--stop-rss-mib", "1")
        self.assertEqual(rc, 1)
        self.assertFalse(result["ok"])
        self.assertIn("stop threshold", result["error"])
        self.assertEqual(samples[-1]["phase"], "baseline")

    @unittest.skipUnless(os.environ.get("GATEPINE_TEST_SSE_SCALE") == "1",
                         "opt in to 512 concurrent streams with GATEPINE_TEST_SSE_SCALE=1")
    def test_scaled_single_modes_keep_the_peak_across_two_complete_cycles(self):
        for mode in ("chat", "responses", "raw"):
            with self.subTest(mode=mode):
                rc, result, _ = self.run_fixture("--mode", mode, "--streams", "512",
                                                 "--head-kib", "1", "--cycles", "2")
                self.assertEqual(rc, 0, result.get("error"))
                self.assertEqual(result["scale"]["fdBudgetPerProcess"], 1152)
                self.assertEqual(len(result["runs"]), 2)
                for cycle, row in enumerate(result["runs"], 1):
                    self.assertEqual(row["revision"], cycle + 1)
                    self.assertEqual((row["slowReaders"], row["cancelled"], row["completed"]), (64, 64, 448))
                    self.assertGreater(row["peakSampledDriverRssMiB"], 0)
                    for phase, count in (("admitted", 512), ("head", 512), ("midpoint", 512),
                                         ("afterCancel", 448), ("drained", 0), ("idle", 0)):
                        self.assertEqual(row["phases"][phase]["active"], count)
                    if sys.platform.startswith("linux"):
                        self.assertGreaterEqual(row["peakDriverOpenFds"], 1024)
                        for key in ("maxProcessHighWaterMiB", "maxDriverHighWaterMiB"):
                            self.assertGreater(row[key], 0)
                        self.assertLessEqual(row["maxProcessHighWaterMiB"], result["parameters"]["stop_rss_mib"])
                        self.assertLessEqual(row["maxDriverHighWaterMiB"], result["scale"]["driverRssLimitMiB"])
                        self.assertGreaterEqual(row["peakOpenFds"], 1024)
                    if mode == "raw":
                        self.assertIsNone(row["llm"])
                        self.assertEqual(row["proxyTiming"]["terminalByteMs"]["count"], 448)
                    else:
                        self.assertEqual(row["llm"]["peakStreams"], 512)
                        self.assertEqual(row["llm"]["usageSamples"], cycle * 448)
                        self.assertEqual(row["llm"]["firstContentSamples"], cycle * 512)

    def test_function_controls_use_one_stream_per_request_and_one_usage_per_completion(self):
        rc, result, _ = self.run_fixture("--mode", "tools")
        self.assertEqual(rc, 0, result.get("error"))
        self.assertEqual([r["mode"] for r in result["runs"]], list(bench.RESPONSES))
        for row in result["runs"]:
            self.assertEqual((row["revision"], row["cancelled"], row["completed"]), (2, 1, 7))
            self.assertEqual(row["responseTiming"]["firstContentMs"]["count"], 8)
            self.assertEqual(row["responseTiming"]["terminalEventMs"]["count"], 7)
            self.assertGreater(row["phases"]["head"]["driverRssMiB"], 0)
            self.assertEqual(row["llm"]["usageCoverage"], 7 / 8)
            self.assertEqual(row["llm"]["firstContentSamples"], 8)
            if row["mode"] in bench.CALLS:
                self.assertEqual(row["phases"]["toolAdded"]["active"], 8)
                self.assertEqual(row["phases"]["partialTerminal"]["active"], 7)
                expected = 63 * 1024 if row["mode"] == "tools-snapshot" else 1056
                self.assertEqual(row["argumentBytesPerCompletedStream"], expected)

    def test_raw_proxy_lifetime_and_byte_counts_during_hot_updates(self):
        rc, result, samples = self.run_fixture("--mode", "raw", "--cycles", "2")
        self.assertEqual(rc, 0, result.get("error"))
        self.assertTrue(all("activeStreams" not in s for s in samples))
        for n, row in enumerate(result["runs"], 1):
            self.assertEqual((row["mode"], row["headKiB"], row["revision"]), ("raw", 60, n + 1))
            self.assertIsNone(row["llm"])
            self.assertEqual((row["slowReaders"], row["cancelled"], row["completed"]), (1, 1, 7))
            for phase, active in (("head", 8), ("afterCancel", 7), ("drained", 0), ("idle", 0)):
                self.assertEqual(row["phases"][phase]["active"], active)
            for key, count in (("firstByteMs", 8), ("terminalByteMs", 7)):
                values = row["proxyTiming"][key]
                self.assertEqual(values["count"], count)
                self.assertGreaterEqual(values["max"], values["median"])
                self.assertGreaterEqual(values["median"], 0)
            self.assertGreater(row["traffic"]["bytesOut"], 8 * 60 * 1024)
            self.assertGreater(row["traffic"]["bytesIn"], 0)
        self.assertEqual(result["runs"][0]["traffic"], result["runs"][1]["traffic"])

    def test_proxy_escaped_text_preserves_traffic_and_usage(self):
        baseline = None
        for pattern in ("escaped", "unicode"):
            for mode in bench.PROXIES:
                with self.subTest(pattern=pattern, mode=mode):
                    rc, result, _ = self.run_fixture("--mode", mode, "--head-kib", "63", "--proxy-head", pattern)
                    self.assertEqual(rc, 0, result.get("error"))
                    self.assertEqual(result["parameters"]["proxy_head"], pattern)
                    row, = result["runs"]
                    if baseline is None:
                        baseline = row["traffic"]
                    self.assertEqual(row["traffic"], baseline)
                    if mode == bench.RAW:
                        self.assertIsNone(row["llm"])
                    else:
                        usage = row["llm"]
                        self.assertEqual((usage["usageSamples"], usage["inputTokens"], usage["outputTokens"]),
                                         (7, 77, 49))

    @unittest.skipUnless(sys.platform.startswith("linux"), "requires Linux /proc")
    def test_descriptor_ceiling_stops_before_load(self):
        rc, result, samples = self.run_fixture("--mode", "chat", "--stop-open-fds", "1")
        self.assertEqual(rc, 1)
        self.assertIn("open FDs", result["error"])
        self.assertEqual((result["cycle"], samples[-1]["phase"]), (1, "baseline"))

    def test_cycles_keep_one_revision_history_and_accounting_context(self):
        for mode, extra in (("responses", []), ("passthrough", ["--steady"])):
            with self.subTest(mode=mode):
                rc, result, samples = self.run_fixture("--mode", mode, "--cycles", "2", *extra)
                self.assertEqual(rc, 0, result.get("error"))
                first, last = result["runs"]
                self.assertEqual([first["cycle"], last["cycle"]], [1, 2])
                self.assertEqual(last["phases"]["baseline"]["revision"], first["revision"])
                self.assertEqual(last["revision"], 1 if extra else 3)
                self.assertEqual(last["llm"]["requests"], 16)
                self.assertEqual(last["llm"]["usageSamples"], 16 if extra else 14)
                self.assertEqual(last["samples"], sum(s["cycle"] == 2 for s in samples))
                for key in ("bytesIn", "bytesOut"):
                    self.assertGreater(last["traffic"][key], 0)
                    self.assertEqual(last["llm"][key], first["traffic"][key] + last["traffic"][key])
                    self.assertEqual(last["phases"]["baseline"][key], first["phases"]["idle"][key])
                summary, = result["summaries"]
                self.assertEqual(summary["cycles"], 2)
                self.assertEqual(summary["idleRssMiB"],
                                 [row["phases"]["idle"]["rssMiB"] for row in (first, last)])


if __name__ == "__main__":
    unittest.main()
