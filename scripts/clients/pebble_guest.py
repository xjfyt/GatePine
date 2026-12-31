"""Container-only HTTP-01 rehearsal against a disposable, loopback-only gateway."""
import contextlib
import http.client
import json
import os
from pathlib import Path
import signal
import socket
import ssl
import subprocess
import sys
import tempfile
import time

IP, DOMAIN = "127.0.0.1", "portal.example.test"
HTTP, TLS, ADMIN = 5002, 8443, 9080
DIRECTORY = "https://127.0.0.1:14000/dir"
CHALLENGE = "/.well-known/acme-challenge"
WEB = Path("/srv/web")


def require(ok):
    if not ok:
        raise RuntimeError


def wait_for(ready, seconds=15):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if ready():
            return
        time.sleep(.05)
    raise TimeoutError


def trusted(ca):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.load_verify_locations(cafile=ca)
    return ctx


def ca_read(context, port, path):
    with contextlib.closing(http.client.HTTPSConnection(IP, port, timeout=3, context=context)) as conn:
        conn.request("GET", path, headers={"User-Agent": "GatePine-ACME-Fixture/1"})
        response = conn.getresponse()
        require(response.status == 200)
        data = response.read(65537)
        require(0 < len(data) <= 65536)
        return data


@contextlib.contextmanager
def authority(folder, env):
    # The ACME API and the issued leaf use independent trust roots.
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
                    "-subj", "/CN=localhost", "-keyout", "service.key", "-out", "service.pem",
                    "-addext", "subjectAltName=DNS:localhost,IP:127.0.0.1",
                    "-addext", "basicConstraints=critical,CA:TRUE"],
                   cwd=folder, env=env, check=True, timeout=25, stdin=subprocess.DEVNULL,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    config = {
        "listenAddress": "127.0.0.1:14000", "managementListenAddress": "127.0.0.1:15000",
        "certificate": "service.pem", "privateKey": "service.key", "httpPort": HTTP, "tlsPort": 5001,
        "retryAfter": {"authz": 1, "order": 1}, "keyAlgorithm": "ecdsa",
        "profiles": {"default": {"description": "GatePine loopback", "validityPeriod": 45 * 86400}},
    }
    (folder / "pebble.json").write_text(json.dumps({"pebble": config}))
    ctx = trusted(folder / "service.pem")
    options = dict(env, PEBBLE_VA_NOSLEEP="1", PEBBLE_WFE_NONCEREJECT="0", PEBBLE_AUTHZREUSE="0")
    child = subprocess.Popen(["/qa/pebble-cli", "-config", "pebble.json"], cwd=folder, env=options,
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        def ready():
            require(child.poll() is None)
            try:
                root = ca_read(ctx, 15000, "/roots/0")
                directory = ca_read(ctx, 14000, "/dir")
            except (ConnectionError, TimeoutError, http.client.HTTPException):
                return False
            require("newOrder" in json.loads(directory))
            (folder / "root.pem").write_bytes(root)
            return True

        wait_for(ready)
        yield
    finally:
        child.terminate()
        try:
            child.wait(timeout=4)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=4)


class Rehearsal:
    stage = "fixture"

    def run(self):
        require(len(sys.argv) == 1 and os.environ.get("GATEPINE_ACME_FIXTURE") == "1")
        require({path.name for path in Path("/sys/class/net").iterdir()} == {"lo"})
        require(os.environ.get("HOME") == "/tmp" and not any((WEB / CHALLENGE[1:]).iterdir()))
        require({r[4][0] for r in socket.getaddrinfo(DOMAIN, HTTP, type=socket.SOCK_STREAM)} == {IP})
        import smoke

        os.umask(0o077)
        self.env = {"PATH": os.environ["PATH"], "HOME": "/tmp", "LANG": "C.UTF-8"}
        self.stage = "gateway"
        guest = smoke.Admin(ADMIN)

        def ready():
            try:
                status = guest.call("/status")
            except (OSError, http.client.HTTPException):
                return False
            require(status["initialized"] is False)
            return True

        wait_for(ready, 20)
        self.admin = guest.session("tester", smoke.random_password(), "admin", bootstrap=True)
        self.state(0)
        self.stage = "authority"
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            self.folder = Path(tmp)
            with authority(self.folder, self.env):
                self.stage = "access"
                self.ca = trusted(self.folder / "root.pem")
                (self.folder / "receipts").mkdir()
                token = self.admin.call("/tokens", {
                    "name": "local-ca", "kind": "automation", "role": "admin", "ttlDays": 1,
                    "scopes": ["config:read", "config:write", "certificates:write"],
                })
                self.token = token["token"]
                self.revoke_path = "/tokens/" + token["id"]
                try:
                    (self.folder / "access").write_text(self.token)
                    self.phases = 0
                    self.exercise(smoke)
                    require(self.phases == 10)
                    self.stage = "cleanup"
                finally:
                    if self.revoke_path:
                        self.admin.call(self.revoke_path, method="DELETE")
        return {"ok": True, "revision": 7, "phases": self.phases}

    def state(self, revision, leaf=None):
        current = self.admin.call("/config")
        require(current["revision"] == revision and current["ready"])
        if leaf is not None:
            with socket.create_connection((IP, TLS), timeout=4) as conn:
                with self.ca.wrap_socket(conn, server_hostname=DOMAIN) as peer:
                    require(peer.getpeercert(binary_form=True) == leaf)
        return current["config"]

    def publish(self, base, config):
        proposal = {"baseRevision": base, "config": config, "reason": "HTTP-01 fixture"}
        self.admin.call("/preview", proposal)
        require(self.admin.call("/publish", proposal)["revision"] == base + 1)

    def route(self, base, path):
        config = self.state(base)
        config["listeners"] = [{"id": "web", "protocol": "http", "bind": IP, "port": HTTP}]
        config["routes"] = [{"id": "challenge", "listenerId": "web", "host": DOMAIN,
                             "pathPrefix": path, "stripPrefix": True, "methods": ["GET", "HEAD"],
                             "action": "static", "mount": "acme", "spa": False}]
        self.publish(base, config)

    def parallel_edit(self, process, accounts):
        # Certbot creates this fresh directory after renew.py reads its base revision.
        # Pause only the parent while the independent writer commits revision four.
        def registered():
            require(process.poll() is None)
            return accounts.is_dir()

        wait_for(registered)
        process.send_signal(signal.SIGSTOP)
        try:
            config = self.state(3)
            config["routes"][0]["note"] = "parallel edit"
            self.publish(3, config)
        finally:
            process.send_signal(signal.SIGCONT)

    def cycle(self, phase, status, revision=None, *, error=None, config="config", webroot=WEB,
              ca="root.pem", port=TLS, create=False, renew=None, conflict=False):
        self.stage = phase
        root = self.folder
        argv = [
            sys.executable, "-I", "-B", "/qa/renew.py", "--source", "webroot", "--webroot", webroot,
            "--id", "edge", "--sni", DOMAIN, "--domain", DOMAIN, "--listener", "edge",
            "--admin", f"http://{IP}:{ADMIN}", "--email", "owner@example.test", "--agree-tos",
            "--port", str(port), "--apply", "--status-dir", root / "receipts", "--token-file", root / "access",
            "--config-dir", root / config, "--work-dir", root / "work", "--logs-dir", root / "logs",
            "--acme-directory", DIRECTORY, "--acme-ca-file", root / "service.pem", "--ca-file", root / ca,
        ]
        if create:
            argv.extend(["--create-port", str(TLS), "--create-bind", IP])
        if create or (config == "renewed" and renew is None):
            argv.append("--allow-warnings")
        if renew:
            argv.extend(["--renew-before-days", str(renew)])
        child = subprocess.Popen(argv, cwd=root, env=self.env, start_new_session=True,
                                 stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        try:
            if conflict:
                self.parallel_edit(child, root / config / "accounts")
            output = child.communicate(timeout=48)[0]
        finally:
            if child.poll() is None:
                # A deadline must also stop the Certbot subprocess.
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(child.pid, signal.SIGKILL)
                child.wait(timeout=4)
            child.stdout.close()
        report = (root / "receipts/edge.json").read_bytes()
        require(len(report) <= 1024 and self.token.encode() not in output + report
                and b"PRIVATE KEY" not in output + report)
        row = json.loads(report)
        require(child.returncode == int(status == "failed"))
        require(row["id"] == "edge" and row["status"] == status and row.get("errorCode") == error)
        require(row.get("revision") == revision and row["warning"] is False)
        if status in ("deployed", "unchanged"):
            require(row["lastSuccessAt"] == row["lastVerifiedAt"])
        self.phases += 1

    def leaf(self, config):
        pem = (self.folder / config / "live/edge/cert.pem").read_text(encoding="ascii")
        return ssl.PEM_cert_to_DER_cert(pem)

    def exercise(self, smoke):
        self.stage = "challenge"
        self.route(0, "/wrong")
        first = self.state(1)
        self.cycle("challenge", "failed", error="issue", create=True)
        require(self.state(1) == first and not self.admin.call("/certificates"))

        self.stage = "webroot"
        self.route(1, CHALLENGE)
        probe = WEB / CHALLENGE[1:] / "probe"
        with probe.open("xb") as out:
            out.write(b"challenge")
        try:
            _, data = smoke.fetch(HTTP, CHALLENGE + "/probe", headers={"Host": DOMAIN})
            require(data == b"challenge")
        finally:
            probe.unlink()

        self.cycle("issuance", "deployed", 3, create=True)
        old = self.leaf("config")
        initial = self.state(3, old)
        self.cycle("unchanged", "unchanged", 3)
        require(self.state(3, old) == initial)
        self.cycle("not-due", "not_due", 3, renew=3)
        require(self.state(3, old) == initial)
        self.cycle("entry-ca", "failed", error="inspect", ca="service.pem")
        require(self.state(3, old) == initial)
        unused = self.folder / "unused"
        unused.mkdir()
        self.cycle("missing-answer", "failed", error="issue", config="no-answer", webroot=unused)
        require(self.state(3, old) == initial)

        self.cycle("conflict", "failed", error="preview", renew=60, config="renewed", conflict=True)
        previous = self.state(4, old)
        initial["routes"][0]["note"] = "parallel edit"
        require(previous == initial)
        fresh = self.leaf("renewed")
        require(fresh != old)
        self.cycle("rollback", "failed", 6, error="tls_rollback", config="renewed", port=8444)
        require(self.admin.call("/revisions/5")["config"]["certificates"] != previous["certificates"])
        require(self.state(6, old) == previous)
        self.cycle("replacement", "deployed", 7, config="renewed")
        updated = self.state(7, fresh)
        require(updated["routes"] == previous["routes"] and updated["certificates"] != previous["certificates"])

        self.stage = "revocation"
        self.admin.call(self.revoke_path, method="DELETE")
        self.revoke_path = None
        smoke.Admin(ADMIN, self.token).call("/config", expected=(401,))
        self.cycle("revoked", "failed", error="access")
        require(self.state(7, fresh) == updated)


def main():
    job = Rehearsal()
    try:
        signal.signal(signal.SIGTERM, signal.default_int_handler)
        result = job.run()
    except (Exception, KeyboardInterrupt):
        # Never relay a credential, API response, path, exception or subprocess output.
        print("CHECK", job.stage, file=sys.stderr)
        return 1
    print(json.dumps(result, separators=(",", ":")))
    return 0


if __name__ == "__main__":
    sys.exit(main())
