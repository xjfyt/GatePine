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


def checked_path(value):
    require(isinstance(value, str) and len(value) <= 16384
            and re.fullmatch(r"/[a-zA-Z0-9._~/\-]*", value)
            and "//" not in value and not {".", ".."}.intersection(value.split("/")),
            "仅支持普通路径前缀")
    return value


def fixed_redirect(code, url):
    require(type(code) is int and code in (301, 302, 303, 307, 308)
            and isinstance(url, str) and len(url) <= 8192, "重定向状态或地址无效")
    match = re.fullmatch(r"https?://([^/]+)(/.*)?", url)
    require(match, "重定向仅支持固定 HTTP(S) 地址")
    destination = endpoint(match[1], 80)["host"]
    if re.fullmatch(r"(?:[0-9]+|0x[a-f0-9]*)", destination.split(".")[-1]):
        try:
            ipaddress.IPv4Address(destination)
        except ValueError:
            raise Unsupported("重定向目标中的数字地址需要手工核对") from None
    checked_path(match[2] or "/")
    return dict(action="redirect", redirectCode=code, redirect=url)


class Draft:
    def __init__(self):
        self.config = dict(listeners=[], services=[], routes=[], certificates=[], policies=[])
        self.warnings = []
        self.skipped = []
        self._warnings = set()
        self.keys = {}
        self.services = {}
        # Bound expansion from an upstream group or a many-domain server. Leave
        # room for the envelope when sending a compact candidate to /preview.
        self.remaining = 8 * 1024 * 1024 - 4096

    def warn(self, where, reason):
        if (where, reason) not in self._warnings:
            self._warnings.add((where, reason))
            self.warnings.append(dict(at=where, reason=reason))

    def skip(self, where, reason):
        self.skipped.append(dict(at=where, reason=reason))

    def add(self, where, port, domains, targets, protocol="http"):
        """Stage all resources before adding a site to avoid partial fallback."""
        require(domains and targets, "缺少明确的域名或目标")
        routes = self.config["routes"]
        require(len(routes) + len(domains) * len(targets) <= 32768, "路由数量超过 32768")
        listener_id = f"{protocol}-{port}"
        listener = dict(id=listener_id, protocol=protocol, bind="127.0.0.1", port=port)
        listeners = self.config["listeners"]
        fresh = listener not in listeners
        if fresh:
            require(len(listeners) < 512, "监听器数量超过 512")
            require(not any(item["port"] == port and protocol != "udp" and item["protocol"] != "udp"
                            for item in listeners), "回环地址的 TCP 端口已占用")
        remaining = self.remaining

        def reserve(item):
            nonlocal remaining
            remaining -= len(json.dumps(item, separators=(",", ":"))) + 1
            require(remaining >= 0, "展开后草案接近管理请求 8 MiB 限额，请拆分迁移")

        if fresh:
            reserve(listener)
        pending, service_ids, prepared = [], {}, []
        for path, methods, action, service in targets:
            prefix = checked_path(path).rstrip("/") or "/"
            if action.get("exactPath"):
                require(path == prefix, "精确路径不支持非根路径的尾斜杠，不能将其静默移除")
                self.warn(where, "精确匹配区分大小写，请复核路径规范化、百分号编码及上游收到的路径")
            elif prefix != "/":
                self.warn(where, "按完整路径段匹配，需核对尾斜杠、同名前缀及重定向行为")
            if service:
                nodes = service["endpoints"]
                require(1 <= len(nodes) <= 256, "服务节点数量超限")
                require(len({(e["host"], e["port"]) for e in nodes}) == len(nodes), "服务节点重复")
                signature = json.dumps(service, sort_keys=True)
                sid = self.services.get(signature) or service_ids.get(signature)
                if not sid:
                    size = len(self.services) + len(service_ids)
                    require(size < 4096, "服务数量超过 4096")
                    sid = service_ids[signature] = f"svc-{size + 1}"
                    pending.append(dict(id=sid, **service))
                    reserve(pending[-1])
                action = dict(serviceId=sid, **action)
            prepared.append((prefix, methods, action))

        additions, keys = [], {}
        for domain in domains:
            host = hostname(domain, wildcard=True) if protocol == "http" else "*"
            if host.startswith("*."):
                self.warn(where, "通配域名只匹配单标签，请核对深层子域名")
            for prefix, methods, action in prepared:
                exact = action.get("exactPath", False)
                key = (listener_id, host, prefix, exact)
                require(key not in keys, "存在重复路径")
                # An exact and a prefix location may share one server block.
                # Never combine them from conflicting virtual hosts.
                require((listener_id, host, prefix, not exact) not in self.keys,
                        "不同站点含同名精确和前缀路由，需手工消歧")
                previous, count = self.keys.get(key, (set(), 0))
                require(not count or (previous and methods and previous.isdisjoint(methods)),
                        "同协议、端口、域名和路径已有重叠规则，需手工消歧")
                require(count < 256, "同级路由超过 256 条")
                keys[key] = (previous.union(methods), count + 1)
                route = dict(id=f"route-{len(routes) + len(additions) + 1}", listenerId=listener_id, **action)
                if protocol == "http":
                    route.update(host=host, pathPrefix=prefix, methods=methods)
                reserve(route)
                additions.append(route)

        if fresh:
            listeners.append(listener)
        self.remaining = remaining
        self.keys.update(keys)
        self.services.update(service_ids)
        self.config["services"].extend(pending)
        routes.extend(additions)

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


def nginx_host(value):
    if value == "$http_host":
        return dict(preserveHost=False, hostHeader=dict(mode="requestAuthority"))
    if value == "$host":
        return dict(preserveHost=False, hostHeader=dict(mode="requestName"))
    # Validate as a literal authority but retain the original spelling on the wire.
    try:
        require(value.isascii() and len(value) <= 259, "Host 需手工迁移")
        endpoint(value, 80)
    except Unsupported:
        raise Unsupported("Host 仅支持 $host、$http_host 或固定主机和可选端口") from None
    return dict(preserveHost=False, hostHeader=dict(mode="fixed", value=value))


def group(nodes, allowed, blocks=()):
    result = {}
    for node in nodes:
        require(node.name in allowed and (node.children is not None) == (node.name in blocks),
                f"第 {node.line} 行指令需手工处理，保留整组配置待复核")
        if node.name in ("allow", "deny"):
            result.setdefault("access", []).append(node)
            continue
        if node.name == "proxy_set_header":
            headers = result.setdefault("proxy_set_header", {})
            require(len(node.args) == 2, "自定义代理头需手工迁移")
            key, value = node.args[0].lower(), node.args[1]
            require(key not in headers, f"第 {node.line} 行重复设置代理头")
            if key == "host":
                headers[key] = nginx_host(value)
                continue
            allowed_values = {
                "x-real-ip": ("$remote_addr",),
                "x-forwarded-for": ("$remote_addr", "$proxy_add_x_forwarded_for"),
                "x-forwarded-proto": ("$scheme",),
            }
            require(value in allowed_values.get(key, ()),
                    f"第 {node.line} 行自定义代理头需手工迁移")
            headers[key] = value
            continue
        if node.name == "proxy_http_version":
            require(node.args == ["1.1"], "仅支持指定 HTTP/1.1 代理")
        require(node.name not in result or node.name in blocks, f"第 {node.line} 行重复配置")
        if node.name in blocks:
            result.setdefault(node.name, []).append(node)
        else:
            result[node.name] = node.args
    return result


def access_rules(nodes):
    """Only convert first-match ACLs expressible as deny before allow."""
    if not nodes:
        return {}
    deny, allow = [], []
    for index, node in enumerate(nodes):
        require(len(node.args) == 1, "来源规则参数无效")
        is_deny = node.name == "deny"
        entry = node.args[0]
        if entry == "all":
            require(index == len(nodes) - 1 and bool(allow) == is_deny,
                    "仅支持先拒绝后允许并以 deny all 结尾的白名单，或独立黑名单")
            break
        require(not is_deny or not allow, "来源规则先后顺序无法等价转换")
        try:
            require(re.fullmatch(r"[a-fA-F0-9.:]+(?:/[0-9]{1,3})?", entry), "来源 IP 或网段无效")
            network = ipaddress.ip_network(entry)
        except ValueError:
            raise Unsupported("来源 IP 或网段无效") from None
        require(network.version == 4 or network.network_address.ipv4_mapped is None,
                "映射 IPv6 来源规则需要手工复核")
        (deny if is_deny else allow).append(str(network if "/" in entry else network.network_address))
    else:
        require(not allow, "白名单必须以 deny all 结尾")
    require(len(allow) <= 256 and len(deny) <= 256, "来源规则数量超限")
    return dict(allowIps=allow, denyIps=deny)


def upstream(nodes, default=80):
    endpoints = []
    for node in nodes:
        require(node.name == "server" and node.args and node.children is None, "上游包含特殊策略")
        weight, backup = None, False
        for option in node.args[1:]:
            if option == "backup" and not backup:
                backup = True
            elif option.startswith("weight=") and weight is None:
                weight = number(option[7:])
            else:
                raise Unsupported("上游节点含未支持的选项")
        endpoints.append(endpoint(node.args[0], default, weight or 1, backup))
    require(any(not e["backup"] for e in endpoints), "缺少主节点")
    return endpoints


def resolve_nodes(target, groups, default=None):
    name = target.lower()
    if name in groups:
        require(groups[name], "引用了无法自动迁移的上游组")
        return groups[name]
    return [endpoint(target, default)]


def nginx_action(path, options, groups, sites_root, *, exact=False):
    if "return" in options:
        args = options["return"]
        require(len(args) == 2 and len(options) == 1, "仅支持独立固定重定向")
        return fixed_redirect(number(args[0]), args[1]), None
    if "proxy_pass" in options:
        urls = options["proxy_pass"]
        require(len(urls) == 1 and "try_files" not in options, "代理目标或 try_files 需复核")
        match = re.fullmatch(r"(https?)://([^/]+)(/.*)?", urls[0])
        require(match, "代理 URI 替换、变量或动态目标需手动迁移")
        protocol, target, uri = match.groups()
        action = dict(action="proxy", stripPrefix=uri == "/" and path != "/")
        if uri:
            checked_path(uri)
            if exact:
                # With no unmatched suffix the whole path is replaced. A
                # trailing slash on a non-root URI cannot be represented.
                require(uri == "/" or not uri.endswith("/"),
                        "精确代理的非根目标含尾斜杠，需手工改写")
            else:
                require(uri.endswith("/") == path.endswith("/"),
                        "代理路径尾斜杠不一致，需手工改写")
            if uri != "/":
                action["rewritePrefix"] = uri.rstrip("/")
        nodes = resolve_nodes(target, groups, 443 if protocol == "https" else 80)
        headers = options.get("proxy_set_header", {})
        return action, dict(protocol=protocol, endpoints=nodes,
                            **headers.get("host", dict(preserveHost=False)),
                            **access_rules(options.get("access")))
    require(not exact, "精确 location 仅支持固定代理或重定向，静态目录和内部跳转需复核")
    require("access" not in options, "静态站点来源限制需手工配置策略")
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


def listen_address(value):
    match = re.fullmatch(r"(?:(\*|[0-9.]+|\[[:0-9a-fA-F]+\]):)?([0-9]+)", value)
    require(match, "仅支持固定 IP 与端口监听")
    address = "0.0.0.0"
    if match[1] and match[1] != "*":
        try:
            if match[1].startswith("["):
                address = str(ipaddress.IPv6Address(match[1][1:-1]))
            else:
                address = str(ipaddress.IPv4Address(match[1]))
        except ValueError:
            raise Unsupported("监听 IP 地址无效") from None
    return address, number(match[2])


def listen_port(value):
    return listen_address(value)[1]


def conflicting_http_ports(servers):
    # The draft maps every address to loopback. Check the complete set before
    # emitting even the first site, so order cannot select an arbitrary bind.
    bindings, conflicts = {}, set()
    for server in servers:
        listens = [n.args for n in server.children if n.name == "listen"] or [["80"]]
        if len(listens) != 1 or len(listens[0]) != 1:
            continue  # The normal converter diagnoses unsupported listeners.
        try:
            address, port = listen_address(listens[0][0])
        except Unsupported:
            continue
        if bindings.setdefault(port, address) != address:
            conflicts.add(port)
    return conflicts


def nginx_server(report, node, groups, sites_root, conflicts, imported):
    where = f"server:{node.line}"
    allowed = ("root", "try_files", "index", "proxy_set_header", "proxy_http_version",
               "allow", "deny", "return")
    require(not any(x.name.startswith("ssl") or "ssl" in x.args for x in node.children),
            "HTTPS 站点需手动导入证书、绑定域名，未降级为 HTTP")
    options = group(node.children, (*allowed, "listen", "server_name", "location"), ("location",))
    listen = options.pop("listen", ["80"])
    require(len(listen) == 1, "仅支持单个普通 HTTP 监听")
    port = listen_port(listen[0])
    require(port not in conflicts, "不同 HTTP 监听地址共用端口，映射到回环会合并站点，请按原地址拆分")
    domains = options.pop("server_name", [])
    locations = options.pop("location", [])
    if "return" in options:
        require(not locations, "站点重定向不能与 location 组合")
        locations.append(Directive("location", ["/"], [], node.line))
    if "root" in options and not any(x.args == ["/"] for x in locations):
        locations.append(Directive("location", ["/"], [], node.line))
    require(domains and 0 < len(locations) * len(domains) <= 32768, "缺少站点域名或路径，或路由数量超限")
    site_keys = {(port, name.lower()) for name in domains}
    require(imported.isdisjoint(site_keys), "同一 HTTP 入口已导入同名站点，请分别核对 server 块")
    exact_paths = {loc.args[1] for loc in locations if len(loc.args) == 2 and loc.args[0] == "="}
    targets, redirects = [], []
    for location in locations:
        exact = len(location.args) == 2 and location.args[0] == "="
        require((exact or len(location.args) == 1) and location.args[-1].startswith("/"),
                "仅支持普通路径或 location = /path，其他修饰符、正则和命名 location 需手工迁移")
        path = location.args[-1]
        local = group(location.children, (*allowed, "proxy_pass"))
        effective = {**options, **local}
        action, service = nginx_action(path, effective, groups, sites_root, exact=exact)
        if exact:
            action["exactPath"] = True
        elif service and path != "/" and path.endswith("/") and path[:-1] not in exact_paths:
            require(len(checked_path(path)) <= 8192, "补齐尾斜杠的重定向目标超过 8192 字节")
            redirects.append((location.line, path))
        if action["action"] == "static":
            report.warn(where, "只迁移挂载关系，请另行复制静态文件，复核 SPA 导航、索引及缺失文件")
        if "rewritePrefix" in action:
            report.warn(where, "代理 URI 按路径段替换，需对比前缀本身、尾斜杠及查询参数")
        if service and "proxy_set_header" in effective:
            report.warn(where, "请复核回源 Host 和 TLS 名称。来源头按直连 IP 重建，不保留原转发链")
            if service.get("hostHeader", {}).get("mode") == "requestAuthority":
                report.warn(where, "$http_host 转为 requestAuthority，保留显式端口。"
                            "请核对上游接收的域名范围和无 Host 请求的处理")
            if "proxy_set_header" in local and "proxy_set_header" in options:
                report.warn(where, "location 的 proxy_set_header 按整组替换站点设置，请复核实际回源头")
        targets.append((path, [], action, service))
    # Keep source order and validate generated exact matches with the whole site.
    for _, path in redirects:
        action = dict(action="redirect", exactPath=True, redirectCode=301,
                      redirect=path, redirectKeepQuery=True)
        targets.append((path[:-1], [], action, None))
    if any(action["action"] == "static" for _, _, action, _ in targets):
        require(not any(action.get("exactPath") and path.endswith("/index.html")
                        for path, _, action, _ in targets),
                "精确索引与静态目录共存，需复核内部跳转后的路由")
    report.add(where, port, domains, targets)
    imported.update(site_keys)
    for line, _ in redirects:
        report.warn(f"location:{line}",
                    "已为缺尾斜杠的请求补齐精确 301。站内 Location 保留非空原始查询，"
                    "不回源。请核对 Nginx 绝对地址和默认 HTML 正文差异")
    report.warn("nginx", "未知域名不会自动回退到首个 HTTP 站点，请核对显式域名路由")


def timeout_ms(args, maximum):
    match = len(args) == 1 and re.fullmatch(r"([0-9]{1,11})(ms|s|m|h)?", args[0])
    require(match, "超时仅支持单个毫秒、秒、分钟或小时值")
    ms = int(match[1]) * {"ms": 1, "s": 1000, "m": 60_000, "h": 3_600_000}[match[2] or "s"]
    require(0 < ms <= maximum, "超时超出可迁移范围")
    return ms


def nginx_stream(report, node, groups):
    where = f"stream.server:{node.line}"
    options = group(node.children, ("listen", "proxy_pass", "proxy_connect_timeout",
                                    "proxy_timeout", "allow", "deny", "proxy_half_close"))
    listen = options.get("listen", [])
    require(listen and len(set(listen[1:])) == len(listen) - 1
            and set(listen[1:]) <= {"udp", "reuseport"}, "仅支持单个普通 TCP 或 UDP 监听")
    port = listen_port(listen[0])
    protocol = "udp" if "udp" in listen else "tcp"
    if "proxy_half_close" in options:
        require(protocol == "tcp" and options["proxy_half_close"] == ["on"],
                "仅支持 TCP 双向半关闭")
    targets = options.get("proxy_pass", [])
    require(len(targets) == 1, "四层代理需单一固定目标")
    nodes = resolve_nodes(targets[0], groups)
    connect = timeout_ms(options.get("proxy_connect_timeout", ["60s"]), 3_600_000)
    idle = timeout_ms(options.get("proxy_timeout", ["10m"]), 31_536_000_000)
    require(idle % 1000 == 0, "会话超时仅支持整秒")
    service = dict(protocol=protocol, endpoints=nodes, timeoutMs=connect,
                   **access_rules(options.get("access")))
    action = dict(action="proxy", idleSeconds=idle // 1000)
    report.add(where, port, ["*"], [("/", [], action, service)], protocol)
    report.warn(where, "仅迁移四层转发。请核对 TCP 半关闭、UDP 会话、端口复用、建连重试与主备切换")


def nginx_context(report, nodes, sites_root, stream=False):
    groups, servers = {}, []
    for node in nodes:
        if node.name == "upstream" and len(node.args) == 1:
            name = node.args[0].lower()
            try:
                require(name not in groups, "上游组重名")
                require(re.fullmatch(r"[a-z0-9_.-]+", name), "上游组名称无效")
                groups[name] = upstream(node.children or [], None if stream else 80)
            except Unsupported as exc:
                groups[name] = None
                report.skip(f"upstream:{node.line}", str(exc))
        elif node.name == "server" and not node.args and node.children is not None:
            servers.append(node)
        else:
            report.skip(f"line:{node.line}", "未解析 include 或继承指令，跳过整个所属配置块")
            return
    conflicts = set() if stream else conflicting_http_ports(servers)
    imported = set()
    for node in servers:
        try:
            if stream:
                nginx_stream(report, node, groups)
            else:
                nginx_server(report, node, groups, sites_root, conflicts, imported)
        except Unsupported as exc:
            kind = "stream.server" if stream else "server"
            report.skip(f"{kind}:{node.line}", str(exc))


def nginx(text, sites_root=None):
    report = Draft()
    report.warn("nginx", "草案仅绑定回环。请核对默认站点、Host、回源 TLS、重定向及监听地址")
    nodes = directives(text)
    if not any(node.name in ("http", "stream") for node in nodes):
        nginx_context(report, nodes, sites_root)
    else:
        contexts = {}
        for node in nodes:
            if node.name not in ("http", "stream") or node.name in contexts or node.args or node.children is None:
                report.skip(f"line:{node.line}", "仅支持独立 http、stream 块，其他全局指令与重复块需先核对")
                return report.report()
            contexts[node.name] = node.children
        for kind, children in contexts.items():
            nginx_context(report, children, sites_root, stream=kind == "stream")
    return report.report()


def items(value):
    """Accept an array, a Console page, or a page wrapped in a data field."""
    for _ in range(2):
        if not isinstance(value, dict):
            break
        require(value.keys() <= {"data", "total", "pageSize", "pageNum", "code", "message",
                                 "requestId", "success"} and value.get("success", True) is True,
                "返回数据失败或含未知分页字段，请确认完整后提供对象数组")
        if {"total", "pageSize", "pageNum"}.intersection(value):
            rows = value.get("data")
            size, page, total = value.get("pageSize", 1), value.get("pageNum", 1), value.get("total")
            require(isinstance(rows, list) and type(total) is int and total == len(rows)
                    and type(page) is int and page == 1 and type(size) is int and size > 0
                    and ("pageSize" not in value or size >= total),
                    "分页信息无效或不完整，请合并每一页后再迁移")
        value = value.get("data")
    require(isinstance(value, list) and all(isinstance(row, dict) for row in value),
            "需提供对象数组或完整 data 分页")
    return value


def simple_fields(obj, allowed, *, optional=(), disabled=()):
    for key, value in obj.items():
        if key in allowed or (key in optional and value in (None, "")):
            continue
        if key in disabled and (value is None or isinstance(value, dict) and value.get("enabled") is False):
            continue
        raise Unsupported("存在启用的插件、额外条件、代理设置或未知字段，需手工核对")


def higress_source(source):
    simple_fields(source, ("name", "type", "domain", "port", "protocol", "sni", "version", "builtIn",
                           "vport", "properties"))
    require(all(source.get(k) in (None, {}) for k in ("vport", "properties")),
            "需复核虚拟端口或服务发现设置")
    kind = source.get("type")
    require(kind in ("dns", "static"), "动态注册中心需手动创建服务")
    protocol = source.get("protocol")
    if protocol in (None, ""):
        protocol = "http"
    require(isinstance(protocol, str) and protocol.lower() in ("http", "https"), "不支持的回源协议")
    domain = source.get("domain")
    require(isinstance(domain, str) and domain, "服务源缺少地址")
    addresses = [item.strip() for item in domain.split(",")]
    require(len(addresses) <= 256, "服务节点数量超限")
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
    if sni not in (None, ""):
        require(isinstance(sni, str) and protocol.lower() == "https", "SNI 与回源协议冲突")
    return kind, addresses, protocol.lower(), hostname(sni) if sni else "", source.get("port")


def higress_service(report, where, services, sources):
    require(isinstance(services, list) and len(services) == 1 and isinstance(services[0], dict),
            "路由需唯一服务，服务间灰度权重不能直接转换为节点权重")
    ref = services[0]
    simple_fields(ref, ("name", "weight", "port"), optional=("version",))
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
    return dict(protocol=protocol, endpoints=endpoints, serverName=sni)


def active_action(obj):
    if obj is None:
        return None
    require(isinstance(obj, dict) and isinstance(obj.get("enabled"), bool), "路由动作缺少有效启用标志")
    return obj if obj["enabled"] else None


def higress_route(report, where, route, sources, port):
    simple_fields(route, ("name", "domains", "path", "methods", "services", "version", "readonly",
                          "rewrite", "redirect", "headers", "urlParams"),
                  optional=("timeout",),
                  disabled=("authConfig", "mock", "rateLimit", "retries", "cors", "headerModify"))
    require(all(route.get(k) in (None, []) for k in ("headers", "urlParams")),
            "请求头与查询参数条件需手工复核")
    match = route.get("path")
    require(isinstance(match, dict) and match.get("matchType") == "PRE", "仅支持 PRE 路径前缀")
    simple_fields(match, ("matchType", "matchValue", "caseSensitive"))
    path = checked_path(match.get("matchValue"))
    require(match.get("caseSensitive") is None or isinstance(match["caseSensitive"], bool),
            "路径大小写选项无效")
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
    rewrite, redirect = active_action(route.get("rewrite")), active_action(route.get("redirect"))
    services = route.get("services")
    if redirect:
        simple_fields(redirect, ("enabled", "status", "url"))
        require(not rewrite and services in (None, []), "重定向与重写或上游混用，需复核动作顺序")
        action = fixed_redirect(redirect.get("status"), redirect.get("url"))
        service = None
        report.warn(where, "固定跳转需核对目标地址、请求方法及查询串处理")
    else:
        action = dict(action="proxy")
        if rewrite:
            simple_fields(rewrite, ("enabled", "path"), optional=("host",))
            dest = checked_path(rewrite.get("path"))
            require(match.get("caseSensitive") is True and not path.endswith("/")
                    and (dest == "/" or not dest.endswith("/")),
                    "重写仅支持区分大小写且无尾斜杠的非根前缀，目标可为根")
            action["rewritePrefix"] = dest
            report.warn(where, "前缀重写需核对原路径、嵌套路径、尾斜杠和查询串")
        service = higress_service(report, where, services, sources)
    report.add(where, port, domains, [(path, methods, action, service)])


def higress(routes, sources=None, port=8080):
    report = Draft()
    report.warn("higress", "生成回环 HTTP 测试入口。发布前另行配置域名 TLS、访问控制、服务协议及全局插件")
    if sources is None:
        require(isinstance(routes, dict) and "routes" in routes, "请提供服务源及路由")
        simple_fields(routes, ("routes", "serviceSources"))
        sources = routes.get("serviceSources")
        routes = routes["routes"]
    known = {}
    for index, source in enumerate(items(sources), 1):
        name, kind = source.get("name"), source.get("type")
        where = f"source:{index}"
        if not isinstance(name, str) or not name:
            report.skip(where, "服务源缺少名称")
            continue
        try:
            service = higress_source(source)
        except Unsupported as exc:
            report.skip(where, str(exc))
            service = None
        # An unusable source still reserves its aliases. Do not redirect it to a namesake.
        aliases = [name, name + "." + kind] if isinstance(kind, str) and kind else [name]
        for alias in aliases:
            if alias in known:
                known[alias] = None
                report.skip(where, "服务源别名冲突")
            else:
                known[alias] = service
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


def parse_export(text):
    def unique(pairs):
        data = dict(pairs)
        require(len(data) == len(pairs), "导出配置存在重复字段，需核对原始文件")
        return data

    def invalid_number(_):
        raise Unsupported("导出配置含无效数值")

    return json.loads(text, object_pairs_hook=unique, parse_constant=invalid_number)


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
            result = higress(parse_export(text), parse_export(read(args.sources)) if args.sources else None,
                             number(args.port))
    except Unsupported as exc:
        parser.error(str(exc))
    except (OSError, ValueError, RecursionError):
        parser.error("无法读取或解析指定的 UTF-8 文件，请核对路径和内容格式")
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 1 if result["skipped"] else 0


if __name__ == "__main__":
    sys.exit(main())
