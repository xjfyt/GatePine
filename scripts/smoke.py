#!/usr/bin/env python3
"""GatePine end-to-end regression using one isolated instance on loopback.

Run after cargo build. Python 3.9+ suffices. OpenSSL or LibreSSL is used to
issue a temporary certificate when available. CI can require it with --require-tls.
All state and credentials are generated afresh, with no external service calls.
"""
import argparse
import contextlib
import copy
import http.client
import http.server
import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import socket
import socketserver
import ssl
import subprocess
import tempfile
import threading
import time


ROOT = Path(__file__).resolve().parents[1]
LOCAL = "127.0.0.1"
HOST = "portal.example.test"
TIMEOUT = 12
PAGE = b"<!doctype html><title>GatePine probe</title>"
CHUNK = b"data: first\n\n"
TAIL = b"data: last\n\n"


def check(condition, message):
    if not condition:
        raise AssertionError(message)


def passed(message):
    print(f"PASS  {message}", flush=True)


def random_password():
    return secrets.token_urlsafe(24) + "aA8!"


class HttpOrigin(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path == "/events":
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            # The sender never finishes until the proxy delivers the first event.
            for chunk in (CHUNK, TAIL):
                self.wfile.write(b"%x\r\n" % len(chunk) + chunk + b"\r\n")
                self.wfile.flush()
                if chunk == CHUNK and not self.server.release.wait(TIMEOUT):
                    self.close_connection = True
                    return
            self.wfile.write(b"0\r\n\r\n")
            return
        body = ("origin:" + self.path).encode()
        self.send_response(404 if self.path == "/missing" else 200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class HalfClose(socketserver.BaseRequestHandler):
    def handle(self):
        self.request.settimeout(TIMEOUT)
        while True:
            data = self.request.recv(1024)
            if not data:
                self.request.sendall(b"/finished")
                return
            self.request.sendall(data)


class Datagram(socketserver.BaseRequestHandler):
    def handle(self):
        data, sock = self.request
        for prefix in (b"A:", b"B:"):
            sock.sendto(prefix + data, self.client_address)


def running_server(stack, cls, handler, tls=None):
    server = stack.enter_context(cls((LOCAL, 0), handler))
    if tls is not None:
        server.socket = tls.wrap_socket(server.socket, server_side=True)
    server.release = threading.Event()
    thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
    thread.start()
    stack.callback(thread.join)
    stack.callback(server.shutdown)
    stack.callback(server.release.set)
    return server


def make_cert(folder, executable):
    config = folder / "test.cnf"
    cert, key = folder / "test.crt", folder / "test.key"
    ca, ca_key, csr = folder / "root.ca", folder / "ca.key", folder / "test.csr"
    config.write_text(f"""[req]
prompt = no
distinguished_name = dn
[dn]
CN = {HOST}
[ca]
basicConstraints = critical,CA:TRUE,pathlen:0
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
[ext]
subjectAltName = DNS:{HOST}
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid,issuer
""", encoding="ascii")

    def issue(*args):
        subprocess.run([executable, *args], check=True, stdout=subprocess.DEVNULL,
                       stderr=subprocess.PIPE, timeout=30)

    request = ["req", "-new", "-nodes", "-newkey", "rsa:2048", "-sha256", "-config", str(config)]
    issue(*request, "-x509", "-days", "2", "-extensions", "ca", "-subj", "/CN=GatePine Probe CA",
          "-out", str(ca), "-keyout", str(ca_key))
    issue(*request, "-out", str(csr), "-keyout", str(key))
    issue("x509", "-req", "-in", str(csr), "-CA", str(ca), "-CAkey", str(ca_key),
          "-set_serial", "1", "-days", "2", "-sha256", "-out", str(cert),
          "-extfile", str(config), "-extensions", "ext")
    server = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    server.load_cert_chain(cert, key)
    client = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    client.load_verify_locations(cafile=str(ca))
    return server, client, {
        "id": "probe-cert", "certPem": cert.read_text(), "keyPem": key.read_text()
    }


class HttpTLS(http.client.HTTPConnection):
    """Dial only LOOPBACK while negotiating and authenticating the fixture SNI."""
    def __init__(self, port, context):
        super().__init__(LOCAL, port, timeout=TIMEOUT)
        self.context = context

    def connect(self):
        super().connect()
        self.sock = self.context.wrap_socket(self.sock, server_hostname=HOST)


def fetch(port, path, expected=200, method="GET", tls=None, headers=None):
    conn = (HttpTLS(port, tls) if tls else
            http.client.HTTPConnection(LOCAL, port, timeout=TIMEOUT))
    with contextlib.closing(conn):
        fields = {"Host": HOST, "Accept": "text/html", **(headers or {})}
        conn.request(method, path, headers=fields)
        result = conn.getresponse()
        data = result.read()
        check(result.status == expected, f"{method} {path} got {result.status}, expected {expected}")
        return result.headers, data


def check_sse(port, origin):
    origin.release.clear()
    conn = http.client.HTTPConnection(LOCAL, port, timeout=TIMEOUT)
    with contextlib.closing(conn):
        try:
            conn.request("GET", "/api/events", headers={"Host": HOST})
            response = conn.getresponse()
            check(response.status == 200, "SSE response status")
            check(response.getheader("Content-Type", "").startswith("text/event-stream"), "SSE type")
            check(response.read(len(CHUNK)) == CHUNK, "SSE first segment")
        finally:
            origin.release.set()
        check(response.read() == TAIL, "SSE final segment")


def check_streams(port):
    payload = b"gatepine\x00echo"
    with socket.create_connection((LOCAL, port), timeout=TIMEOUT) as stream:
        stream.sendall(payload)
        stream.shutdown(socket.SHUT_WR)
        with stream.makefile("rb") as body:
            check(body.read() == payload + b"/finished", "TCP half-close and reply")
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp:
        udp.settimeout(TIMEOUT)
        udp.connect((LOCAL, port))
        for n in (1, 2):
            data = payload + bytes([n])
            udp.send(data)
            actual = {udp.recv(256), udp.recv(256)}
            check(actual == {b"A:" + data, b"B:" + data}, "UDP multi-reply mapping")


def fixture_ports():
    # Keep reservations until all ports have been assigned, including both
    # transports of the shared listener. Release them before starting GatePine.
    with contextlib.ExitStack() as stack:
        ports = {}
        for name in ("admin", "web", "secure", "tunnel", "stream"):
            for _ in range(25):
                sock = stack.enter_context(socket.socket())
                sock.bind((LOCAL, 0))
                port = sock.getsockname()[1]
                if name == "stream":
                    udp = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
                    try:
                        udp.bind((LOCAL, port))
                    except OSError:
                        continue
                ports[name] = port
                break
            else:
                raise RuntimeError(f"could not allocate loopback port for {name}")
        return ports


class Admin:
    def __init__(self, port, token=None):
        self.port, self.token = port, token

    def call(self, path, body=None, method=None, expected=(200, 201, 204)):
        method = method or ("POST" if body is not None else "GET")
        headers = {"Content-Type": "application/json"}
        if self.token:
            headers["Authorization"] = "Bearer " + self.token
        conn = http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)
        encoded = None if body is None else json.dumps(body).encode()
        with contextlib.closing(conn):
            conn.request(method, "/admin/v1" + path, encoded, headers)
            response = conn.getresponse()
            raw = response.read()
        # Avoid printing submitted credentials or secret-bearing responses.
        if response.status not in expected:
            detail = ""
            if response.status >= 400 and path in ("/publish", "/preview", "/simulate", "/rollback"):
                detail = raw.decode("utf-8", "replace")[:400]
            raise AssertionError(f"{method} {path}: got {response.status}, expected {expected}. {detail}")
        if not raw:
            return None
        return json.loads(raw)

    def session(self, username, password, role, bootstrap=False):
        response = self.call("/bootstrap" if bootstrap else "/login", {
            "username": username, "password": password
        })
        check(response["role"] == role, f"{username} expected {role}")
        admin = Admin(self.port, response["token"])
        check(admin.call("/me")["username"] == username, "session identity")
        return admin


@contextlib.contextmanager
def gateway(binary, folder, port, initialized, *, extra_env=None):
    command = [str(Path(binary).resolve()), "--data-dir", str(Path(folder).resolve()),
               "--admin", f"{LOCAL}:{port}"]
    env = {k: v for k, v in os.environ.items() if not k.startswith("GATEPINE_")}
    env.update(extra_env or {})
    # Isolate the child from the operator's gateway environment and current directory.
    guest = Admin(port)
    proc = subprocess.Popen(command, cwd=folder, env=env)
    try:
        deadline = time.monotonic() + 20
        while True:
            if proc.poll() is not None:
                raise RuntimeError(f"gatepine exited with {proc.returncode} before /status")
            try:
                status = guest.call("/status")
            except (OSError, http.client.HTTPException):
                if time.monotonic() >= deadline:
                    raise TimeoutError("gateway startup timed out")
                time.sleep(0.05)
            else:
                check(status["initialized"] is initialized, "initialization persistence")
                break
        yield guest
    finally:
        if proc.poll() is None:
            proc.send_signal(signal.SIGINT)
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
                raise TimeoutError("gateway did not stop on SIGINT")


def identities(guest, password):
    administrator = guest.session("smokeadmin", password, "admin", bootstrap=True)
    guest.call("/config", expected=(401,))
    reader_pass = random_password()
    administrator.call("/users/observer", {
        "role": "viewer", "password": reader_pass, "disabled": False,
    }, method="PUT")
    reader = guest.session("observer", reader_pass, "viewer")
    check(reader.call("/metrics")["requests"] == 0, "new instance was not idle")
    current = reader.call("/config")
    reader.call("/publish", {"baseRevision": current["revision"], "config": current["config"],
                             "reason": "Viewer cannot publish"}, expected=(403,))
    reader.call("/users", expected=(403,))
    reader.call("/logout", method="POST")
    reader.call("/me", expected=(401,))
    key = administrator.call("/tokens", {"name": "probe", "role": "viewer"})["token"]
    machine = Admin(guest.port, key)
    machine.call("/metrics")
    tokens = administrator.call("/tokens")
    check(key not in json.dumps(tokens), "raw API credential in token list")
    ident = next(x["id"] for x in tokens if x["name"] == "probe")
    administrator.call("/tokens/" + ident, method="DELETE")
    machine.call("/metrics", expected=(401,))
    access_keys(administrator)
    check(administrator.call("/config")["revision"] == 0, "initial revision")
    passed("local initialization, viewer, logout, scoped management token and revocation")
    return administrator


def access_keys(admin):
    """Confirm the management contract for separately provisioned integrations."""
    def issue(kind, scopes, role="viewer"):
        return admin.call("/tokens", {"name": "fixture-" + kind, "kind": kind,
                                      "role": role, "ttlDays": 2, "scopes": scopes})

    issued = issue("mcp", ["metrics:read"])
    machine = Admin(admin.port, issued["token"])
    machine.call("/metrics")
    for path in ("/config", "/certificates", "/revisions", "/audit", "/tokens", "/users"):
        machine.call(path, expected=(403,))
    entry = next(t for t in admin.call("/tokens") if t["id"] == issued["id"])
    check(entry["kind"] == "mcp" and entry["scopes"] == ["metrics:read"], "MCP key grant")
    check(entry["lastUsedAt"] and entry["useCount"] >= 1, "missing key usage")
    path = "/tokens/" + issued["id"]
    updated = admin.call(path + "/rotate", {})
    check(updated["id"] == issued["id"], "key reference changed")
    machine.call("/metrics", expected=(401,))
    fresh = Admin(admin.port, updated["token"])
    fresh.call("/metrics")
    fresh.call("/audit", expected=(403,))
    admin.call(path, method="DELETE")
    fresh.call("/metrics", expected=(401,))
    # Role alone must not grant broader permissions than the selected scopes.
    issued = issue("skill", ["config:read"], "admin")
    tool = Admin(admin.port, issued["token"])
    current = tool.call("/config")
    change = {"baseRevision": current["revision"], "config": current["config"]}
    tool.call("/preview", change)
    tool.call("/revisions")
    tool.call("/certificates")
    for path in ("/publish", "/rollback", "/certificates/import"):
        tool.call(path, change, expected=(403,))
    tool.call("/metrics", expected=(403,))
    admin.call("/tokens/" + issued["id"], method="DELETE")
    issued = issue("automation", ["audit:read"])
    records = Admin(admin.port, issued["token"]).call("/audit")
    check(any(item["action"] == "token.rotate" for item in records), "missing rotation audit")
    admin.call("/tokens/" + issued["id"], method="DELETE")
    passed("management key scopes, usage, rotation, audit and revocation")


def make_config(ports, origins, certificate):
    config = {"services": [], "routes": [], "listeners": [], "certificates": [], "policies": []}
    for name, server in origins.items():
        protocol = {"origin": "http", "tunnel": "tcp"}.get(name, name)
        config["services"].append({
            "id": name, "protocol": protocol,
            "endpoints": [{"host": LOCAL, "port": server.server_address[1], "weight": 1}],
        })

    def listen(name, protocol, port_key, **extra):
        config["listeners"].append({
            "id": name, "protocol": protocol, "bind": LOCAL, "port": ports[port_key], **extra,
        })

    def route(name, listener, target, **fields):
        config["routes"].append({
            "id": name, "listenerId": listener,
            "action": "proxy" if target else "static",
            **({"serviceId": target} if target else {"mount": "app"}), **fields,
        })

    listen("web", "http", "web")
    config["policies"].append({"id": "trace", "responseHeaders": {"x-gatepine-smoke": "ok"}})
    route("api", "web", "origin", host=HOST, pathPrefix="/api", stripPrefix=True, policyIds=["trace"])
    route("website", "web", None, host=HOST, pathPrefix="/", spa=True)
    route("assets", "web", None, host=HOST, pathPrefix="/assets")
    for transport in ("tcp", "udp"):
        listen("io-" + transport, transport, "stream")
        route("forward-" + transport, "io-" + transport, transport)
    if certificate:
        config["certificates"].append(certificate)
        listen("secure", "https", "secure", certificateIds=[certificate["id"]])
        route("encrypted", "secure", None, host=HOST, pathPrefix="/")
        listen("tunnel", "tls", "tunnel")
        route("sni", "tunnel", "tunnel", host=HOST)
    return config


def publish(admin, config):
    change = {"baseRevision": 0, "config": config, "reason": "Initial smoke configuration"}
    check(admin.call("/preview", change)["changes"], "preview had no changes")
    check(admin.call("/config")["revision"] == 0, "preview changed the live revision")
    query = {"config": config, "listenerId": "web", "host": HOST, "method": "GET"}
    simulation = admin.call("/simulate", {**query, "path": "/api/orders"})
    check(simulation["routeId"] == "api" and simulation["path"] == "/orders", "simulated rewrite")
    boundary = admin.call("/simulate", {**query, "path": "/apiculture"})
    check(boundary["routeId"] == "website", "prefix must match a complete path segment")
    result = admin.call("/publish", change)
    check(result["revision"] == 1, "first revision")
    admin.call("/publish", change, expected=(409,))
    passed("atomic multi-resource preview, simulation, publish and stale revision rejection")


def verify_site(web, origin):
    for path in ("/", "/apiculture", "/orders/42"):
        check(fetch(web, path)[1] == PAGE, "SPA navigation " + path)
    check(fetch(web, "/assets/app.js")[1] == b"asset", "static file")
    fetch(web, "/assets/missing.js", 404)
    check(not fetch(web, "/index.html", method="HEAD")[1], "HEAD emitted a body")
    headers, data = fetch(web, "/assets/app.js", 206, headers={"Range": "bytes=1-3"})
    check(data == b"sse" and headers["Content-Range"] == "bytes 1-3/5", "static byte range")
    tag = fetch(web, "/index.html")[0].get("ETag")
    if tag:
        fetch(web, "/index.html", 304, headers={"If-None-Match": tag})
    headers, data = fetch(web, "/api/orders?page=2")
    check(data == b"origin:/orders?page=2", "rewrite + query")
    check(headers.get("x-gatepine-smoke") == "ok", "route response header policy")
    check(fetch(web, "/api/missing", 404)[1] == b"origin:/missing", "upstream 404 was replaced")
    check_sse(web, origin)
    passed("static files, SPA, HEAD/Range, proxy path/query, header policy, upstream 404, SSE")


def recovery(admin, config, web):
    occupied = copy.deepcopy(config)
    with socket.socket() as reserved:
        reserved.bind((LOCAL, 0))
        reserved.listen()
        occupied["listeners"].append({
            "id": "occupied", "protocol": "http", "bind": LOCAL, "port": reserved.getsockname()[1]
        })
        admin.call("/publish", {"baseRevision": 1, "config": occupied, "reason": "Busy port"},
                   expected=(409, 422))
        check(admin.call("/config")["revision"] == 1, "failed bind changed the current version")
        check(fetch(web, "/api/live")[1] == b"origin:/live", "failed bind interrupted old proxy")
    edited = copy.deepcopy(config)
    next(route for route in edited["routes"] if route["id"] == "api")["stripPrefix"] = False
    admin.call("/publish", {"baseRevision": 1, "config": edited, "reason": "Preserve prefix"})
    check(fetch(web, "/api/live")[1] == b"origin:/api/live", "hot publication was not applied")
    result = admin.call("/rollback", {"baseRevision": 2, "revision": 1, "reason": "Restore original"})
    check(result["revision"] == 3, "rollback did not create a new revision")
    check(fetch(web, "/api/live")[1] == b"origin:/live", "rollback did not restore route behavior")
    check({r["revision"] for r in admin.call("/revisions")} >= {1, 2, 3}, "missing history")
    check(admin.call("/revisions/1")["config"] == result["config"], "history mismatch")
    check(admin.call("/audit"), "empty audit history")
    metrics = admin.call("/metrics")
    check(metrics["requests"] >= 10 and metrics["errors"] >= 2, "traffic counters")
    check(any(r["id"] == "api" for r in metrics["routes"]), "missing route counters")
    passed("port conflict retention, hot update, rollback, history, audit and metrics")


def run(binary, folder, openssl):
    asset = folder / "sites/app/assets"
    asset.mkdir(parents=True)
    (asset.parent / "index.html").write_bytes(PAGE)
    (asset / "app.js").write_bytes(b"asset")
    password = random_password()
    with contextlib.ExitStack() as stack:
        origins = {
            "origin": running_server(stack, http.server.ThreadingHTTPServer, HttpOrigin),
            "tcp": running_server(stack, socketserver.ThreadingTCPServer, HalfClose),
            "udp": running_server(stack, socketserver.ThreadingUDPServer, Datagram),
        }
        if openssl:
            server, client, pem = make_cert(folder, openssl)
            origins["tunnel"] = running_server(stack, http.server.ThreadingHTTPServer, HttpOrigin, server)
        else:
            print("SKIP  OpenSSL not installed, HTTPS termination and SNI passthrough omitted")
        ports = fixture_ports()
        with gateway(binary, folder, ports["admin"], False) as guest:
            admin = identities(guest, password)
            certificate = admin.call("/certificates/import", pem) if openssl else None
            config = make_config(ports, origins, certificate)
            publish(admin, config)
            verify_site(ports["web"], origins["origin"])
            check_streams(ports["stream"])
            passed("same port TCP half-close and UDP multi-response echo")
            if openssl:
                check(fetch(ports["secure"], "/", tls=client)[1] == PAGE, "TLS static response")
                check(fetch(ports["tunnel"], "/ping", tls=client)[1] == b"origin:/ping", "TLS SNI relay")
                certs = admin.call("/certificates")
                check(any(c["id"] == certificate["id"] for c in certs), "loaded certificate metadata")
                passed("certificate import, HTTPS verification, SNI passthrough")
            recovery(admin, config, ports["web"])

        with gateway(binary, folder, ports["admin"], True) as guest:
            admin = guest.session("smokeadmin", password, "admin")
            check(admin.call("/config")["revision"] == 3, "lost revision after restart")
            check(fetch(ports["web"], "/api/persist")[1] == b"origin:/persist", "lost route after restart")
            if openssl:
                check(fetch(ports["secure"], "/", tls=client)[1] == PAGE, "lost TLS state on restart")
            passed("process restart retained account, revision and live routes")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/gatepine")
    parser.add_argument("--require-tls", action="store_true", help="fail if openssl is missing")
    args = parser.parse_args()
    if not args.binary.is_file():
        parser.error("run cargo build first or pass --binary /path/to/gatepine")
    openssl = shutil.which("openssl")
    if args.require_tls and not openssl:
        parser.error("openssl was not found")
    with tempfile.TemporaryDirectory(prefix="gatepine-smoke-") as work:
        run(args.binary.resolve(), Path(work).resolve(), openssl)
    print("GatePine smoke checks complete.")


if __name__ == "__main__":
    main()
