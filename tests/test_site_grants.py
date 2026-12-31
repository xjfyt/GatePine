"""GP-20 B1. Disposable local accounts, synthetic sites and an in-memory TLS listener."""
import contextlib
from datetime import datetime, timedelta
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import socket
import sqlite3
import ssl
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.smoke import (Admin, HOST, LOCAL, TIMEOUT, fixture_ports, gateway,
                           make_cert, random_password)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
OPENSSL = shutil.which("openssl")
GRANTS, PREVIEW, STATUS = "/site-grants", "/site-grants/preview", "/site-status"
COUNTS = dict(total=4, proxy=1, static=1, redirect=1, aggregate=1, exactPath=2, canary=1)
ONE = dict(total=1, proxy=0, static=0, redirect=1, aggregate=0, exactPath=0, canary=0)
MIXED = "mixed.example.test"


def config(ports, origin):
    def service(name, protocol="http", **extra):
        return dict(id=name, protocol=protocol, endpoints=[dict(host=LOCAL, port=origin)], **extra)

    def route(name, path, action="redirect", host=HOST, listener="web", **extra):
        if action == "redirect":
            extra["redirect"] = "/private-destination"
        return dict(id=name, action=action, listenerId=listener, host=host,
                    pathPrefix=path, note="private-note", **extra)

    sources = [dict(name=name, serviceId=name, path="/" + name, required=True)
               for name in ("catalog", "stock")]
    return {
        "listeners": [
            dict(id="web", protocol="http", bind=LOCAL, port=ports["web"]),
            dict(id="other", protocol="http", bind=LOCAL, port=ports["stream"]),
            dict(id="tunnel", protocol="tls", bind=LOCAL, port=ports["tunnel"]),
        ],
        "policies": [dict(id="access", apiKeyEnv="GATEPINE_KEY_SITE_TEST")],
        "services": [service("backend"), service("trial"), service("database", "tcp"),
                     service("catalog", aggregatePaths=["/catalog"]),
                     service("stock", aggregatePaths=["/stock"])],
        "routes": [
            route("orders", "/orders", "proxy", serviceId="backend", exactPath=True,
                  canaryServiceId="trial", canaryPercent=10),
            route("assets", "/assets", "static", mount="private-site"),
            route("docs", "/docs", host=HOST.upper()),
            route("summary", "/summary", "aggregate", exactPath=True, methods=["GET"],
                  policyIds=["access"], aggregate=dict(timeoutMs=1000, sources=sources)),
            route("other", "/", listener="other"),
            route("sni", "/", "proxy", listener="tunnel", serviceId="database"),
            route("fallback", "/", host="*"),
            route("wildcard", "/", host="*.example.test"),
            route("ip", "/", host=LOCAL),
            route("help", "/help", host=MIXED),
            route("models", "/ai", "ai", host=MIXED, policyIds=["access"]),
        ],
        "aiTargets": [dict(id="local", alias="chat", provider="openai", model="demo",
                           routeId="models", serviceId="backend")],
    }


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY for isolated site grant tests")
class SiteGrants(unittest.TestCase):
    def setUp(self):
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        self.data = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="gp-site-view-")))
        self.mount = self.data / "sites" / "private-site"
        self.mount.mkdir(parents=True)
        # Reserve our own loopback endpoint. Site summaries need no origin requests.
        origin = stack.enter_context(socket.socket())
        origin.bind((LOCAL, 0))
        self.ports = fixture_ports()
        self.config = config(self.ports, origin.getsockname()[1])
        self.env = {"GATEPINE_KEY_SITE_TEST": random_password(), "TOKIO_WORKER_THREADS": "2"}
        self.password = random_password()
        self.process = stack.enter_context(contextlib.ExitStack())
        self.start(initialized=False)
        self.revision = 0
        self.publish()

    def start(self, initialized=True):
        self.process.close()
        self.guest = self.process.enter_context(gateway(
            BINARY, self.data, self.ports["admin"], initialized, extra_env=self.env))
        self.owner = self.guest.session("owner", self.password, "admin", bootstrap=not initialized)

    def publish(self):
        result = self.owner.call("/publish", dict(baseRevision=self.revision, config=self.config,
                                                  reason="Isolated site grant fixture"))
        self.revision += 1
        self.assertEqual(result["revision"], self.revision)

    def account(self, name, role="admin"):
        password = random_password()
        self.owner.call("/users/" + name, dict(role=role, password=password), method="PUT")
        return self.guest.session(name, password, role)

    def api(self, path, body=None, *, caller=None, method=None, status=200):
        """Check headers too. Never print raw responses or credentials on failure."""
        method = method or ("GET" if body is None else "POST")
        client = caller or self.owner
        headers = {"Content-Type": "application/json"}
        if client.token:
            headers["Authorization"] = "Bearer " + client.token
        if body is not None and not isinstance(body, bytes):
            body = json.dumps(body).encode()
        with contextlib.closing(http.client.HTTPConnection(LOCAL, client.port, timeout=TIMEOUT)) as conn:
            conn.request(method, "/admin/v1" + path, body, headers)
            response = conn.getresponse()
            raw = response.read()
        self.assertEqual(response.status, status, f"{method} {path}")
        self.assertEqual(response.getheader("Cache-Control"), "no-store")
        self.assertEqual(response.headers.get_content_type(), "application/json")
        if client.token:
            self.assertFalse(client.token.encode() in raw, "request credential in response")
        if (method, path, status) != ("POST", GRANTS, 200):
            self.assertFalse(b"gp_site_" in raw, "site credential outside issuance")
        value = json.loads(raw)
        if status >= 400:
            self.assertEqual(set(value), {"error"})
            self.assertIsInstance(value["error"], str)
            self.assertTrue(value["error"].strip())
        return value

    def scope(self, listener="web"):
        return dict(listenerId=listener, host=HOST.upper() + ".", baseRevision=self.revision)

    def utc(self, value):
        self.assertRegex(value, r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|\+00:00)$")
        # Python < 3.11 requires 3 or 6 fractional digits and an explicit offset.
        value = re.sub(r"\.([0-9]+)", lambda m: "." + m[1][:6].ljust(6, "0"), value)
        value = value.replace("Z", "+00:00")
        return datetime.fromisoformat(value)

    def summary(self, site, listener="web"):
        self.assertEqual(set(site), {"host", "protocol", "port", "routes", "certificate", "checkedAt"})
        self.assertEqual(site["host"], HOST)
        key = "stream" if listener == "other" else listener
        self.assertEqual(site["port"], self.ports[key])
        self.assertEqual(site["routes"], COUNTS if listener == "web" else ONE)
        self.assertEqual(site["protocol"], "https" if listener == "secure" else "http")
        if listener == "secure":
            self.assertEqual(set(site["certificate"]), {"notBefore", "notAfter", "validNow"})
        else:
            self.assertIsNone(site["certificate"])
        return self.utc(site["checkedAt"])

    def issue(self, caller=None, *, listener="web", ttl=5, by="owner", deadline=None):
        response = self.api(GRANTS, dict(self.scope(listener), ttlMinutes=ttl), caller=caller)
        self.assertEqual(set(response), {"grant", "token", "site"})
        self.assertTrue(bool(re.fullmatch(r"gp_site_[0-9a-f]{64}", response["token"])))
        self.summary(response["site"], listener)
        grant = response["grant"]
        self.assertEqual(set(grant), {"id", "listenerId", "host", "createdBy", "createdAt", "expiresAt"})
        self.assertRegex(grant["id"], r"^[0-9a-f]{32}$")
        self.assertEqual((grant["host"], grant["listenerId"], grant["createdBy"]), (HOST, listener, by))
        expires = self.utc(grant["expiresAt"])
        created = self.utc(grant["createdAt"])
        if deadline is None:
            self.assertLess(abs((expires - created - timedelta(minutes=ttl)).total_seconds()), 1.1)
        else:
            self.assertEqual(expires.timestamp(), deadline)
        return grant, Admin(self.owner.port, response["token"])

    def read(self, grant, viewer):
        response = self.api(STATUS, caller=viewer)
        self.assertEqual(set(response), {"site", "expiresAt"})
        self.assertEqual(response["expiresAt"], grant["expiresAt"])
        self.summary(response["site"], grant["listenerId"])
        return response["site"]

    def listing(self):
        listing = self.api(GRANTS)
        self.assertEqual(set(listing), {"grants", "revision"})
        self.assertEqual(listing["revision"], self.revision)
        return listing["grants"]

    def events(self):
        rows = self.owner.call("/audit/page?source=identity")["items"]
        self.assertFalse("gp_site_" in json.dumps(rows), "site credential in audit")
        return [e for e in rows if e["action"].startswith("token.site.")]

    def test_preview_grant_and_visitor_share_exact_host_and_listener_scope(self):
        before = self.api(PREVIEW, self.scope())
        self.summary(before)
        self.assertEqual(self.listing(), [])
        self.assertEqual(self.events(), [])
        first, visitor = self.issue()
        second, other = self.issue(listener="other", ttl=15)
        self.assertTrue(visitor.token != other.token)
        initial = self.read(first, visitor)
        self.read(second, other)
        self.assertCountEqual(self.listing(), [first, second])
        # A refresh must report its own check time, including on second-resolution clocks.
        time.sleep(1.05)
        refreshed = self.read(first, visitor)
        self.assertGreater(self.utc(refreshed["checkedAt"]), self.utc(initial["checkedAt"]))
        self.assertEqual(self.owner.call("/metrics")["requests"], 0)
        self.assertEqual(self.owner.call("/tokens"), [])

    def test_only_interactive_admins_manage_grants_and_only_visitors_read_them(self):
        grant, visitor = self.issue()
        key = self.owner.call("/tokens", {"role": "admin", "name": "fixture"})["token"]
        self.api(STATUS, caller=self.owner, status=401)
        for caller, denied in [(self.guest, 401), (self.account("observer", "viewer"), 403),
                               (self.account("ops", "operator"), 403), (Admin(self.owner.port, key), 403),
                               (visitor, 401)]:
            if caller is not visitor:
                self.api(STATUS, caller=caller, status=401)
            self.api(GRANTS, caller=caller, status=denied)
            self.api(PREVIEW, self.scope(), caller=caller, status=denied)
            self.api(GRANTS, dict(self.scope(), ttlMinutes=5), caller=caller, status=denied)
            self.api(GRANTS + "/" + grant["id"], method="DELETE", caller=caller, status=denied)
        for path in ("/me", "/config", "/metrics", "/audit", "/tokens"):
            visitor.call(path, expected=(401,))
        visitor.call("/publish", dict(baseRevision=self.revision, config=self.config), expected=(401,))
        self.assertEqual(self.listing(), [grant])
        self.read(grant, visitor)

    def test_exact_site_validation_and_request_limits_have_no_side_effects(self):
        scope = self.scope()
        for changes in [dict(host=h) for h in ("", "*", "*.example.test", LOCAL, MIXED,
                                                "missing.example.test", HOST + "..", HOST + ":80")] + [
                dict(listenerId="tunnel"), dict(listenerId="unknown"), dict(extra=True)]:
            self.api(PREVIEW, {**scope, **changes}, status=400)
            self.api(GRANTS, {**scope, **changes, "ttlMinutes": 5}, status=400)
        self.api(GRANTS, scope, status=400)
        for ttl in (0, 10, 61, "15", None):
            self.api(GRANTS, dict(scope, ttlMinutes=ttl), status=400)
        self.api(PREVIEW, dict(scope, ttlMinutes=5), status=400)
        stale = dict(scope, baseRevision=0)
        self.api(PREVIEW, stale, status=409)
        self.api(GRANTS, dict(stale, ttlMinutes=5), status=409)
        self.api(GRANTS + "?limit=1", status=400)
        self.api(GRANTS + "?limit=1", dict(scope, ttlMinutes=5), status=400)
        self.api(PREVIEW + "?limit=1", scope, status=400)
        self.api(GRANTS + "/invalid", method="DELETE", status=400)
        body = json.dumps(scope).encode().ljust(8192, b" ")
        self.summary(self.api(PREVIEW, body))
        self.api(PREVIEW, body + b" ", status=400)
        self.assertEqual(self.listing(), [])
        self.assertEqual(self.events(), [])

    def test_capacity_order_reuse_and_revocation_by_another_admin(self):
        manager = self.account("manager")
        issued = [self.issue(ttl=(5, 15, 30, 60)[i % 4]) for i in range(64)]
        grants = [grant for grant, _ in issued]
        self.assertEqual(len({grant["id"] for grant in grants}), 64)
        self.assertEqual(len({viewer.token for _, viewer in issued}), 64)
        self.assertEqual(self.listing(), sorted(grants, reverse=True,
                         key=lambda g: (self.utc(g["createdAt"]), g["id"])))
        self.api(GRANTS, dict(self.scope(), ttlMinutes=15), caller=manager, status=409)
        grant, viewer = issued[0]
        path = GRANTS + "/" + grant["id"]
        self.api(STATUS + "?refresh=1", caller=viewer, status=400)
        self.api(path + "?refresh=1", method="DELETE", status=400)
        self.read(grant, viewer)
        self.assertEqual(self.api(path, caller=manager, method="DELETE"), {"ok": True})
        self.api(path, method="DELETE", status=404)
        self.api(STATUS, caller=viewer, status=401)
        self.assertCountEqual(self.listing(), grants[1:])
        self.issue(manager, by="manager")
        self.assertEqual(len(self.listing()), 64)

    def test_identity_audit_is_limited_to_management_actions(self):
        manager = self.account("manager")
        grant, visitor = self.issue()
        self.read(grant, visitor)
        self.read(grant, visitor)
        self.api(GRANTS + "/" + grant["id"], caller=manager, method="DELETE")
        events = self.events()
        self.assertCountEqual([(e["actor"], e["action"]) for e in events],
                              [("owner", "token.site.grant"), ("manager", "token.site.revoke")])
        keys = self.owner.call("/audit/page?source=identity&category=key")["items"]
        users = self.owner.call("/audit/page?source=identity&category=user")["items"]
        for event in events:
            self.assertIn(event, keys)
            self.assertNotIn(event, users)
            for field in ("id", "host", "listenerId"):
                self.assertIn(grant[field], event["detail"])

    def test_session_logout_and_account_changes_only_remove_affected_grants(self):
        retained, active = self.issue()
        second = self.guest.session("owner", self.password, "admin")
        expired, visitor = self.issue(second)
        second.call("/logout", method="POST")
        self.api(GRANTS + "/" + expired["id"], method="DELETE", status=404)
        self.api(STATUS, caller=visitor, status=401)
        self.assertEqual(self.listing(), [retained])
        for name, changes in [("change", dict(role="operator")),
                              ("pause", dict(role="admin", disabled=True)),
                              ("reset", dict(role="admin", password=random_password()))]:
            issuer = self.account(name)
            grant, viewer = self.issue(issuer, by=name)
            self.read(grant, viewer)
            self.owner.call("/users/" + name, changes, method="PUT")
            self.assertEqual(self.listing(), [retained])
            self.api(STATUS, caller=viewer, status=401)
        self.read(retained, active)

    def test_short_fixture_session_caps_authorization_and_expiry_is_immediate(self):
        issuer = self.account("short")
        # Only shorten this fixture's session. No credential values are read.
        with contextlib.closing(sqlite3.connect(self.data / "auth.db")) as db:
            def shorten(expires):
                with db:
                    changed = db.execute("UPDATE credentials SET expires=? WHERE owner='short' "
                                         "AND label IS NULL AND expires>?", (expires, expires))
                    self.assertEqual(changed.rowcount, 1)

            deadline = int(time.time()) + 120
            shorten(deadline)
            grant, visitor = self.issue(issuer, by="short", ttl=60, deadline=deadline)
            self.read(grant, visitor)
            shorten(int(time.time()) - 1)
            self.api(STATUS, caller=visitor, status=401)
            self.assertEqual(self.listing(), [])

    def test_published_revision_failure_rollback_restart_and_unavailable_snapshot(self):
        grant, viewer = self.issue()
        self.owner.call("/publish", dict(config={"routes": self.config["routes"]},
                                         baseRevision=self.revision, reason="Invalid fixture"),
                        expected=(422,))
        self.read(grant, viewer)
        self.config["routes"][0]["note"] = "Only a note changed"
        self.publish()
        self.api(STATUS, caller=viewer, status=401)
        self.assertEqual(self.listing(), [])
        _, second = self.issue()
        result = self.owner.call("/rollback", dict(baseRevision=2, revision=1, reason="Site rollback"))
        self.revision = result["revision"]
        self.assertEqual(self.revision, 3)
        self.api(STATUS, caller=second, status=401)
        self.api(STATUS, caller=viewer, status=401)
        _, third = self.issue()
        self.start()
        self.assertEqual(self.listing(), [])
        self.api(STATUS, caller=third, status=401)
        self.issue()
        self.process.close()
        self.mount.rename(self.data / "unavailable")
        self.start()
        self.assertFalse(self.owner.call("/metrics")["ready"])
        self.api(PREVIEW, self.scope(), status=409)
        self.api(GRANTS, dict(self.scope(), ttlMinutes=5), status=409)

    @unittest.skipUnless(OPENSSL, "openssl required for temporary TLS materials")
    def test_preview_and_grant_read_the_active_https_certificate_times(self):
        _, tls, pem = make_cert(self.data, OPENSSL)
        cert = self.owner.call("/certificates/import", pem)
        port = self.ports["secure"]
        self.config["certificates"] = [cert]
        self.config["listeners"].append(dict(id="secure", protocol="https", bind=LOCAL,
                                              port=port, certificateIds=[cert["id"]]))
        self.config["routes"].append(dict(id="portal", host=HOST, pathPrefix="/", listenerId="secure",
                                           action="redirect", redirect="/docs"))
        self.publish()
        # Move only the temporary fixture's chain. The current resolver still serves it.
        (self.data / "certs" / cert["certFile"]).rename(self.data / "moved.pem")
        self.assertEqual(self.owner.call("/certificates")[0]["status"], "unavailable")
        with socket.create_connection((LOCAL, port), timeout=TIMEOUT) as tcp:
            with tls.wrap_socket(tcp, server_hostname=HOST) as stream:
                leaf = stream.getpeercert()
        preview = self.api(PREVIEW, self.scope("secure"))
        self.summary(preview, "secure")
        grant, visitor = self.issue(listener="secure")
        for site in (preview, self.read(grant, visitor)):
            certificate = site["certificate"]
            self.assertIs(certificate["validNow"], True)
            for field in ("notBefore", "notAfter"):
                self.assertEqual(self.utc(certificate[field]).timestamp(), ssl.cert_time_to_seconds(leaf[field]))
        self.summary(self.api(PREVIEW, self.scope()))


if __name__ == "__main__":
    unittest.main()
