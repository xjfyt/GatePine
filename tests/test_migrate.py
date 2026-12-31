"""Offline fixtures for the read-only migration tool. No network or live inputs."""
import json
from pathlib import Path, PurePosixPath
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.migrate import Unsupported, higress, nginx  # noqa: E402


def site(content):
    return f"server {{listen 8081;server_name portal.example; {content} }}"


def route(**changes):
    return {
        "domains": ["demo.example"],
        "path": {"matchType": "PRE", "matchValue": "/api", "caseSensitive": True},
        "services": [{"name": "origin.static", "port": 80, "weight": 100}],
        **changes,
    }


STATIC = {"name": "origin", "type": "static", "domain": "192.0.2.10:8123, 192.0.2.11:8124"}


class Nginx(unittest.TestCase):
    def test_mixed_site(self):
        conf = """
        # The referenced folders do not exist on the test machine.
        upstream pool { server 192.0.2.15:8090 weight=2; server 192.0.2.16:8090 backup; }
        server {
            listen 0.0.0.0:8081;
            server_name portal.example www.example;
            root "/srv/sites/portal";
            location /api/ {proxy_pass http://pool/;}
            location / {try_files $uri $uri/ /index.html;}
        }"""
        report = nginx(conf, PurePosixPath("/srv/sites"))
        self.assertFalse(report["skipped"])
        cfg = report["config"]
        self.assertEqual(cfg["listeners"], [
            dict(bind="127.0.0.1", id="http-8081", port=8081, protocol="http")])
        self.assertEqual(len(cfg["services"]), 1)
        nodes = cfg["services"][0]["endpoints"]
        self.assertEqual(nodes[0]["weight"], 2)
        self.assertTrue(nodes[1]["backup"])
        self.assertEqual(len(cfg["routes"]), 6)
        redirects = cfg["routes"][2::3]
        self.assertEqual([r["host"] for r in redirects], ["portal.example", "www.example"])
        for redirect in redirects:
            self.assertTrue(redirect["exactPath"] and redirect["redirectKeepQuery"])
            self.assertEqual((redirect["action"], redirect["pathPrefix"], redirect["redirect"]),
                             ("redirect", "/api", "/api/"))
            self.assertNotIn("serviceId", redirect)
        api, files = cfg["routes"][:2]
        self.assertTrue(api["stripPrefix"])
        self.assertEqual(api["pathPrefix"], "/api")
        self.assertEqual(files["mount"], "portal")
        self.assertTrue(files["spa"])

    def test_keep_uri_and_host_header(self):
        result = nginx(site("location /api {proxy_pass https://origin.example; proxy_set_header Host $host;}"))
        cfg = result["config"]
        self.assertFalse(cfg["routes"][0]["stripPrefix"])
        self.assertFalse(cfg["services"][0]["preserveHost"])
        self.assertEqual(cfg["services"][0]["hostHeader"], {"mode": "requestName"})
        self.assertEqual(cfg["services"][0]["endpoints"][0]["port"], 443)
        self.assertIn("完整路径段", str(result["warnings"]))

    def test_unsupported_location_skips_entire_site(self):
        for extra in ("location = /x {}", "location ~ /x {}", "location /x {deny all;}",
                      "location /x {proxy_pass http://origin/new/;}", "include secret-file;",
                      "location /x {proxy_pass http://origin/;}", "location /x {proxy_pass http://$name;}"):
            with self.subTest(extra=extra):
                result = nginx(site("location / {proxy_pass http://origin;}" + extra))
                self.assertTrue(result["skipped"])
                self.assertFalse(any(result["config"].values()))

    def test_no_secrets_or_tls_downgrade(self):
        cfg = """server {listen 443 ssl; server_name portal.example; ssl_certificate_key secret-file;
        location / {proxy_pass http://origin;} }"""
        result = nginx(cfg)
        self.assertFalse(result["config"]["listeners"])
        self.assertNotIn("secret-file", str(result))
        self.assertIn("HTTPS", str(result["skipped"]))

    def test_explicit_mount_root(self):
        for root in ("/outside/a", "/web/../other", "/web/.hidden", "/web", "/webroot/site"):
            result = nginx(site("root %s;" % root), PurePosixPath("/web"))
            self.assertTrue(result["skipped"])
        self.assertTrue(nginx(site("root /web/app;"))["skipped"])

    def test_unusable_upstream_not_treated_as_dns(self):
        cfg = "upstream pool {least_conn; server example.org;}" + site("location / {proxy_pass http://pool;}")
        result = nginx(cfg)
        self.assertEqual(len(result["skipped"]), 2)
        self.assertFalse(result["config"]["services"])

    def test_endpoint_limits(self):
        for servers in ("server origin weight=1001;", "server app; server APP:80;",
                        "".join(f"server app-{n};" for n in range(257))):
            result = nginx(f"upstream web_pool {{{servers}}}" +
                           site("location / {proxy_pass http://web_pool;}"))
            self.assertTrue(result["skipped"])
            self.assertFalse(any(result["config"].values()))

    def test_invalid_syntax(self):
        for value in ("server {listen 90}", "server {", "server }"):
            with self.assertRaises(Unsupported):
                nginx(value)


class Higress(unittest.TestCase):
    def test_service_source_port_and_complete_page(self):
        result = higress({"routes": {"data": {"total": 1, "data": [route(methods=["HEAD"])]}},
                          "serviceSources": [STATIC]})
        self.assertFalse(result["skipped"])
        cfg = result["config"]
        self.assertEqual([s["port"] for s in cfg["services"][0]["endpoints"]], [8123, 8124])
        self.assertEqual(cfg["routes"][0]["methods"], ["HEAD"])
        self.assertIn("实际端口", str(result["warnings"]))

    def test_dns_port_and_sni(self):
        ref = {"name": "backend.dns", "port": 8443}
        dns = dict(name="backend", type="dns", protocol="HTTPS", sni="test.example", domain="origin.example")
        result = higress([route(services=[ref])], [dns], 8100)
        self.assertFalse(result["skipped"])
        cfg = result["config"]
        self.assertEqual(cfg["listeners"][0]["port"], 8100)
        self.assertEqual(cfg["services"][0]["serverName"], "test.example")
        self.assertEqual(cfg["services"][0]["endpoints"][0]["port"], 8443)

    def test_unknown_conditions_never_relaxed(self):
        for change in (dict(authConfig={"enabled": True}), dict(headers=[{"key": "X-Label"}]),
                       dict(path={"matchType": "EQUAL", "matchValue": "/x"}),
                       dict(services=[{"name": "one"}, {"name": "two"}]), dict(domains=[]),
                       dict(methods=["GET", "GET"]), dict(methods={}),
                       dict(services=[{"name": "origin", "version": "v2"}])):
            result = higress([route(**change)], [STATIC])
            self.assertFalse(result["config"]["routes"])
            self.assertTrue(result["skipped"])

    def test_unresolved_source_and_redaction(self):
        source = {**STATIC, "authN": {"enabled": True, "password": "example-to-redact"}}
        result = higress([route()], [source])
        self.assertNotIn("example-to-redact", json.dumps(result))
        self.assertFalse(result["config"]["routes"])

    def test_incomplete_page(self):
        with self.assertRaises(Unsupported):
            higress({"data": [route()], "total": 2}, [STATIC])

    def test_duplicate_route(self):
        result = higress([route(), route()], [STATIC])
        self.assertEqual(len(result["skipped"]), 1)
        self.assertEqual(len(result["config"]["routes"]), 1)


class Command(unittest.TestCase):
    def test_read_only_and_exit_codes(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "input.conf"
            for conf, status in [(site("location / {proxy_pass http://svc;}"), 0),
                                 ("include extra.conf;", 1), ("server {", 2)]:
                path.write_text(conf, encoding="utf8")
                proc = subprocess.run([sys.executable, str(ROOT / "scripts/migrate.py"), "nginx", str(path)],
                                      cwd=folder, text=True, capture_output=True)
                self.assertEqual(proc.returncode, status, proc.stderr)
                self.assertEqual(path.read_text(), conf)
                self.assertEqual(list(Path(folder).iterdir()), [path])
                if status != 2:
                    self.assertEqual(set(json.loads(proc.stdout)), {"config", "warnings", "skipped"})


if __name__ == "__main__":
    unittest.main()
