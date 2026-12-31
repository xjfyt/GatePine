#!/usr/bin/env python3
"""Prove per-site cutover and rollback on generated loopback fixtures only."""
import argparse
from contextlib import ExitStack, closing, contextmanager
from copy import deepcopy
import http.client
import http.server
import json
from pathlib import Path
import shutil
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts import migrate, smoke  # noqa: E402

LOCAL = smoke.LOCAL
PORTAL = smoke.HOST
ORDERS = "orders.example.test"
TLS_ONLY = "tls.example.test"
LOCKED = "locked.example.test"
PREFIX = {PORTAL: "/api", ORDERS: "/orders"}
ORIGIN = "https://app.example.test"
QUERY = "?page=2&page=3&next=%2Fstatus"
PAGE = b'<script src="./app.js"></script>'
ASSET = b"// GatePine migration fixture"
check = smoke.check


def reports(port, target):
    """One conversion per synthetic site, including intentionally partial inputs."""
    portal = migrate.nginx(f"""server {{
        listen {port};
        server_name {PORTAL};
        location = /api {{
            proxy_set_header Host $http_host;
            proxy_pass http://{LOCAL}:{target}/v2;
        }}
        location /api/ {{
            proxy_set_header Host $http_host;
            proxy_pass http://{LOCAL}:{target}/v2/;
        }}
        location /catalog/ {{
            proxy_set_header Host $http_host;
            proxy_pass http://{LOCAL}:{target}/v2/;
        }}
        location = /legacy {{ return 308 https://{PORTAL}/current; }}
        location / {{ root /srv/sites/portal; try_files $uri $uri/ =404; }}
    }}""", sites_root="/srv/sites")
    tls = migrate.nginx(f"""server {{
        listen {port} ssl;
        server_name {TLS_ONLY};
        location / {{ proxy_pass http://{LOCAL}:{target}; }}
    }}""")
    sources = [dict(name="app", type="static", domain=f"{LOCAL}:{target}")]
    services = [dict(name="app.static", port=80, weight=100)]

    def rule(domain, prefix, **options):
        return dict(domains=[domain], path=dict(matchType="PRE", matchValue=prefix,
                    caseSensitive=True), **options)

    orders = migrate.higress([
        rule(ORDERS, "/orders", methods=["GET"], services=services,
             rewrite=dict(enabled=True, path="/v2")),
        rule(ORDERS, "/orders", methods=["POST"], services=[],
             redirect=dict(enabled=True, status=307, url=f"https://{ORDERS}/create")),
    ], sources, port)
    locked = migrate.higress([
        rule(LOCKED, "/", services=services),
        rule(LOCKED, "/admin", services=services, authConfig=dict(enabled=True)),
    ], sources, port)
    return {PORTAL: portal, ORDERS: orders, TLS_ONLY: tls, LOCKED: locked}


def eligible(report):
    # A valid fallback cannot stand in for a skipped protected child.
    return bool(report["config"]["routes"]) and not report["skipped"]


def plan(sites):
    check({key for key, report in sites.items() if eligible(report)} == set(PREFIX),
          "样本站点的可迁移范围发生变化，请复核跳过项")
    check(sites[LOCKED]["config"]["routes"] and sites[LOCKED]["skipped"]
          and sites[TLS_ONLY]["skipped"], "缺少预期的完整拒绝或部分拒绝样本")
    rows = []
    for host, report in sites.items():
        services = {s["id"]: s for s in report["config"]["services"]}
        rules = []
        for route in report["config"]["routes"]:
            rule = dict(prefix=route["pathPrefix"], exact=route.get("exactPath", False),
                        methods=route["methods"], action=route["action"])
            if route["action"] == "proxy":
                service = services[route["serviceId"]]
                rule["preserveHost"] = service.get("preserveHost", False)
                if "hostHeader" in service:
                    rule["hostHeader"] = dict(service["hostHeader"])
            for field in ("rewritePrefix", "stripPrefix", "redirectCode", "redirect",
                          "redirectKeepQuery", "mount", "spa"):
                if field in route:
                    rule[field] = route[field]
            rules.append(rule)
        manual = list(report["warnings"])
        if host in PREFIX:
            manual.append(dict(at="fixture", reason="另配测试跨域策略，核对预检和实际响应"))
        if host == PORTAL:
            manual.append(dict(at="fixture", reason="另配测试证书、HTTPS 入口和静态资源"))
        rows.append(dict(host=host, source="nginx" if host in (PORTAL, TLS_ONLY) else "higress",
                         automatic=rules, manual=manual, refused=report["skipped"],
                         eligible=eligible(report)))
    return rows


def endpoint(port):
    return {"host": LOCAL, "port": port, "weight": 1}


def baseline(ports, old, cert):
    web = ports["web"]
    routes = [dict(id="old-" + prefix[1:], host=host, listenerId=f"http-{web}",
                   pathPrefix=prefix, rewritePrefix="/v1", action="proxy",
                   policyIds=["browser"], serviceId="old") for host, prefix in PREFIX.items()]
    routes.append(dict(routes[0], id="old-secure", listenerId="secure"))
    return {
        "listeners": [dict(id=f"http-{web}", protocol="http", bind=LOCAL, port=web),
                      dict(id="secure", protocol="https", bind=LOCAL, port=ports["secure"],
                           certificateIds=[cert["id"]])],
        "certificates": [cert],
        "policies": [dict(id="browser", corsOrigins=[ORIGIN], corsHeaders=["X-Trace"])],
        "services": [dict(id="old", protocol="http", preserveHost=True, endpoints=[endpoint(old)])],
        "routes": routes,
    }


def candidate(base, host, report, port, target):
    """Restricted fixture merge. Never publish input with skipped resources."""
    draft = report["config"]
    check(eligible(report), "站点含跳过项或没有任何可用路由")
    check(host in PREFIX and draft["listeners"] == [
        dict(id=f"http-{port}", bind=LOCAL, protocol="http", port=port)
    ], "站点或回环监听不符合样本")
    check(not draft["policies"] and not draft["certificates"]
          and len(draft["services"]) == 1, "样本包含额外资源")
    service = draft["services"][0]
    check(service["protocol"] == "http" and service["endpoints"] == [
        dict(endpoint(target), backup=False)
    ], "禁止向非测试上游转发")
    expected_header = {"mode": "requestAuthority"} if host == PORTAL else None
    check(not service.get("preserveHost") and service.get("hostHeader") == expected_header,
          "回源 Host 规则与站点样本不符")
    if host == PORTAL:
        check([(r["pathPrefix"], r["action"], r.get("exactPath", False)) for r in draft["routes"]] == [
            ("/api", "proxy", True), ("/api", "proxy", False), ("/catalog", "proxy", False),
            ("/legacy", "redirect", True), ("/", "static", False), ("/catalog", "redirect", True)
        ], "门户显式位置或补齐规则不符")
        redirect = draft["routes"][-1]
        check(redirect.get("redirectCode") == 301 and redirect.get("redirect") == "/catalog/"
              and redirect.get("redirectKeepQuery") is True and "serviceId" not in redirect
              and redirect["methods"] == [], "缺尾斜杠跳转不符")
    merged = deepcopy(base)
    merged["routes"] = [r for r in merged["routes"] if r["host"] != host]
    merged["services"].append(deepcopy(service))
    for route in draft["routes"]:
        check(route["host"] == host and route["listenerId"] == f"http-{port}",
              "草案引用了其他站点或入口")
        item = deepcopy(route)
        if item["action"] == "proxy":
            check(item["serviceId"] == service["id"], "回源服务不符")
            item["policyIds"] = ["browser"]
        merged["routes"].append(item)
        if host == PORTAL:
            merged["routes"].append(dict(item, id="secure-" + item["id"], listenerId="secure"))
    return merged


class Origin(smoke.HttpOrigin):
    """Tag responses so a retained stream proves exactly which origin answered."""

    def parse_request(self):
        if not super().parse_request():
            return False
        self.server.seen.append(self.command)
        return True

    def do_GET(self):
        if self.path == ("/v1/events" if self.server.tag == "A" else "/v2/events"):
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            for name in ("first", "last"):
                data = frame(self.server, name)
                self.wfile.write(b"%x\r\n" % len(data) + data + b"\r\n")
                self.wfile.flush()
                if name == "first" and not self.server.release.wait(3 * smoke.TIMEOUT):
                    self.close_connection = True
                    return
            self.wfile.write(b"0\r\n\r\n")
            return
        data = json.dumps([self.server.tag, self.command, self.headers["Host"], self.path]).encode()
        self.send_response(404 if self.path.endswith("/missing") else 200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def frame(origin, name):
    return f"data: {origin.tag}-{name}\n\n".encode()


@contextmanager
def hold(port, host, origin):
    origin.release.clear()
    with closing(http.client.HTTPConnection(LOCAL, port, timeout=smoke.TIMEOUT)) as client:
        try:
            client.request("GET", PREFIX[host] + "/events", headers={"Host": host})
            response = client.getresponse()
            check(response.status == 200 and response.getheader("Content-Type") == "text/event-stream",
                  "长流状态或类型变化")
            first = frame(origin, "first")
            check(response.read(len(first)) == first, "长流首段来源不正确")
            yield
            origin.release.set()
            check(response.read() == frame(origin, "last"), "跨版本长流未从原上游完整结束")
        finally:
            origin.release.set()


def probe(port, host, origin, suffix="/item" + QUERY, status=200, tls=None, *, authority=None):
    # Explicit expected behavior, independent of the generated route and /simulate.
    target = ("/v1" if origin.tag == "A" else "/v2") + suffix
    if authority is None:
        authority = f"{host}:{port}"
    upstream_host = (f"{LOCAL}:{origin.server_port}"
                     if host == ORDERS and origin.tag == "B" else authority)
    actual = smoke.fetch(port, PREFIX[host] + suffix, status, tls=tls,
                         headers={"Host": authority, "Origin": ORIGIN})
    received = time.monotonic_ns()
    check(actual[0]["Access-Control-Allow-Origin"] == ORIGIN, "实际响应跨域头不符")
    check(json.loads(actual[1]) == [origin.tag, "GET", upstream_host, target],
          "回源版本、请求方法、Host、路径或查询串不符")
    direct = smoke.fetch(origin.server_port, target, status, headers={"Host": upstream_host})
    check(direct[1] == actual[1], "网关响应与预期路径的直接回源响应不同")
    return received


def verify_catalog(ports, old, new, active, tls):
    for port, context in ((ports["web"], None), (ports["secure"], tls)):
        a, b = len(old.seen), len(new.seen)
        if active:
            for query in ("", "?", "?k=1&k=&q=a+b%2Fc%2f"):
                headers, body = smoke.fetch(port, "/catalog" + query, 301, tls=context)
                expected = "/catalog/" + ("" if query == "?" else query)
                check(headers.get_all("Location") == [expected] and body == b"",
                      "缺尾斜杠时的站内地址、原始查询或正文不符")
        else:
            headers, _ = smoke.fetch(port, "/catalog", 404, tls=context)
            check("Location" not in headers, "基线或回切后仍保留跳转")
        check((len(old.seen), len(new.seen)) == (a, b), "缺尾斜杠时意外回源")
        if active:
            # Separate request, never follow an address from a response.
            headers, body = smoke.fetch(port, "/catalog/", tls=context, headers={"Origin": ORIGIN})
            check(headers["Access-Control-Allow-Origin"] == ORIGIN
                  and json.loads(body) == ["B", "GET", PORTAL, "/v2/"]
                  and (len(old.seen), len(new.seen)) == (a, b + 1),
                  "补齐尾斜杠后的响应、路径或回源次数不符")


def verify(ports, host, selected, old, new, tls):
    web = ports["web"]
    for suffix in ("", "/", "/item" + QUERY):
        probe(web, host, selected, suffix)
    probe(web, host, selected, "/missing", 404)
    peer = ORDERS if host == PORTAL else PORTAL
    probe(web, peer, old)
    probe(ports["secure"], PORTAL, selected if host == PORTAL else old, tls=tls)
    fields = {"Host": host, "Origin": ORIGIN, "Access-Control-Request-Method": "GET",
              "Access-Control-Request-Headers": "X-Trace"}
    prefix = PREFIX[host]
    allow, _ = smoke.fetch(web, prefix, 204, "OPTIONS", headers=fields)
    check(allow["Access-Control-Allow-Origin"] == ORIGIN
          and allow["Access-Control-Allow-Methods"] == "GET", "跨域预检允许结果不符")
    deny, _ = smoke.fetch(web, prefix, 403, "OPTIONS",
                          headers={**fields, "Origin": "https://other.example.test"})
    check("Access-Control-Allow-Origin" not in deny, "被拒绝的预检不应带允许来源")
    smoke.fetch(web, prefix + "x", 404, headers={"Host": host})
    for blocked in (TLS_ONLY, LOCKED):
        smoke.fetch(web, "/admin", 404, headers={"Host": blocked})
    verify_catalog(ports, old, new, host == PORTAL and selected is new, tls)
    if selected.tag == "A":
        smoke.fetch(web, "/app.js", 404)
        return
    if host == PORTAL:
        # Vary only the Host field. Every dial still targets the same high
        # loopback port. Keep the independent 21-request comparison unchanged.
        for authority in (PORTAL, PORTAL + ":80", PORTAL.upper() + ".:00080", PORTAL + ":443"):
            probe(web, host, selected, authority=authority)
        redirect, _ = smoke.fetch(web, "/legacy" + QUERY, 308)
        check(redirect["Location"] == f"https://{PORTAL}/current", "固定跳转不符")
        check(smoke.fetch(web, "/")[1] == PAGE, "静态首页不符")
        check(smoke.fetch(ports["secure"], "/app.js", tls=tls)[1] == ASSET, "HTTPS 资源不符")
        location = smoke.fetch(web, "/docs" + QUERY, 308)[0]["Location"]
        check(location == "/docs/" + QUERY and smoke.fetch(web, location)[1] == PAGE,
              "目录跳转或首页不符")
        smoke.fetch(web, "/absent.js", 404)
    else:
        redirect, _ = smoke.fetch(web, prefix + QUERY, 307, "POST", headers={"Host": host})
        check(redirect["Location"] == f"https://{host}/create", "按方法跳转不符")
        smoke.fetch(web, prefix, 404, "DELETE", headers={"Host": host})


def wait_counts(admin, count):
    deadline = time.monotonic() + smoke.TIMEOUT
    while True:
        data = admin.call("/metrics")
        requests, connections = data["active"], data["connections"]["active"]
        if requests == connections == count:
            return requests, connections
        if time.monotonic() >= deadline:
            raise AssertionError(f"期望 {count} 条保留流，活动请求 {requests}，连接 {connections}")
        time.sleep(0.04)


def preview(admin, revision, config, reason):
    change = dict(baseRevision=revision, config=config, reason=reason)
    check(admin.call("/preview", change)["changes"], "预览没有报告变更")
    check(admin.call("/config")["revision"] == revision, "预览修改了版本")
    return change


def cutover(admin, ports, host, report, base, old, new, tls):
    before = admin.call("/config")
    revision = before["revision"]
    config = candidate(base, host, report, ports["web"], new.server_port)
    change = preview(admin, revision, config, f"Rehearse {host}")
    web = ports["web"]
    verify(ports, host, old, old, new, tls)
    with hold(web, host, old):
        wait_counts(admin, 1)
        published = admin.call("/publish", change)["revision"]
        check(published == revision + 1, "候选版本不符")
        verify(ports, host, new, old, new, tls)
        with hold(web, host, new):
            wait_counts(admin, 2)
            undo = dict(revision=revision, baseRevision=published, reason=f"Restore {host}")
            admin.call("/rollback", dict(undo, baseRevision=revision), expected=(409,))
            check(admin.call("/config")["revision"] == published, "过期的回切请求修改了当前版本")
            probe(web, host, new)
            start = time.monotonic_ns()
            restored = admin.call("/rollback", undo)
            acknowledged = time.monotonic_ns()
            finished = probe(web, host, old)
            check(restored["revision"] == published + 1 and restored["config"] == before["config"],
                  "回切未精确恢复基线配置")
            verify(ports, host, old, old, new, tls)
            held, _ = wait_counts(admin, 2)
        wait_counts(admin, 1)
    requests, connections = wait_counts(admin, 0)
    return dict(host=host, baseRevision=revision, candidateRevision=published,
                restoredRevision=restored["revision"], heldStreams=held,
                staleRollbackBlocked=True, controlSite=ORDERS if host == PORTAL else PORTAL,
                rollbackMs=round((acknowledged - start) / 1e6, 3),
                restoredMs=round((finished - start) / 1e6, 3),
                remainingRequests=requests, remainingConnections=connections)


def run(binary):
    openssl = shutil.which("openssl")
    check(openssl is not None, "需安装 openssl 以验证 TLS")
    with ExitStack() as stack:
        folder = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="gp-rehearsal-")))
        root = folder / "sites/portal"
        (root / "docs").mkdir(parents=True)
        for directory in (root, root / "docs"):
            (directory / "index.html").write_bytes(PAGE)
            (directory / "app.js").write_bytes(ASSET)
        _, tls, pem = smoke.make_cert(folder, openssl)
        old, new = [smoke.running_server(stack, http.server.ThreadingHTTPServer, Origin)
                    for _ in range(2)]
        old.tag, new.tag = "A", "B"
        old.seen, new.seen = [], []
        ports = smoke.fixture_ports()
        check(min(*ports.values(), old.server_port, new.server_port) >= 1024, "需要临时高端口")
        sites = reports(ports["web"], new.server_port)
        result = dict(sites=plan(sites), runs=[])
        guest = stack.enter_context(smoke.gateway(binary, folder, ports["admin"], False,
                                                 extra_env={"RUST_LOG": "off"}))
        admin = guest.session("owner", smoke.random_password(), "admin", bootstrap=True)
        cert = admin.call("/certificates/import", pem)
        base = baseline(ports, old.server_port, cert)
        admin.call("/publish", preview(admin, 0, base, "Install isolated site fixtures"))
        for host in PREFIX:
            try:
                result["runs"].append(cutover(admin, ports, host, sites[host], base, old, new, tls))
            except AssertionError as exc:
                raise AssertionError(f"{host} — {exc}") from exc
        return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--binary", type=Path, help="Local GatePine executable")
    action.add_argument("--plan-only", action="store_true", help="Convert fixtures without networking")
    args = parser.parse_args()
    try:
        result = dict(sites=plan(reports(18080, 18081))) if args.plan_only else run(args.binary)
    except Exception as exc:
        # Never dump API responses, exception command arguments or credential material.
        message = str(exc).split(". ", 1)[0] if isinstance(exc, AssertionError) else type(exc).__name__
        print(json.dumps(dict(status="failed", error=message), ensure_ascii=False), file=sys.stderr)
        return 1
    print(json.dumps(dict(status="planned" if args.plan_only else "passed", **result),
                     ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
