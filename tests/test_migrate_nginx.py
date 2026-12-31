"""Conservative import of plain HTTP and stream blocks. Source data is synthetic."""
from pathlib import Path, PurePosixPath
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.migrate import nginx  # noqa: E402


def site(body):
    return "server { listen 8081; server_name portal.example; " + body + " }"


def stream_server(body):
    return "stream { server { " + body + " } }"


class NginxContexts(unittest.TestCase):
    def test_proxy_slash_redirect_only_without_an_exact_sibling(self):
        prefix = "location /api/ {proxy_pass http://origin/v2/;}"
        exact = "location = /api {proxy_pass http://origin/v2;}"
        report = nginx(site(prefix))
        self.assertFalse(report["skipped"])
        rule, redirect = report["config"]["routes"]
        self.assertEqual((rule["action"], rule["pathPrefix"], rule["rewritePrefix"]),
                         ("proxy", "/api", "/v2"))
        self.assertNotIn("exactPath", rule)
        self.assertEqual(redirect, dict(id="route-2", listenerId="http-8081", host="portal.example",
                                        pathPrefix="/api", methods=[], action="redirect", exactPath=True,
                                        redirectCode=301, redirect="/api/", redirectKeepQuery=True))
        warning, = [w for w in report["warnings"] if "301" in w["reason"]]
        self.assertTrue(warning["at"].startswith("location:"))
        for text in ("站内 Location", "原始查询", "不回源", "绝对地址", "默认 HTML"):
            self.assertIn(text, warning["reason"])
        for source in (prefix + exact, exact + prefix, "location / {proxy_pass http://origin/;}",
                       "location /api {proxy_pass http://origin/v2;}",
                       "location /files/ {root /sites/files;}",
                       "location /old/ {return 308 https://portal.example/new;}"):
            report = nginx(site(source), PurePosixPath("/sites"))
            self.assertFalse(report["skipped"])
            self.assertNotIn("301", str(report["warnings"]))
            self.assertFalse(any("redirectKeepQuery" in r for r in report["config"]["routes"]))
        # An explicit location at another path must not silence the warning.
        other = exact.replace("/api ", "/other ")
        self.assertIn("301", str(nginx(site(prefix + other))["warnings"]))

    def test_explicit_redirect_wins_and_other_companions_follow_source_order(self):
        prefix = "location /api/ {proxy_pass http://origin;}"
        exact = "location = /api {return 307 https://portal.example/current;}"
        for pair in (prefix + exact, exact + prefix):
            report = nginx(site(pair + """
              location /api/v2/ {proxy_pass https://origin/;}
              location /Admin/ {proxy_pass http://origin;}
              location /admin/ {proxy_pass http://origin/v3/;}
            """))
            self.assertFalse(report["skipped"])
            rules = report["config"]["routes"]
            original, = [r for r in rules if r["pathPrefix"] == "/api" and r.get("exactPath")]
            self.assertEqual((original["redirectCode"], original["redirect"]),
                             (307, "https://portal.example/current"))
            self.assertNotIn("redirectKeepQuery", original)
            self.assertEqual([r["pathPrefix"] for r in rules[2:5]], ["/api/v2", "/Admin", "/admin"])
            self.assertEqual([r["redirect"] for r in rules[5:]], ["/api/v2/", "/Admin/", "/admin/"])
            self.assertTrue(all(r["exactPath"] and r["redirectKeepQuery"] and r["redirectCode"] == 301
                                for r in rules[5:]))

    def test_ambiguity_and_generated_redirect_limits_skip_the_site_atomically(self):
        prefix = "location /api/ {proxy_pass http://origin;}"
        max_path = "/" + "x" * 8190 + "/"
        valid = nginx(site(f"location {max_path} {{proxy_pass http://origin;}}"))
        self.assertFalse(valid["skipped"])
        self.assertEqual(valid["config"]["routes"][-1]["redirect"], max_path)
        many = "".join(f"location /p{i}/ {{proxy_pass http://origin;}}" for i in range(128))
        hosts = " ".join(f"s{i}.example" for i in range(129))
        expanded = site(f"location {max_path} {{proxy_pass http://origin;}}").replace(
            "portal.example", " ".join(f"s{i}.example" for i in range(350)))
        for source, reason in [
            (site(prefix + "location /api {proxy_pass http://other;}"), "重复路径"),
            (site(prefix + prefix), "重复路径"),
            (site(prefix + "location = /api {auth_basic on;}"), "指令"),
            (site("root /sites/app; location /index.html/ {proxy_pass http://origin;}"), "内部跳转"),
            (site("location //other/ {proxy_pass http://origin;}"), "普通路径"),
            (site(f"location /y{max_path[1:]} {{proxy_pass http://origin;}}"), "8192"),
            (site(many).replace("portal.example", hosts), "32768"),
            (expanded, "8 MiB"),
        ]:
            with self.subTest(reason=reason):
                report = nginx(source, PurePosixPath("/sites"))
                self.assertIn(reason, str(report["skipped"]))
                self.assertFalse(any(report["config"].values()))
                self.assertNotIn("精确 301", str(report["warnings"]))

    def test_exact_and_prefix_can_share_the_path_and_reuse_a_service(self):
        report = nginx(site("""
            location /api/ {proxy_pass http://origin/v1/;}
            location = /api {proxy_pass http://origin/;}
            location = / {proxy_pass http://origin/home;}
            location = /status {proxy_pass http://origin;}
            location = /old {return 308 https://portal.example/new;}
        """))
        self.assertFalse(report["skipped"])
        self.assertIn("精确匹配", str(report["warnings"]))
        self.assertEqual(len(report["config"]["services"]), 1)
        prefix, api, root, status, redirect = report["config"]["routes"]
        self.assertNotIn("exactPath", prefix)
        self.assertEqual(prefix["pathPrefix"], api["pathPrefix"])
        self.assertEqual(prefix["rewritePrefix"], "/v1")
        self.assertTrue(api["stripPrefix"])
        self.assertEqual(root["rewritePrefix"], "/home")
        self.assertFalse(status["stripPrefix"])
        self.assertNotIn("rewritePrefix", status)
        self.assertEqual(redirect["redirectCode"], 308)
        self.assertTrue(all(route["exactPath"] for route in [api, root, status, redirect]))

    def test_unsupported_exact_location_never_widens_to_prefix(self):
        for location in [
            "location = /x/ {proxy_pass http://app;}",
            "location = /x {proxy_pass http://app/foo/;}",
            "location = /x {proxy_pass http://app/foo?key=hidden-value;}",
            "location = /x {proxy_pass http://app/$uri;}",
            "location = /x {proxy_pass http://app; location /x {proxy_pass http://other;}}",
            "location = /x {root /sites/app;}",
            "location = /x {proxy_pass http://app;} location = /x {proxy_pass http://other;}",
            "location = /x?key=hidden-value {proxy_pass http://app;}",
            "location =/x {proxy_pass http://app;}",
            "location = /x extra {proxy_pass http://app;}",
            "location = /%78 {proxy_pass http://app;}",
            "location {proxy_pass http://app;}",
            "location ^~ /x {proxy_pass http://app;}",
        ]:
            with self.subTest(location=location):
                report = nginx(site("location / {proxy_pass http://fallback;}" + location),
                               PurePosixPath("/sites"))
                self.assertTrue(report["skipped"])
                self.assertFalse(any(report["config"].values()))
                self.assertNotIn("hidden-value", str(report))

    def test_exact_index_cannot_shadow_internal_static_redirect(self):
        report = nginx(site("root /sites/app; location = /index.html {proxy_pass http://app;}"),
                       PurePosixPath("/sites"))
        self.assertIn("内部跳转", str(report["skipped"]))
        self.assertFalse(any(report["config"].values()))

    def test_exact_rule_cannot_merge_separate_virtual_hosts(self):
        report = nginx(site("location /x {proxy_pass http://one;}") +
                       site("location = /x {proxy_pass http://two;}"))
        self.assertTrue(report["skipped"])
        self.assertEqual(len(report["config"]["services"]), 1)
        self.assertNotIn("exactPath", report["config"]["routes"][0])

    def test_ambiguous_http_binds_are_blocked_before_emitting_either_site(self):
        other = site("location / {proxy_pass http://independent;}").replace("8081", "8099")
        for left, right in [("192.0.2.1:8081", "192.0.2.2:8081"),
                            ("[::]:8081", "8081"), ("*:8081", "127.0.0.1:8081")]:
            for first, second in ((left, right), (right, left)):
                with self.subTest(first=first, second=second):
                    a = site("location /a {proxy_pass http://one;}").replace("8081", first)
                    b = site("location /b {proxy_pass http://two;}").replace("8081", second)
                    result = nginx(a + other + b.replace("portal.example", "second.example"))
                    self.assertEqual(len(result["skipped"]), 2)
                    self.assertTrue(all("监听地址" in s["reason"] for s in result["skipped"]))
                    cfg = result["config"]
                    self.assertEqual([x["port"] for x in cfg["listeners"]], [8099])
                    self.assertEqual([s["endpoints"][0]["host"] for s in cfg["services"]],
                                     ["independent"])
                    self.assertEqual([r["serviceId"] for r in cfg["routes"]], ["svc-1"])

    def test_canonical_bindings_and_independent_virtual_hosts(self):
        for addresses in (["8081", "*:8081", "0.0.0.0:8081"],
                          ["[::1]:8081", "[0:0:0:0:0:0:0:1]:8081"]):
            servers = [site("location / {proxy_pass http://one;}")
                       .replace("8081", address).replace("portal.example", f"site-{i}.example")
                       for i, address in enumerate(addresses)]
            result = nginx("".join(servers))
            self.assertFalse(result["skipped"])
            self.assertEqual(len(result["config"]["listeners"]), 1)
            self.assertEqual(len(result["config"]["routes"]), len(addresses))

    def test_repeated_domain_cannot_merge_disjoint_paths_or_an_extra_alias(self):
        a = site("location /a {proxy_pass http://one;}")
        b = site("location /b {proxy_pass http://two;}").replace(
            "portal.example", "PORTAL.EXAMPLE additional.example")
        c = b.replace("8081", "8082")
        report = nginx(a + b + c)
        issue, = report["skipped"]
        self.assertIn("同名站点", issue["reason"])
        self.assertEqual([(r["listenerId"], r["host"], r["pathPrefix"])
                          for r in report["config"]["routes"]], [
            ("http-8081", "portal.example", "/a"),
            ("http-8082", "portal.example", "/b"),
            ("http-8082", "additional.example", "/b"),
        ])

    def test_expansion_bounded_before_attaching_any_of_the_site(self):
        multi = " ".join(f"shop{n}.example" for n in range(600))
        path = "/" + "x" * 16000
        huge = "server {server_name " + multi + ";location " + path + " {proxy_pass http://app;}}"
        cfg = nginx(huge + site("location / {proxy_pass http://other;}"))
        self.assertIn("8 MiB", str(cfg["skipped"]))
        self.assertEqual(len(cfg["config"]["routes"]), 1)
        self.assertEqual(len(cfg["config"]["listeners"]), 1)
        self.assertEqual(len(cfg["config"]["services"]), 1)
        self.assertEqual(cfg["config"]["services"][0]["id"], "svc-1")
        self.assertEqual(cfg["config"]["services"][0]["endpoints"][0]["host"], "other")

    def test_namespaces_and_stream_defaults(self):
        report = nginx("""
          http {
            upstream app { server origin.example; }
            server { listen 8090; server_name portal.example; location / { proxy_pass http://app; } }
          }
          stream {
            upstream app { server 192.0.2.1:5440 weight=2; server [2001:db8::1]:5441 backup; }
            server {
              listen 0.0.0.0:8100;
              proxy_pass app;
              proxy_half_close on;
              proxy_connect_timeout 1500ms;
              proxy_timeout 15m;
              deny 192.0.2.1;
              allow 192.0.2.0/24;
              allow 2001:db8::/32;
              deny all;
            }
            server { listen [::]:8100 udp reuseport; proxy_pass 192.0.2.99:53; }
          }""")
        self.assertFalse(report["skipped"])
        config = report["config"]
        self.assertEqual([l["protocol"] for l in config["listeners"]], ["http", "tcp", "udp"])
        self.assertTrue(all(l["bind"] == "127.0.0.1" for l in config["listeners"]))
        http, tcp, udp = config["services"]
        self.assertEqual(http["endpoints"][0]["port"], 80)
        self.assertEqual([e["port"] for e in tcp["endpoints"]], [5440, 5441])
        self.assertEqual(tcp["endpoints"][0]["weight"], 2)
        self.assertTrue(tcp["endpoints"][1]["backup"])
        self.assertEqual(tcp["denyIps"], ["192.0.2.1"])
        self.assertEqual(tcp["allowIps"], ["192.0.2.0/24", "2001:db8::/32"])
        self.assertEqual((tcp["timeoutMs"], udp["timeoutMs"]), (1500, 60000))
        first, second = config["routes"][1:]
        self.assertEqual((first["idleSeconds"], second["idleSeconds"]), (900, 600))

    def test_isolate_contexts_and_deny_unsupported_inheritance(self):
        good = site("location / { proxy_pass http://app; }")
        stream = stream_server("listen 8082; proxy_pass example.org:22;")
        result = nginx("http { " + good + " include secret-file; } " + stream)
        self.assertEqual([l["protocol"] for l in result["config"]["listeners"]], ["tcp"])
        self.assertNotIn("secret-file", str(result))
        self.assertTrue(result["skipped"])
        for config in [
            "include extra; " + good, "http { " + good + " } " + good,
            stream + stream, "stream { deny all; server {listen 20; proxy_pass app:21;} }",
            "stream { upstream app { server db; } server { listen 20; proxy_pass app; } }",
        ]:
            with self.subTest(config=config):
                result = nginx(config)
                self.assertTrue(result["skipped"])
                self.assertFalse(any(result["config"].values()))

    def test_tcp_collisions_reported_before_adding_any_services(self):
        http = "http { " + site("location / {proxy_pass http://origin;}") + " }"
        stream = stream_server("listen 8081; proxy_pass origin:22;")
        for config in [http + stream, stream + http]:
            result = nginx(config)
            self.assertTrue(result["skipped"])
            for kind in ("routes", "services", "listeners"):
                self.assertEqual(len(result["config"][kind]), 1)

    def test_no_silent_access_timeout_or_protocol_changes(self):
        extra = "listen 1234; proxy_pass db:5432;"
        for config in [
            "listen 443 ssl; proxy_pass origin:443;", "listen 80; proxy_pass $name;",
            "listen 53 udp; proxy_pass dns:53; proxy_responses 1;",
            "listen 80 proxy_protocol; proxy_pass 127.0.0.1:8080;",
            "listen 80; proxy_pass origin;", "listen 80; proxy_pass unix:/hidden-value;",
            *(extra + suffix for suffix in [
                "proxy_timeout 1500ms;", "proxy_timeout 0;", "proxy_timeout 2d;",
                "proxy_connect_timeout 2h;", "proxy_ssl on;", "proxy_half_close off;",
                "deny all;", "deny unix:;", "allow 192.0.2.2;", "allow 192.0.2.0/24; deny 192.0.2.10; deny all;",
                "allow 192.0.2.1; deny all; allow 198.51.100.1;", "deny 192.0.2.12/30x;",
            ]),
        ]:
            with self.subTest(config=config):
                result = nginx(stream_server(config))
                self.assertTrue(result["skipped"])
                self.assertNotIn("hidden-value", str(result))
                self.assertFalse(any(result["config"].values()))

    def test_proxy_rewrite_inherited_acl_and_origin_headers(self):
        result = nginx(site("""
          allow 192.0.2.0/24;
          deny all;
          proxy_http_version 1.1;
          proxy_set_header Host $http_host;
          proxy_set_header X-Real-IP $remote_addr;
          proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
          proxy_set_header X-Forwarded-Proto $scheme;
          location /api/ {proxy_pass http://app/current/;}
          location /old {deny 198.51.100.1; proxy_pass http://app/new;}
        """))
        self.assertFalse(result["skipped"])
        self.assertIn("直连 IP", str(result["warnings"]))
        self.assertIn("保留显式端口", str(result["warnings"]))
        self.assertNotIn("省略默认端口", str(result["warnings"]))
        cfg = result["config"]
        first, second, redirect = cfg["routes"]
        self.assertEqual([first["rewritePrefix"], second["rewritePrefix"]], ["/current", "/new"])
        self.assertEqual(redirect["redirect"], "/api/")
        self.assertNotIn("serviceId", redirect)
        self.assertEqual(cfg["services"][0]["allowIps"], ["192.0.2.0/24"])
        for service in cfg["services"]:
            self.assertFalse(service["preserveHost"])
            self.assertEqual(service["hostHeader"], {"mode": "requestAuthority"})
        self.assertEqual(cfg["services"][1]["denyIps"], ["198.51.100.1"])
        self.assertEqual(cfg["services"][1]["allowIps"], [])

    def test_distinct_host_modes_and_whole_header_group_inheritance(self):
        report = nginx(site("""
          proxy_set_header Host $host;
          location / {proxy_pass http://app;}
          location /same {proxy_set_header host $host; proxy_pass http://app;}
          location /raw {proxy_set_header Host $http_host; proxy_pass http://app;}
          location /fixed {proxy_set_header HOST "Origin.Example:8443"; proxy_pass http://app;}
          location /target {proxy_set_header X-Real-IP $remote_addr; proxy_pass http://app;}
        """))
        self.assertFalse(report["skipped"])
        self.assertIn("整组替换", str(report["warnings"]))
        self.assertIn("未知域名", str(report["warnings"]))
        services = report["config"]["services"]
        self.assertEqual([(s["preserveHost"], s.get("hostHeader")) for s in services], [
            (False, {"mode": "requestName"}), (False, {"mode": "requestAuthority"}),
            (False, {"mode": "fixed", "value": "Origin.Example:8443"}), (False, None),
        ])
        self.assertEqual([r["serviceId"] for r in report["config"]["routes"]],
                         ["svc-1", "svc-1", "svc-2", "svc-3", "svc-4"])

    def test_http_host_inherits_until_any_local_header_replaces_the_group(self):
        cfg = nginx(site("""
          proxy_set_header HOST "$http_host";
          location /one {proxy_pass https://origin.example;}
          location /two {proxy_pass https://origin.example; proxy_set_header Host $http_host;}
          location /three {proxy_pass https://origin.example; proxy_set_header X-Real-IP $remote_addr;}
        """))
        self.assertFalse(cfg["skipped"])
        raw, plain = cfg["config"]["services"]
        self.assertEqual(raw["hostHeader"], {"mode": "requestAuthority"})
        self.assertFalse(raw["preserveHost"])
        self.assertNotIn("hostHeader", plain)
        self.assertFalse(plain["preserveHost"])
        self.assertEqual(raw["endpoints"], plain["endpoints"])
        self.assertEqual(raw["endpoints"][0]["port"], 443)
        self.assertEqual([r["serviceId"] for r in cfg["config"]["routes"]],
                         [raw["id"], raw["id"], plain["id"]])

    def test_literal_host_retains_spelling_without_changing_the_target(self):
        for value in ["Origin.Example", "localhost:1", "192.0.2.1:65535", "[2001:DB8::1]:443"]:
            with self.subTest(value=value):
                report = nginx(site("location / { proxy_pass https://app; proxy_set_header "
                                    "Host " + value + "; }"))
                self.assertFalse(report["skipped"])
                self.assertNotIn("省略默认端口", str(report["warnings"]))
                service, = report["config"]["services"]
                self.assertEqual(service["hostHeader"], {"mode": "fixed", "value": value})
                self.assertEqual(service["endpoints"], [dict(host="app", port=443, weight=1, backup=False)])
                self.assertNotIn("serverName", service)

    def test_invalid_host_rejects_entire_site_without_echoing_input(self):
        for value in [
            "$proxy_host", "$host:8443", "app.$host", "app:$port", '""', '"two hosts"',
            "*.example", "https://app", "hidden-value@app", "app/hidden-value", "app?hidden-value",
            "app:", "app:+80", "app:0", "app:65536", "app:80:80", "app:８０", "K.example",
            "2001:db8::1", "[bad]", "[::1]:", "[::1]:80x", "a" * 64 + ".example",
            "$http_host; proxy_set_header HOST hidden-value",
            "$http_host:8443", "prefix.$http_host", "$http_host$server_port", "$http_host_more",
        ]:
            with self.subTest(value=value):
                report = nginx(site("location / {proxy_pass http://fallback;} "
                                    "location /api {proxy_pass http://app; proxy_set_header Host " + value + ";}"))
                self.assertTrue(report["skipped"])
                self.assertFalse(any(report["config"].values()))
                self.assertNotIn("hidden-value", str(report))

    def test_reject_complex_actions_without_fallback_or_leaking_values(self):
        for args in [
            "proxy_pass http://app/new;", "proxy_pass http://app/new/?key=hidden-value;",
            "proxy_pass http://app/$uri;", "proxy_pass http://app/../admin/;",
            "proxy_pass http://app; proxy_set_header Authorization hidden-value;",
            "proxy_pass http://app; proxy_set_header Host $host; proxy_set_header host $host;",
            "proxy_pass http://app; proxy_set_header X-Real-IP hidden-value;",
            "proxy_pass http://app; return 308 https://portal.example/app;",
            "return 302 https://hidden-value@new.example/;", "return 301 https://app/$request_uri;",
            "return 308 https://app/path?token=hidden-value;", "return 302 /local;",
        ]:
            with self.subTest(args=args):
                result = nginx(site("location / {proxy_pass http://app;} location /api/ {" + args + "}"))
                self.assertTrue(result["skipped"])
                self.assertFalse(any(result["config"].values()))
                self.assertNotIn("hidden-value", str(result))

    def test_server_redirect(self):
        result = nginx(site("return 301 https://portal.example:443/new;"))
        self.assertFalse(result["skipped"])
        route = result["config"]["routes"][0]
        self.assertEqual(route["pathPrefix"], "/")
        self.assertEqual(route["redirectCode"], 301)
        self.assertEqual(route["redirect"], "https://portal.example:443/new")
        self.assertEqual(result["config"]["services"], [])
