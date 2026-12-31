#!/usr/bin/env python3
"""Offline, conservative draft generator. Never follow includes or contact GatePine."""

import argparse
import ipaddress
import json
from pathlib import Path, PurePosixPath
import re
import shlex
import sys
from typing import NamedTuple


class Unsupported(ValueError):
    """Only static, redacted diagnostics may be passed to this exception."""


def require(ok, message):
    if not ok:
        raise Unsupported(message)


def number(value, maximum=65535):
    require(re.fullmatch(r"[0-9]{1,5}", str(value)) and 0 < int(value) <= maximum,
            "端口或权重超出范围")
    return int(value)


def hostname(value, wildcard=False):
    require(isinstance(value, str), "缺少域名")
    host = value.lower()
    name = host[2:] if wildcard and host.startswith("*.") else host
    if name != host:
        require(not re.fullmatch(r"[0-9.]+", name), "通配域名不能匹配 IP 地址")
    require(len(name) <= 253 and all(re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?", part)
                                     for part in name.split(".")), "需手动处理特殊主机名或默认站点")
    return host


def endpoint(address, default=None, weight=1, backup=False):
    match = re.fullmatch(r"(\[[0-9a-fA-F:]+\]|[\w.\-]+)(?::(\d+))?", address)
    require(match, "上游须为主机和数字端口")
    host, port = match.groups()
    if host.startswith("["):
        try:
            host = str(ipaddress.IPv6Address(host[1:-1]))
        except ValueError:
            raise Unsupported("IPv6 地址无效") from None
    else:
        host = hostname(host)
    return dict(host=host, port=number(port or default), weight=number(weight, 1000), backup=backup)


class Draft:
    def __init__(self):
        self.config = dict(listeners=[], services=[], routes=[], certificates=[], policies=[])
        self.warnings = []
        self.skipped = []
        self.keys = set()
        self.services = {}

    def warn(self, where, reason):
        self.warnings.append(dict(at=where, reason=reason))

    def skip(self, where, reason):
        self.skipped.append(dict(at=where, reason=reason))

    def add(self, where, port, domains, targets):
        """Validate every branch before adding a site to avoid partial fallback."""
        require(domains and targets, "缺少明确的域名或目标")
        require(len(self.keys) + len(domains) * len(targets) <= 32768, "路由数量超过 32768")
        new_signatures = set()
        for _, _, _, service in targets:
            if service:
                nodes = service["endpoints"]
                require(1 <= len(nodes) <= 256, "服务节点数量超限")
                require(len({(e["host"], e["port"]) for e in nodes}) == len(nodes), "服务节点重复")
                new_signatures.add(json.dumps(service, sort_keys=True))
        require(len(self.services.keys() | new_signatures) <= 4096, "服务数量超过 4096")
        rules = []
        for domain in domains:
            host = hostname(domain, wildcard=True)
            if host.startswith("*."):
                self.warn(where, "通配域名只匹配单标签，请核对深层子域名")
            for path, methods, action, service in targets:
                require(isinstance(path, str) and len(path) <= 16384
                        and re.fullmatch(r"/[a-zA-Z0-9._~/\-]*", path)
                        and "//" not in path and not {".", ".."}.intersection(path.split("/")),
                        "仅支持普通路径前缀")
                prefix = path.rstrip("/") or "/"
                if prefix != "/":
                    self.warn(where, "按完整路径段匹配，需核对尾斜杠、同名前缀及重定向行为")
                key = (port, host, prefix)
                require(key not in self.keys, "同端口、域名、路径已有规则，需手工消歧")
                rules.append((key, methods, action, service))
        require(len({rule[0] for rule in rules}) == len(rules), "存在重复路径")
        listener_id = "http-" + str(port)
        listener = dict(id=listener_id, protocol="http", bind="127.0.0.1", port=port)
        if listener not in self.config["listeners"]:
            require(len(self.config["listeners"]) < 1024, "监听器数量超过 1024")
            self.config["listeners"].append(listener)
        for key, methods, action, service in rules:
            self.keys.add(key)
            routes = self.config["routes"]
            route = dict(id=f"route-{len(routes) + 1}", listenerId=listener_id, host=key[1],
                         pathPrefix=key[2], methods=methods, **action)
            if service:
                signature = json.dumps(service, sort_keys=True)
                if signature not in self.services:
                    sid = f"svc-{len(self.services) + 1}"
                    self.services[signature] = sid
                    self.config["services"].append(dict(id=sid, **service))
                route["serviceId"] = self.services[signature]
            routes.append(route)

    def report(self):
        if not self.config["routes"] and not self.skipped:
            self.skip("input", "未找到可迁移路由")
        return dict(config=self.config, warnings=self.warnings, skipped=self.skipped)


class Directive(NamedTuple):
    name: str
    args: list
    children: object
    line: int


def directives(text):
    lexer = shlex.shlex(text, posix=True, punctuation_chars="{};")
    lexer.whitespace_split = True
    lexer.escape = ""
    tokens = iter((piece, lexer.lineno) for token in lexer
                  for piece in (token if re.fullmatch("[{};]+", token) else [token]))

    def block(depth):
        require(depth < 32, "配置嵌套过深")
        nodes, words, start = [], [], 0
        for token, line in tokens:
            if token == "}":
                require(depth and not words, "大括号不匹配或缺少分号")
                return nodes
            if token in (";", "{"):
                require(words, "指令缺少名称")
                children = block(depth + 1) if token == "{" else None
                nodes.append(Directive(words[0], words[1:], children, start))
                words = []
            else:
                if not words:
                    start = line
                words.append(token)
        require(not depth and not words, "配置未闭合或缺少分号")
        return nodes

    return block(0)


def group(nodes, allowed, blocks=()):
    result = {}
    for node in nodes:
        require(node.name in allowed and (node.children is not None) == (node.name in blocks),
                f"第 {node.line} 行指令需手工处理，保留整组配置待复核")
        require(node.name not in result or node.name in blocks, f"第 {node.line} 行重复配置")
        if node.name in blocks:
            result.setdefault(node.name, []).append(node)
        else:
            result[node.name] = node.args
    return result


def upstream(nodes):
    endpoints = []
    for node in nodes:
        require(node.name == "server" and node.args and node.children is None, "上游包含特殊策略")
        weight, backup = 1, False
        for option in node.args[1:]:
            if option == "backup":
                backup = True
            elif option.startswith("weight="):
                weight = number(option[7:])
            else:
                raise Unsupported("上游节点含未支持的选项")
        endpoints.append(endpoint(node.args[0], 80, weight, backup))
    require(any(not e["backup"] for e in endpoints), "缺少主节点")
    return endpoints


def nginx_action(path, options, groups, sites_root):
    if "proxy_pass" in options:
        urls = options["proxy_pass"]
        require(len(urls) == 1 and not options.get("try_files"), "代理目标或 try_files 需复核")
        match = re.fullmatch(r"(https?)://([^/]+)(/?)", urls[0])
        require(match, "代理 URI 替换、变量或动态目标需手动迁移")
        protocol, target, slash = match.groups()
        require(not slash or path.endswith("/"), "去前缀可能产生双斜线，需手工改写")
        name = target.lower()
        if name in groups:
            endpoints = groups[name]
            require(endpoints, "引用了无法自动迁移的上游组")
        else:
            endpoints = [endpoint(target, 443 if protocol == "https" else 80)]
        header = options.get("proxy_set_header")
        require(header in (None, ["Host", "$host"], ["Host", "$http_host"]),
                "自定义代理头需手工迁移")
        return (dict(action="proxy", stripPrefix=bool(slash and path != "/")),
                dict(protocol=protocol, endpoints=endpoints, preserveHost=bool(header)))
    root = options.get("root", [])
    require(len(root) == 1 and sites_root, "静态站点需指定 --sites-root 并检查 root")
    directory = PurePosixPath(root[0])
    require(directory.is_absolute() and directory.is_relative_to(sites_root), "静态目录超出指定根")
    mount = directory.relative_to(sites_root)
    require(mount.parts and len(str(mount).encode()) <= 1024
            and all(len(p.encode()) <= 255 and re.fullmatch(r"[\w-][\w.\-]*", p) for p in mount.parts),
            "静态挂载必须是 sites 根下的普通子目录")
    require(options.get("index", ["index.html"]) == ["index.html"], "仅支持 index.html")
    fallback = options.get("try_files")
    require(fallback in (None, ["$uri", "/index.html"], ["$uri", "$uri/", "/index.html"],
                         ["$uri", "$uri/", "=404"], ["$uri", "=404"]), "try_files 需人工复核")
    return dict(action="static", mount=str(mount),
                spa=bool(fallback and fallback[-1] == "/index.html")), None


def nginx_server(report, node, groups, sites_root):
    where = f"server:{node.line}"
    allowed = ("root", "try_files", "index", "proxy_set_header")
    require(not any(x.name.startswith("ssl") or "ssl" in x.args for x in node.children),
            "HTTPS 站点需手动导入证书、绑定域名，未降级为 HTTP")
    options = group(node.children, (*allowed, "listen", "server_name", "location"), ("location",))
    listen = options.pop("listen", ["80"])
    require(len(listen) == 1 and re.fullmatch(r"(?:(?:[0-9.]+|\*|\[[:0-9a-fA-F]+\]):)?[0-9]+", listen[0]),
            "仅支持单个普通 HTTP 监听")
    port = number(listen[0].split(":")[-1])
    domains = options.pop("server_name", [])
    locations = options.pop("location", [])
    if "root" in options and not any(x.args == ["/"] for x in locations):
        locations.append(Directive("location", ["/"], [], node.line))
    targets = []
    for location in locations:
        require(len(location.args) == 1 and location.args[0].startswith("/"),
                "精确、正则和命名 location 需手工迁移")
        path = location.args[0]
        local = group(location.children, (*allowed, "proxy_pass"))
        action, service = nginx_action(path, {**options, **local}, groups, sites_root)
        if not service:
            report.warn(where, "只迁移挂载关系，请另行复制静态文件，复核 SPA 导航、索引及缺失文件")
        targets.append((path, [], action, service))
    report.add(where, port, domains, targets)


def nginx(text, sites_root=None):
    report = Draft()
    report.warn("nginx", "草案仅绑定回环。请核对默认站点、Host、回源 TLS、重定向及监听地址")
    nodes = directives(text)
    groups, servers = {}, []
    for node in nodes:
        if node.name == "upstream" and len(node.args) == 1:
            name = node.args[0].lower()
            try:
                require(name not in groups, "上游组重名")
                require(re.fullmatch(r"[a-z0-9_.-]+", name), "上游组名称无效")
                groups[name] = upstream(node.children or [])
            except Unsupported as exc:
                groups[name] = None
                report.skip(f"upstream:{node.line}", str(exc))
        elif node.name == "server" and not node.args and node.children is not None:
            servers.append(node)
        else:
            report.skip(f"line:{node.line}", "只解析顶层独立 server 和 upstream。未读取 include 或继承配置")
    for node in servers:
        try:
            nginx_server(report, node, groups, sites_root)
        except Unsupported as exc:
            report.skip(f"server:{node.line}", str(exc))
    return report.report()


def items(value):
    """Accept an array, a Console page, or a page wrapped in a data field."""
    for _ in range(2):
        if not isinstance(value, dict):
            break
        if "total" in value and isinstance(value.get("data"), list):
            require(value["total"] == len(value["data"]), "存在分页，请合并每一页后再迁移")
        value = value.get("data")
    require(isinstance(value, list) and all(isinstance(row, dict) for row in value),
            "需提供对象数组或完整 data 分页")
    return value


def simple_fields(obj, allowed):
    for key, value in obj.items():
        if key in allowed or value in (None, {}, [], ""):
            continue
        if isinstance(value, dict) and value.get("enabled") is False:
            continue
        raise Unsupported("存在启用的插件、额外条件、代理设置或未知字段，需手工核对")


def higress_source(source):
    simple_fields(source, ("name", "type", "domain", "port", "protocol", "sni", "version", "builtIn"))
    kind = source.get("type")
    require(kind in ("dns", "static"), "动态注册中心需手动创建服务")
    protocol = source.get("protocol") or "http"
    require(isinstance(protocol, str) and protocol.lower() in ("http", "https"), "不支持的回源协议")
    domain = source.get("domain")
    require(isinstance(domain, str) and domain, "服务源缺少地址")
    addresses = [item.strip() for item in domain.split(",")]
    if kind == "static":
        for address in addresses:
            entry = endpoint(address)
            try:
                ipaddress.ip_address(entry["host"])
            except ValueError:
                raise Unsupported("静态服务源须为 IP 与端口") from None
    else:
        for address in addresses:
            hostname(address)
    sni = source.get("sni")
    require(not sni or protocol.lower() == "https", "SNI 与回源协议冲突")
    return kind, addresses, protocol.lower(), hostname(sni) if sni else "", source.get("port")


def higress_route(report, where, route, sources, port):
    simple_fields(route, ("name", "domains", "path", "methods", "services", "version", "readonly"))
    services = route.get("services")
    require(isinstance(services, list) and len(services) == 1 and isinstance(services[0], dict),
            "路由需唯一服务，服务间灰度权重不能直接转换为节点权重")
    ref = services[0]
    simple_fields(ref, ("name", "weight", "port"))
    require(ref.get("weight") in (None, 100), "服务权重需要复核")
    name = ref.get("name")
    require(isinstance(name, str) and sources.get(name), "找不到唯一兼容服务源")
    kind, addresses, protocol, sni, default = sources[name]
    if kind == "static":
        endpoints = [endpoint(a) for a in addresses]
        report.warn(where, "静态节点使用服务源内的实际端口，需核对虚拟服务端口")
    else:
        destination = number(ref["port"] if ref.get("port") is not None else default)
        endpoints = [endpoint(a, destination) for a in addresses]
    match = route.get("path")
    require(isinstance(match, dict) and match.get("matchType") == "PRE", "仅支持 PRE 路径前缀")
    simple_fields(match, ("matchType", "matchValue", "caseSensitive"))
    path = match.get("matchValue")
    if match.get("caseSensitive") is not True and path != "/":
        report.warn(where, "目标路径区分大小写，需复核原规则")
    methods = route.get("methods")
    if methods is None:
        methods = []
    require(isinstance(methods, list) and len(methods) <= 32
            and all(isinstance(m, str) and re.fullmatch("[A-Z]{1,32}", m) for m in methods)
            and len(methods) == len(set(methods)), "请求方法格式无效或重复")
    domains = route.get("domains")
    require(isinstance(domains, list) and domains, "无域名规则需要人工指定入口")
    service = dict(protocol=protocol, endpoints=endpoints, serverName=sni)
    report.add(where, port, domains, [(path, methods, dict(action="proxy"), service)])


def higress(routes, sources=None, port=8080):
    report = Draft()
    report.warn("higress", "生成回环 HTTP 测试入口。发布前另行配置域名 TLS、访问控制、服务协议及全局插件")
    if sources is None:
        require(isinstance(routes, dict) and "routes" in routes, "请提供服务源及路由")
        sources = routes.get("serviceSources")
        routes = routes["routes"]
    known = {}
    for index, source in enumerate(items(sources), 1):
        try:
            name = source.get("name")
            require(isinstance(name, str) and name, "服务源缺少名称")
            service = higress_source(source)
            # Console route names are normally qualified, e.g. "orders.static".
            for alias in (name, name + "." + service[0]):
                if alias in known:
                    known[alias] = None
                    report.skip(f"source:{index}", "服务源别名冲突")
                else:
                    known[alias] = service
        except Unsupported as exc:
            report.skip(f"source:{index}", str(exc))
    for index, route in enumerate(items(routes), 1):
        where = f"route:{index}"
        try:
            higress_route(report, where, route, known, number(port))
        except Unsupported as exc:
            report.skip(where, str(exc))
    return report.report()


def read(path):
    with path.open("rb") as fh:
        limit = 8 * 1024 * 1024
        data = fh.read(limit + 1)
        require(len(data) <= limit, "单个输入文件不得超过 8 MiB")
        return data.decode("utf-8-sig")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="source", required=True)
    ng = sub.add_parser("nginx")
    ng.add_argument("file", type=Path)
    ng.add_argument("--sites-root", type=PurePosixPath, help="源站点目录的共同父目录，仅比较路径")
    hg = sub.add_parser("higress")
    hg.add_argument("file", type=Path)
    hg.add_argument("--sources", type=Path, help="Higress 服务源 JSON 文件")
    hg.add_argument("--port", type=int, default=8080, help="回环 HTTP 测试端口")
    args = parser.parse_args()
    try:
        text = read(args.file)
        if args.source == "nginx":
            result = nginx(text, args.sites_root)
        else:
            result = higress(json.loads(text), json.loads(read(args.sources)) if args.sources else None,
                             number(args.port))
    except Unsupported as exc:
        parser.error(str(exc))
    except (OSError, ValueError, RecursionError):
        parser.error("无法读取或解析指定的 UTF-8 文件，请核对路径和内容格式")
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 1 if result["skipped"] else 0


if __name__ == "__main__":
    sys.exit(main())
