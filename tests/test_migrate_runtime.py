"""Publish offline drafts in a disposable loopback gateway and verify actual traffic."""
import contextlib
import http.server
import os
from pathlib import Path
import socket
import socketserver
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.migrate import higress, nginx  # noqa: E402
from scripts.smoke import (  # noqa: E402
    HOST, LOCAL, TIMEOUT, Datagram, HalfClose, HttpOrigin, fetch, fixture_ports,
    gateway, random_password, running_server,
)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY to verify generated configurations")
class MigrationTraffic(unittest.TestCase):
    def test_generated_redirect_is_local_and_keeps_the_original_query(self):
        class RecordingOrigin(HttpOrigin):
            def parse_request(self):
                if not super().parse_request():
                    return False
                self.server.received.append((self.command, self.path))
                return True

        with contextlib.ExitStack() as stack:
            folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gp-import-slash-"))
            origin = running_server(stack, http.server.ThreadingHTTPServer, RecordingOrigin)
            origin.received = []
            ports = fixture_ports()
            port = ports["web"]
            guest = stack.enter_context(gateway(BINARY, folder, ports["admin"], False))
            admin = guest.session("owner", random_password(), "admin", bootstrap=True)
            report = nginx(f"""server {{
                listen {port};
                server_name {HOST};
                location /catalog/ {{proxy_pass http://{LOCAL}:{origin.server_port}/v2/;}}
                location = /legacy {{return 301 https://{HOST}/current;}}
            }}""")
            self.assertFalse(report["skipped"])
            change = dict(config=report["config"], baseRevision=0, reason="Imported local redirect")
            self.assertTrue(admin.call("/preview", change)["changes"])
            admin.call("/publish", change)
            query = "?key=1&key=&q=a+b%2Fc%2f&next=https%3A%2F%2Fexample.test"
            for method in ("GET", "HEAD", "POST"):
                with self.subTest(method=method):
                    headers, body = fetch(port, "/catalog" + query, 301, method,
                                          headers={"Host": HOST.upper() + ":80"})
                    self.assertEqual(headers.get_all("Location"), ["/catalog/" + query])
                    self.assertEqual(body, b"")
            for path in ("/catalog", "/catalog?"):
                self.assertEqual(fetch(port, path, 301)[0].get_all("Location"), ["/catalog/"])
            for suffix, status in [("?q=%x1", 400), ("?q=" + "a" * (16385 - len("/catalog/?q=")), 414)]:
                self.assertNotIn("Location", fetch(port, "/catalog" + suffix, status)[0])
            fixed, _ = fetch(port, "/legacy" + query, 301)
            self.assertEqual(fixed.get_all("Location"), [f"https://{HOST}/current"])
            fetch(port, "/catalogx", 404)
            fetch(port, "/catalog", 404, headers={"Host": "other.example.test"})
            self.assertEqual(origin.received, [])
            self.assertEqual(fetch(port, "/catalog/" + query)[1], ("origin:/v2/" + query).encode())
            self.assertEqual(origin.received, [("GET", "/v2/" + query)])

    def test_host_port_does_not_change_the_selected_listener_or_site(self):
        class RecordingOrigin(HttpOrigin):
            def do_GET(self):
                self.server.received.append((self.headers.get_all("Host"), self.path))
                super().do_GET()

        with contextlib.ExitStack() as stack:
            folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gp-import-host-"))
            origin = running_server(stack, http.server.ThreadingHTTPServer, RecordingOrigin)
            origin.received = []
            ports = fixture_ports()
            first, second = ports["web"], ports["tunnel"]
            guest = stack.enter_context(gateway(BINARY, folder, ports["admin"], False))
            admin = guest.session("owner", random_password(), "admin", bootstrap=True)
            peer, fixed = "other.example.test", "Origin.Example.test:80"

            def site(port, host, value, path):
                return f"""server {{
                    listen {LOCAL}:{port};
                    server_name {host};
                    location = /check {{
                        proxy_set_header Host {value};
                        proxy_pass http://{LOCAL}:{origin.server_port}{path};
                    }}
                }}"""

            report = nginx(site(first, HOST, "$http_host", "/raw")
                           + site(first, peer, "$host", "/name")
                           + site(second, HOST, fixed, "/fixed"))
            self.assertFalse(report["skipped"])
            change = {"config": report["config"], "baseRevision": 0, "reason": "Imported host modes"}
            self.assertTrue(admin.call("/preview", change)["changes"])
            admin.call("/publish", change)
            expected = []
            for port, incoming, upstream, path in [
                (first, f"{HOST}:{second}", f"{HOST}:{second}", "/raw"),
                (first, f"{peer.upper()}.:{second}", peer, "/name"),
                (second, f"{HOST}:{first}", fixed, "/fixed"),
                (first, f"{HOST.upper()}.:00080", f"{HOST.upper()}.:00080", "/raw"),
            ]:
                with self.subTest(port=port, incoming=incoming):
                    query = "?page=2&page=3"
                    _, body = fetch(port, "/check" + query, headers={"Host": incoming})
                    self.assertEqual(body, ("origin:" + path + query).encode())
                    expected.append(([upstream], path + query))
                    self.assertEqual(origin.received, expected)
            fetch(second, "/check", 404, headers={"Host": f"{peer}:{first}"})
            self.assertEqual(origin.received, expected)

    def test_preview_publish_serve_and_switch_sources(self):
        with contextlib.ExitStack() as stack:
            folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-migration-"))
            http_port = running_server(stack, http.server.ThreadingHTTPServer, HttpOrigin).server_port
            tcp = running_server(stack, socketserver.ThreadingTCPServer, HalfClose).server_address[1]
            udp = running_server(stack, socketserver.ThreadingUDPServer, Datagram).server_address[1]
            ports = fixture_ports()
            web, stream = ports["web"], ports["stream"]
            guest = stack.enter_context(gateway(BINARY, folder, ports["admin"], False))
            admin = guest.session("owner", random_password(), "admin", bootstrap=True)
            report = nginx(f"""
              http {{
                server {{
                  listen {web};
                  server_name {HOST};
                  location /api/ {{
                    allow 127.0.0.0/8; deny all;
                    proxy_pass http://{LOCAL}:{http_port}/internal/;
                  }}
                  location = /api {{proxy_pass http://{LOCAL}:{http_port}/;}}
                  location = / {{proxy_pass http://{LOCAL}:{http_port}/home;}}
                  location = /retired {{return 301 https://{HOST}/replacement;}}
                  location /legacy {{return 308 https://{HOST}/new;}}
                  location /private {{deny {LOCAL}; proxy_pass http://{LOCAL}:{http_port};}}
                }}
              }}
              stream {{
                upstream backend {{server {LOCAL}:{tcp};}}
                server {{listen {stream}; proxy_pass backend; proxy_half_close on;}}
                server {{listen {stream} udp reuseport; proxy_pass {LOCAL}:{udp}; proxy_timeout 5s;}}
              }}""")
            self.assertFalse(report["skipped"])
            draft = {"config": report["config"], "baseRevision": 0, "reason": "Loopback Nginx import"}
            self.assertTrue(admin.call("/preview", draft)["changes"])
            live = admin.call("/publish", draft)
            self.assertEqual(fetch(web, "/api/one?page=4")[1], b"origin:/internal/one?page=4")
            self.assertEqual(fetch(web, "/api?page=4")[1], b"origin:/?page=4")
            self.assertEqual(fetch(web, "/")[1], b"origin:/home")
            self.assertEqual(fetch(web, "/retired", 301)[0]["Location"], f"https://{HOST}/replacement")
            fetch(web, "/retired/sub", 404)
            self.assertEqual(fetch(web, "/legacy", 308)[0]["Location"], f"https://{HOST}/new")
            fetch(web, "/apix", 404)
            fetch(web, "/private", 403)
            with socket.create_connection((LOCAL, stream), TIMEOUT) as client:
                client.sendall(b"hello")
                client.shutdown(socket.SHUT_WR)
                with client.makefile("rb") as response:
                    self.assertEqual(response.read(), b"hello/finished")
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as client:
                client.settimeout(TIMEOUT)
                client.connect((LOCAL, stream))
                client.send(b"test")
                self.assertEqual({client.recv(100), client.recv(100)}, {b"A:test", b"B:test"})
            path = dict(matchType="PRE", matchValue="/orders", caseSensitive=True)
            report = higress([
                dict(domains=[HOST], methods=["GET"], path=path, services=[{"name": "api.static"}],
                     rewrite=dict(enabled=True, path="/catalog")),
                dict(domains=[HOST], methods=["POST"], path=path,
                     redirect=dict(enabled=True, status=307, url=f"https://{HOST}/new")),
            ], [dict(name="api", type="static", domain=f"{LOCAL}:{http_port}")], web)
            self.assertFalse(report["skipped"])
            draft = {"config": report["config"], "baseRevision": live["revision"],
                     "reason": "Loopback Higress import"}
            self.assertTrue(admin.call("/preview", draft)["changes"])
            admin.call("/publish", draft)
            self.assertEqual(fetch(web, "/orders/1")[1], b"origin:/catalog/1")
            self.assertEqual(fetch(web, "/orders/1", 307, "POST")[0]["Location"], f"https://{HOST}/new")
            fetch(web, "/orders/1", 404, "DELETE")
            fetch(web, "/api/one", 404)
