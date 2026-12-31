"""Verify directory links through an isolated gateway, including stripped mounts."""
import contextlib
import http.client
import http.server
import os
from pathlib import Path
import socket
import sys
import time
import tempfile
import unittest
from urllib.parse import urljoin

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.smoke import (  # noqa: E402
    HOST, LOCAL, HttpOrigin, fetch, fixture_ports, gateway, random_password, running_server,
)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
PAGE = b'<script src="./app.js"></script>'


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY to run static directory checks")
class DirectoryIndex(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        stack = contextlib.ExitStack()
        cls.addClassCleanup(stack.close)
        root = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-directory-")))
        site = root / "sites/portal"
        (site / "docs").mkdir(parents=True)
        for directory, script in [(site, b"home"), (site / "docs", b"guide")]:
            (directory / "index.html").write_bytes(PAGE)
            (directory / "app.js").write_bytes(script)
        cls.large = bytes(range(256)) * 320
        (site / "large.bin").write_bytes(cls.large)
        with (site / "slow.bin").open("wb") as sparse:
            sparse.truncate(32 * 1024 * 1024)
        origin = running_server(stack, http.server.ThreadingHTTPServer, HttpOrigin)
        ports = fixture_ports()
        cls.port = ports["web"]
        guest = stack.enter_context(gateway(BINARY, root, ports["admin"], False))
        admin = guest.session("owner", random_password(), "admin", bootstrap=True)
        static = dict(listenerId="web", host=HOST, action="static", mount="portal", spa=True)
        config = {
            "listeners": [dict(id="web", protocol="http", bind=LOCAL, port=cls.port)],
            "services": [dict(id="backend", protocol="http", endpoints=[
                dict(host=LOCAL, port=origin.server_port),
            ])],
            "routes": [
                dict(static, id="site", pathPrefix="/"),
                dict(static, id="mounted", pathPrefix="/app", stripPrefix=True),
                dict(static, id="exact", pathPrefix="/landing", stripPrefix=True, exactPath=True),
                dict(id="api", listenerId="web", host=HOST, pathPrefix="/api",
                     action="proxy", serviceId="backend", stripPrefix=True),
            ],
        }
        admin.call("/publish", dict(baseRevision=0, config=config, reason="Static directory checks"))
        cls.admin = admin

    def test_known_length_http1_ends_on_the_last_data_frame(self):
        # A fixed-length writer can stop polling immediately after the last
        # data frame. A fully received file must not then be logged as 499.
        for path, status, method, headers, data in [
            ("/", 200, "GET", {}, PAGE),
            ("/app/large.bin", 200, "GET", {}, self.large),
            ("/app/large.bin", 206, "GET", {"Range": "bytes=7-23"}, self.large[7:24]),
            ("/app/large.bin", 206, "GET", {"Range": "bytes=9-69999"}, self.large[9:70000]),
            ("/app/large.bin", 200, "HEAD", {}, b""),
        ]:
            with self.subTest(path=path, method=method, status=status, size=len(data)):
                before = self.admin.call("/metrics")
                _, response = fetch(self.port, path, status, method=method, headers=headers)
                self.assertEqual(response, data)
                deadline = time.monotonic() + 2
                while True:
                    after = self.admin.call("/metrics")
                    if after["requests"] > before["requests"] or time.monotonic() >= deadline:
                        break
                    time.sleep(.01)
                self.assertEqual(after["requests"], before["requests"] + 1)
                self.assertEqual(after["logs"][0]["status"], status)
                self.assertEqual(after["logs"][0]["reason"], "static")
                self.assertEqual(after["errors"], before["errors"])
                self.assertEqual(after["bytesOut"] - before["bytesOut"], len(data))

    def test_interrupted_download_is_still_a_cancellation(self):
        before = self.admin.call("/metrics")
        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.port, timeout=5)) as client:
            client.connect()
            client.sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
            client.request("GET", "/slow.bin", headers={"Host": HOST})
            with client.getresponse() as response:
                self.assertEqual(response.status, 200)
                total = int(response.headers["Content-Length"])
                self.assertEqual(len(response.read(512)), 512)
        deadline = time.monotonic() + 3
        while True:
            after = self.admin.call("/metrics")
            if after["requests"] > before["requests"] or time.monotonic() >= deadline:
                break
            time.sleep(.01)
        self.assertEqual(after["requests"], before["requests"] + 1)
        self.assertEqual(after["logs"][0]["status"], 499)
        self.assertEqual(after["logs"][0]["reason"], "cancelled")
        self.assertLess(after["bytesOut"] - before["bytesOut"], total)

    def test_relative_assets_follow_one_same_site_redirect(self):
        query = "?lang=zh&next=%2Fa%3Fb&lang=en"
        for directory, script in [("/docs", b"guide"), ("/app", b"home"),
                                  ("/app/docs", b"guide"), ("/app/d%6Fcs", b"guide")]:
            for method in ("GET", "HEAD"):
                with self.subTest(directory=directory, method=method):
                    headers, body = fetch(self.port, directory + query, 308, method=method)
                    location = headers["Location"]
                    self.assertEqual(location, directory + "/" + query)
                    self.assertEqual(body, b"")
                    headers, body = fetch(self.port, location, method=method)
                    self.assertNotIn("Location", headers)
                    self.assertEqual(body, PAGE if method == "GET" else b"")
                    self.assertEqual(fetch(self.port, urljoin(location, "./app.js"))[1], script)

    def test_no_redirect_for_spa_exact_route_file_missing_asset_or_api(self):
        for path, status, body in [
            ("/app/virtual", 200, PAGE), ("/landing", 200, PAGE),
            ("/app/docs/index.html", 200, PAGE), ("/app/missing.js", 404, None),
            ("/api/missing", 404, b"origin:/missing"), ("/api/docs", 200, b"origin:/docs"),
        ]:
            with self.subTest(path=path):
                headers, actual = fetch(self.port, path, status)
                self.assertNotIn("Location", headers)
                if body is not None:
                    self.assertEqual(actual, body)

    def test_directory_redirect_uses_only_validated_path_and_query(self):
        headers, _ = fetch(self.port, "/app/docs?next=//other.example", 308,
                           headers={"X-Forwarded-Host": "other.example"})
        self.assertEqual(headers["Location"], "/app/docs/?next=//other.example")
        for path in ["//other.example/docs", "/app/%2Fdocs", "/app/%5Cdocs", "/app//docs"]:
            with self.subTest(path=path):
                headers, _ = fetch(self.port, path, 400)
                self.assertNotIn("Location", headers)
