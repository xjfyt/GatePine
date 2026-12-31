#!/usr/bin/env python3
"""Compare one generated Nginx site and its unchanged GatePine draft on loopback."""
import argparse
from contextlib import ExitStack, closing, contextmanager
import http.client
import http.server
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
from typing import NamedTuple

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts import migrate, smoke  # noqa: E402

LOCAL, HOST, check = smoke.LOCAL, smoke.HOST, smoke.check
QUERY = "?page=2&page=3&next=%2Fstatus"
REDIRECT = f"https://{HOST}/current"
FIXED = "Origin.Example.Test:8443"
ASSETS = {"index.html": "home", "app.js": "// home",
          "docs/index.html": "manual", "docs/app.js": "// manual"}
# A private marker cannot collide with any wire body, even a literal status label.
DEFAULT_PAGE = object()


def fixture(port, target, sites):
    check(1024 <= min(port, target) and max(port, target) <= 65535 and port != target,
          "需要不同的临时高端口")
    check(sites.is_absolute() and re.fullmatch(r"/[-a-zA-Z0-9_./]+", str(sites)),
          "请使用普通绝对路径作为临时目录")
    origin = f"http://{LOCAL}:{target}"
    return f"""server {{
        listen {LOCAL}:{port};
        server_name {HOST};
        location /api/ {{
            proxy_set_header Host $http_host;
            proxy_pass {origin}/v2/;
        }}
        location = /host {{
            proxy_set_header Host $host;
            proxy_pass {origin}/echo;
        }}
        location = /fixed {{
            proxy_set_header Host {FIXED};
            proxy_pass {origin}/echo;
        }}
        location = /direct {{ proxy_pass {origin}/echo; }}
        location /v1 {{ proxy_pass {origin}/srv; }}
        location = /legacy {{ return 308 {REDIRECT}; }}
        location / {{ root {sites}/portal; index index.html; }}
    }}"""


def validate(report, port, target):
    cfg = report["config"]
    check(not report["skipped"] and len(cfg["routes"]) == 8, "站点未完整转换")
    listener = f"http-{port}"
    check(cfg["listeners"] == [dict(id=listener, bind=LOCAL, port=port, protocol="http")]
          and not cfg["policies"] and not cfg["certificates"], "迁移草案含额外资源")
    services = {s["id"]: s for s in cfg["services"]}
    endpoint = dict(host=LOCAL, port=target, weight=1, backup=False)
    check(len(services) == len(cfg["services"]) == 4
          and all(s["protocol"] == "http" and s["endpoints"] == [endpoint]
                  for s in services.values()), "回源地址不属于本次样本")
    modes = {"/api": (False, dict(mode="requestAuthority")), "/host": (False, dict(mode="requestName")),
             "/fixed": (False, dict(mode="fixed", value=FIXED)),
             "/direct": (False, None), "/v1": (False, None)}
    redirects = {"/legacy": (308, REDIRECT, False), "/api": (301, "/api/", True)}
    expected = {("proxy", path) for path in modes} | {("redirect", path) for path in redirects}
    expected.add(("static", "/"))
    check({(r["action"], r["pathPrefix"]) for r in cfg["routes"]} == expected,
          "站点路径或动作不完整")
    for route in cfg["routes"]:
        path = route["pathPrefix"]
        check(route["host"] == HOST and route["listenerId"] == listener and route["methods"] == [],
              "站点、监听或方法不符")
        if route["action"] == "redirect":
            code, url, keep = redirects[path]
            check(route.get("exactPath") is True and route.get("redirectCode") == code
                  and route.get("redirect") == url and route.get("redirectKeepQuery", False) is keep
                  and "serviceId" not in route, "跳转不属于本次样本")
        elif route["action"] == "static":
            check(route["mount"] == "portal", "挂载目录不属于本次样本")
        else:
            check(route.get("serviceId") in services
                  and route.get("exactPath", False) is (path in ("/host", "/fixed", "/direct")),
                  "代理目标或匹配方式不属于本次样本")
            service = services[route["serviceId"]]
            check((service["preserveHost"], service.get("hostHeader")) == modes[path],
                  "回源 Host 规则不属于本次样本")


class Origin(smoke.HttpOrigin):
    def do_GET(self):
        host = ",".join(self.headers.get_all("Host", []))
        text = f"{self.command} {host} {self.path}"
        self.server.seen.append(text)
        data = text.encode()
        self.send_response(404 if self.path == "/v2/missing" else 200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class Reply(NamedTuple):
    status: int
    body: object = ""
    location: str = ""
    upstream: tuple = ()


class Probe(NamedTuple):
    host: str
    path: str
    nginx: Reply
    gatepine: Reply
    reason: str


def probes(port, target):
    # Expectations are independent of both the conversion and the live responses.
    authority = f"{HOST}:{port}"
    variant = f"{HOST.upper()}.:{port}"
    origin = f"{LOCAL}:{target}"
    base = f"http://{authority}"

    def proxy(path, host=authority, status=200):
        text = f"GET {host} {path}"
        return Reply(status, text, upstream=(text,))

    def case(path, left, right=None, reason="", host=authority):
        return Probe(host, path, left, right or left, reason)

    return [
        case("/api", Reply(301, DEFAULT_PAGE, base + "/api/"), Reply(301, "", "/api/"),
             "均为 301 且不回源，绝对与站内 Location、默认跳转正文不同"),
        case("/api/", proxy("/v2/")),
        case("/apix", Reply(404, DEFAULT_PAGE), Reply(404), "均未回源，默认 404 正文不同"),
        case("/api/list?limit=10", proxy("/v2/list?limit=10")),
        case("/api/list" + QUERY, proxy("/v2/list" + QUERY)),
        case("/api/missing", proxy("/v2/missing", status=404)),
        case("/api/list", proxy("/v2/list", variant), host=variant),
        case("/api/default-port", proxy("/v2/default-port", HOST + ":80"), host=HOST + ":80"),
        case("/host", proxy("/echo", HOST)),
        case("/host", proxy("/echo", HOST), host=HOST.upper()),
        case("/host", proxy("/echo", HOST), host=variant),
        case("/fixed", proxy("/echo", FIXED), host=variant),
        case("/direct", proxy("/echo", origin)),
        case("/v1x", proxy("/srvx", origin), Reply(404), "普通前缀比完整路径段匹配更多路径"),
        case("/legacy" + QUERY, Reply(308, DEFAULT_PAGE, REDIRECT), Reply(308, "", REDIRECT),
             "固定目标相同，默认跳转正文不同"),
        case("/", Reply(200, ASSETS["index.html"])),
        case("/app.js", Reply(200, ASSETS["app.js"])),
        case("/docs" + QUERY, Reply(301, DEFAULT_PAGE, base + "/docs/" + QUERY),
             Reply(308, "", "/docs/" + QUERY), "目录跳转的状态、正文和目标绝对形式不同"),
        case("/docs/", Reply(200, ASSETS["docs/index.html"])),
        case("/docs/app.js", Reply(200, ASSETS["docs/app.js"])),
        case("/", Reply(200, ASSETS["index.html"]), Reply(404),
             "单站 Nginx 默认接收未知域名，候选只接收显式域名", "unknown.example.test"),
    ]


def request(port, probe, seen, source):
    start = len(seen)
    with closing(http.client.HTTPConnection(LOCAL, port, timeout=smoke.TIMEOUT)) as conn:
        conn.request("GET", probe.path, headers={"Host": probe.host, "Connection": "close"})
        res = conn.getresponse()
        data = res.read(4097)
        check(len(data) <= 4096 and res.length in (None, 0), "样本响应过大或截断")
        check(len(res.headers.get_all("Location", [])) <= 1, "样本响应含多个 Location")
        body = data.decode("ascii", "replace")
        # The generated error page footer varies by Nginx build. Never normalize
        # proxied 404 responses, static files, or a GatePine response.
        if (source and len(seen) == start and res.status in (301, 308, 404)
                and res.headers.get_content_type() == "text/html"
                and body.startswith("<html>") and f"<title>{res.status} " in body
                and f"<h1>{res.status} " in body and body.rstrip().endswith("</html>")):
            body = DEFAULT_PAGE
        return Reply(res.status, body, res.getheader("Location", ""), tuple(seen[start:]))


def compare(cases, reference, candidate):
    check(len(cases) == len(reference) == len(candidate) > 0, "回放数量不符")
    rows = []
    for case, before, after in zip(cases, reference, candidate):
        check(bool(case.reason) == (case.nginx != case.gatepine), "差异登记不完整")
        errors, details = [], {}
        for side, reply in (("nginx", before), ("gatepine", after)):
            expected = getattr(case, side)
            errors.extend(f"{side}.{key}" for key in Reply._fields
                          if getattr(reply, key) != getattr(expected, key))
            details[side + "Status"] = reply.status
            details[side + "OriginCalls"] = len(reply.upstream)
            details[side + "BodyKind"] = ("defaultHtml" if reply.body is DEFAULT_PAGE
                                          else "content" if reply.body else "empty")
            details[side + "LocationForm"] = (
                "absent" if not reply.location else
                "absolute" if reply.location.lower().startswith(("http://", "https://")) else
                "relative" if reply.location.startswith("/") and not reply.location.startswith("//")
                else "other")
        # Show the request and changed fields, never arbitrary response bodies.
        differences = [key for key in Reply._fields if getattr(before, key) != getattr(after, key)]
        rows.append(dict(host=case.host, path=case.path, reason=case.reason,
                         differences=differences, unexpected=errors, **details))
    unexpected = sum(bool(r["unexpected"]) for r in rows)
    known = sum(bool(r["reason"]) and not r["unexpected"] for r in rows)
    return dict(cases=rows, knownDifferences=known, unexpectedCases=unexpected,
                equivalent=not (known or unexpected))


@contextmanager
def reference_process(executable, folder, server):
    # One foreground process with its own prefix and PID. Never signal a host daemon.
    config = folder / "comparison.conf"
    config.write_text("""daemon off;
master_process off;
error_log stderr crit;
pid nginx.pid;
events { worker_connections 64; }
http {
    access_log off;
    client_body_temp_path body;
    proxy_temp_path proxy;
    fastcgi_temp_path fastcgi;
    scgi_temp_path scgi;
    uwsgi_temp_path uwsgi;
""" + server + "\n}\n")
    command = [executable, "-p", str(folder) + "/", "-c", str(config), "-e", "stderr"]
    proc = subprocess.Popen(command, cwd=folder, env={"LANG": "C"}, stdout=subprocess.DEVNULL)
    try:
        pidfile = folder / "nginx.pid"
        deadline = time.monotonic() + smoke.TIMEOUT
        while not pidfile.exists() or pidfile.read_text().strip() != str(proc.pid):
            check(proc.poll() is None, "独立 Nginx 启动失败")
            check(time.monotonic() < deadline, "等待独立 Nginx 启动超时")
            time.sleep(0.025)
        yield
        check(proc.poll() is None, "独立 Nginx 提前退出")
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
                raise


def run(binary, nginx):
    program = shutil.which(nginx)
    check(program, "找不到 Nginx 程序")
    with ExitStack() as stack:
        folder = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="gp-compare-"))).resolve()
        data = folder / "gateway"
        sites = data / "sites"
        for name, value in ASSETS.items():
            asset = sites / "portal" / name
            asset.parent.mkdir(parents=True, exist_ok=True)
            asset.write_bytes(value.encode())
        origin = smoke.running_server(stack, http.server.ThreadingHTTPServer, Origin)
        origin.seen = []
        ports = smoke.fixture_ports()
        port, target = ports["web"], origin.server_port
        check(ports["admin"] >= 1024, "需要临时管理高端口")
        server = fixture(port, target, sites)
        report = migrate.nginx(server, sites_root=sites)
        validate(report, port, target)
        cases = probes(port, target)
        with reference_process(str(Path(program).resolve()), folder, server):
            reference = [request(port, case, origin.seen, True) for case in cases]
        with smoke.gateway(binary, data, ports["admin"], False, extra_env={"RUST_LOG": "off"}) as guest:
            admin = guest.session("owner", smoke.random_password(), "admin", bootstrap=True)
            draft = dict(baseRevision=0, config=report["config"], reason="Compare isolated Nginx fixture")
            check(admin.call("/preview", draft)["changes"], "预览没有变更")
            check(admin.call("/config")["revision"] == 0, "预览修改了版本")
            check(admin.call("/publish", draft)["revision"] == 1, "发布版本异常")
            candidate = [request(port, case, origin.seen, False) for case in cases]
        return dict(warnings=report["warnings"], **compare(cases, reference, candidate))


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--nginx", default="nginx", help="Local Nginx executable")
    parser.add_argument("--require-equivalent", action="store_true")
    args = parser.parse_args()
    try:
        report = run(args.binary, args.nginx)
    except Exception as exc:
        reason = str(exc).split(". ", 1)[0] if isinstance(exc, AssertionError) else type(exc).__name__
        print(json.dumps(dict(status="failed", error=reason), ensure_ascii=False), file=sys.stderr)
        return 1
    failed = bool(report["unexpectedCases"]) or (args.require_equivalent and not report["equivalent"])
    print(json.dumps(dict(status="failed" if failed else "checked", **report), ensure_ascii=False, indent=2))
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
