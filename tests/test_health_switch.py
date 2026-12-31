# /// script
# requires-python = ">=3.9"
# dependencies = ["h2==4.3.0"]
# ///
"""Periodic virtual-host health checks. Run via uv for h2c and TLS HTTP/2 too."""

from collections import Counter
import contextlib
import http.server
import os
from pathlib import Path
import shutil
import socketserver
import ssl
import sys
import tempfile
import threading
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (HOST, LOCAL, HttpOrigin, fetch, fixture_ports, gateway,
                           make_cert, random_password, running_server)

try:
    from h2.config import H2Configuration
    from h2.connection import H2Connection
    from h2.events import ConnectionTerminated, RequestReceived
except ModuleNotFoundError as error:
    if error.name != "h2":
        raise
    H2Connection = None

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
OPENSSL = shutil.which("openssl")
A, B = "a.example.test", "b.example.test:8443"
BUSINESS = "shop.example.test"


def reply(server, sock, path, authority):
    sni = getattr(sock, "probe_sni", None)
    alpn = sock.selected_alpn_protocol() if isinstance(sock, ssl.SSLSocket) else None
    with server.lock:
        down = A if server.swapped else B
        status = 404 if path == "/ready" and authority == down else 200
        server.hits[path, authority, sni, alpn, status] += 1
    return status


class Origin(HttpOrigin):
    def do_GET(self):
        self.send_response(reply(self.server, self.request, self.path, self.headers.get("Host")))
        self.send_header("Content-Length", "0")
        self.end_headers()


class H2Origin(socketserver.BaseRequestHandler):
    def handle(self):
        connection = H2Connection(H2Configuration(client_side=False, header_encoding="ascii"))
        connection.initiate_connection()
        self.request.settimeout(25)
        try:
            self.request.sendall(connection.data_to_send())
            while data := self.request.recv(16384):
                for event in connection.receive_data(data):
                    if isinstance(event, ConnectionTerminated):
                        return
                    if isinstance(event, RequestReceived):
                        fields = dict(event.headers)
                        status = reply(self.server, self.request, fields[":path"], fields[":authority"])
                        connection.send_headers(event.stream_id, [(":status", str(status))], end_stream=True)
                self.request.sendall(connection.data_to_send())
        except (TimeoutError, ConnectionError):
            return


@unittest.skipUnless(BINARY and OPENSSL, "set GATEPINE_TEST_BINARY and install openssl")
class HealthSwitch(unittest.TestCase):
    def test_periodic_probe_swap_without_config_changes(self):
        with contextlib.ExitStack() as stack:
            folder = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="gatepine-health-")))
            make_cert(folder, OPENSSL)
            self.groups = {}
            services, routes = [], []
            for wire in (["http", "https", "h2c", "h2"] if H2Connection else ["http", "https"]):
                secure = wire in {"https", "h2"}
                tls, alpn, sni = None, None, None
                if secure:
                    sni, alpn = HOST, "h2" if wire == "h2" else "http/1.1"
                    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
                    tls.load_cert_chain(folder / "test.crt", folder / "test.key")
                    tls.set_alpn_protocols([alpn])
                    tls.set_servername_callback(lambda sock, name, _: setattr(sock, "probe_sni", name))
                handler = H2Origin if wire in {"h2", "h2c"} else Origin
                origin = running_server(stack, http.server.ThreadingHTTPServer, handler, tls)
                origin.lock, origin.hits, origin.swapped = threading.Lock(), Counter(), False
                port = origin.server_address[1]
                default = f"{sni or LOCAL}:{port}"
                self.groups[wire] = (origin, default, sni, alpn)
                for site, host in (("a", A), ("b", B), ("default", None)):
                    key = f"{wire}-{site}"
                    service = {"id": key, "protocol": "https" if secure else wire,
                               "endpoints": [{"host": LOCAL, "port": port}],
                               "healthPath": "/ready", "preserveHost": True}
                    if host:
                        service["healthHost"] = host
                    if secure:
                        service["serverName"] = sni
                    services.append(service)
                    routes.append({"id": key, "listenerId": "web", "action": "proxy",
                                   "host": BUSINESS, "pathPrefix": f"/{key}", "serviceId": key})

            ports = fixture_ports()
            env = {"GATEPINE_UPSTREAM_CA": str(folder / "root.ca")}
            guest = stack.enter_context(gateway(BINARY, folder, ports["admin"], False, extra_env=env))
            self.admin = guest.session("local", random_password(), "admin", bootstrap=True)
            listener = {"id": "web", "protocol": "http", "bind": LOCAL, "port": ports["web"]}
            config = {"listeners": [listener], "services": services, "routes": routes}
            result = self.admin.call("/publish", {"config": config, "baseRevision": 0,
                                                   "reason": "Loopback virtual-host probes"})
            self.assertEqual(result["revision"], 1)

            # Business successes would reset the failure streak. Send traffic
            # only at phase boundaries and never republish to drive a sweep.
            for cycle, down in enumerate((None, None, "b", "b", None, "a"), start=1):
                self.observe(cycle, down)
                if cycle not in (3, 6):
                    continue
                for wire, (origin, _, sni, alpn) in self.groups.items():
                    expected = Counter()
                    for site in ("a", "b", "default"):
                        path = f"/{wire}-{site}"
                        fetch(ports["web"], path, 503 if site == down else 200, headers={"Host": BUSINESS})
                        if site != down:
                            expected[path, BUSINESS, sni, alpn, 200] += 1
                    with origin.lock:
                        self.assertEqual(origin.hits, expected, wire)
                        origin.hits.clear()
                        origin.swapped = True

    def observe(self, cycle, down):
        expected = {f"{wire}-{site}": site != down for wire in self.groups
                    for site in ("a", "b", "default")}
        deadline = time.monotonic() + 18
        for wire, (origin, default, sni, alpn) in self.groups.items():
            failed = B if cycle <= 3 else A
            wanted = Counter(("/ready", host, sni, alpn, 404 if host == failed else 200)
                             for host in (A, B, default))
            while True:
                with origin.lock:
                    if sum(origin.hits.values()) >= 3 or time.monotonic() >= deadline:
                        self.assertEqual(origin.hits, wanted, (wire, cycle))
                        origin.hits.clear()
                        break
                time.sleep(0.05)
        # A receipt precedes transmission of the response. Allow the scheduler
        # to process all replies, but never wait through another 10-second tick.
        deadline = time.monotonic() + 2
        while True:
            time.sleep(0.1)
            rows = self.admin.call("/metrics")["health"]
            health = {row["service"]: row["healthy"] for row in rows}
            if health == expected or time.monotonic() >= deadline:
                self.assertEqual(health, expected, cycle)
                return


if __name__ == "__main__":
    unittest.main()
