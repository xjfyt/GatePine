#!/usr/bin/env python3
"""Opt-in Docker inventory → GatePine draft or explicitly approved endpoint refresh."""
import argparse
import copy
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
import time
from typing import NamedTuple

if __package__:
    from .renew import Management, Problem, access_key
else:
    from renew import Management, Problem, access_key


MAX_BYTES = 8 * 1024 * 1024
MAX_ROWS = 4096
GROUP = re.compile(r"[a-z0-9][a-z0-9_.-]{0,47}")
ID = re.compile(r"[A-Za-z0-9_.-]{1,64}")
LABEL = re.compile(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?")


class Binding(NamedTuple):
    service: str
    host: str
    port: int


def require(condition, message):
    if not condition:
        raise Problem(message)


def unique_object(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "JSON 中存在重复字段")
    return obj


def read_json(path, limit):
    with path.open("rb") as source:
        raw = source.read(limit + 1)
    require(len(raw) <= limit, "输入文件过大")
    return json.loads(raw, object_pairs_hook=unique_object)


def domain(value):
    require(isinstance(value, str) and value.isascii(), "需要 ASCII 域名")
    name = value.lower()
    require(len(name) <= 253 and all(LABEL.fullmatch(part) for part in name.split("."))
            and not all(part.isdigit() for part in name.split(".")), "需要精确域名")
    return name


def port(value):
    require(isinstance(value, str) and re.fullmatch(r"[1-9][0-9]{0,4}", value)
            and int(value) <= 65535, "端口须为 1 至 65535 的十进制整数")
    return int(value)


def bindings(options):
    rules = {}
    for raw in options:
        group, _, rest = raw.partition("=")
        service, _, rest = rest.partition("@")
        host, _, number = rest.partition(":")
        require(GROUP.fullmatch(group) and ID.fullmatch(service) and service not in (".", ".."),
                "同步映射须为 组名=服务ID@域名:端口")
        require(group not in rules, "同步分组不能重复")
        rules[group] = Binding(service, domain(host), port(number))
    require(len({rule.service for rule in rules.values()}) == len(rules), "同步服务不能重复")
    return rules


def allowed_networks(options):
    nets = [ipaddress.ip_network(value) for value in options]
    for version in (4, 6):
        combined = ipaddress.collapse_addresses(n for n in nets if n.version == version)
        require(all(n.prefixlen > 0 for n in combined), "不允许覆盖整个地址族")
    return nets


def address(value, nets):
    require(isinstance(value, str) and "%" not in value, "需要固定 IP 节点")
    try:
        ip = ipaddress.ip_address(value)
    except ValueError:
        raise Problem("节点必须是指定网络中的 IP") from None
    require(not (ip.is_loopback or ip.is_link_local or ip.is_multicast or ip.is_unspecified
                 or ip.is_reserved or (ip.version == 6 and ip.ipv4_mapped)
                 or (ip.version == 4 and ip.packed[0] == 0)), "节点 IP 不适用于容器回源")
    require(not nets or any(ip in net for net in nets), "节点 IP 不在指定网段")
    return str(ip)


def docker_rows(network, socket):
    """Query one local socket via the host CLI. Do not return unrelated labels or Env."""
    require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}", network),
            "请指定有效的 Docker 网络名")
    require(socket.is_absolute(), "Docker 套接字必须是本机绝对路径")
    deadline = time.monotonic() + 30
    budget = MAX_BYTES * 2
    env = {k: os.environ[k] for k in ("HOME", "PATH") if k in os.environ}

    def command(*args):
        nonlocal budget
        try:
            remaining = deadline - time.monotonic()
            require(remaining > 0, "Docker 读取超时")
            with tempfile.TemporaryFile() as output:
                subprocess.run(["docker", "--host", f"unix://{socket}", *args], check=True,
                               stdin=subprocess.DEVNULL, stdout=output, stderr=subprocess.DEVNULL,
                               timeout=remaining, env=env)
                budget -= output.tell()
                require(output.tell() <= 1024 * 1024 and budget >= 0, "Docker 结果过大")
                output.seek(0)
                return output.read().decode("utf-8").splitlines()
        except (OSError, subprocess.SubprocessError):
            raise Problem("无法读取 Docker 容器，请检查本机 CLI、套接字与网络") from None

    def ids():
        found = command("container", "ls", "--quiet", "--no-trunc",
                        "--filter", "label=gatepine.enable=true", "--filter", f"network={network}")
        require(0 < len(found) <= MAX_ROWS and len(set(found)) == len(found)
                and all(re.fullmatch(r"[a-f0-9]{64}", value) for value in found),
                "候选容器为空、过多或标识不完整")
        return sorted(found)

    # Build a fixed projection. The network name has a restricted alphabet.
    keys = ["gatepine." + key for key in ("enable", "host", "port", "group")]
    columns = [
        "{{json .ID}}", "{{json .State.Status}}",
        "{{with .State.Health}}{{json .Status}}{{else}}null{{end}}",
        *['{{json (index .Config.Labels "' + key + '")}}' for key in keys],
        '{{with (index .NetworkSettings.Networks "' + network + '")}}'
        '[{{json .IPAddress}},{{json .GlobalIPv6Address}}]{{else}}null{{end}}',
    ]
    template = "[" + ",".join(columns) + "]"
    before = ids()
    rows = []
    for offset in range(0, len(before), 32):
        batch = before[offset:offset + 32]
        lines = command("inspect", "--type=container", "--format", template, *batch)
        require(len(lines) == len(batch), "容器列表不完整")
        for container_id, line in zip(batch, lines):
            ident, status, health, enable, host, number, group, addresses = json.loads(line)
            require(ident == container_id and status == "running" and enable == "true"
                    and isinstance(addresses, list) and len(addresses) == 2,
                    "容器状态或网络发生变化，请重新预览")
            labels = dict(zip(keys, [enable, host, number, group]))
            node = dict(zip(["IPAddress", "GlobalIPv6Address"], addresses))
            rows.append({"Config": {"Labels": labels},
                         "State": {"Status": status,
                                   "Health": {"Status": health} if health is not None else None},
                         "NetworkSettings": {"Networks": {network: node}}})
    require(before == ids(), "读取期间容器列表变化，请重新预览")
    return rows


def collect(rows, network, rules, nets):
    require(isinstance(rows, list) and len(rows) <= MAX_ROWS, "需要最多 4096 项的容器数组")
    groups, hosts = {}, set()
    for row in rows:
        labels = row["Config"].get("Labels") or {}
        if labels.get("gatepine.enable") != "true":
            continue
        state = row["State"]
        if state["Status"] in ("exited", "dead", "created"):
            continue
        networks = row["NetworkSettings"]["Networks"]
        if network not in networks:
            continue
        group = labels.get("gatepine.group")
        if rules and group and group not in rules:
            continue
        host = domain(labels.get("gatepine.host"))
        group = group or host
        require(isinstance(group, str) and GROUP.fullmatch(group), "请指定合法分组，最多 48 位")
        if rules and group not in rules:
            continue
        require(state["Status"] == "running" and (state.get("Health") is None
                or state["Health"]["Status"] == "healthy"), "容器未就绪，保留原配置")
        number = port(labels.get("gatepine.port"))
        if rules:
            require((host, number) == (rules[group].host, rules[group].port),
                    "容器域名或端口与同步映射不一致")
        if group not in groups:
            require(host not in hosts, "不同分组声明了同一域名")
            hosts.add(host)
            groups[group] = (host, number, set())
        first_host, first_port, nodes = groups[group]
        require((first_host, first_port) == (host, number), "同组容器的域名和端口必须一致")
        site = networks[network]
        ip = address(site.get("IPAddress") or site.get("GlobalIPv6Address"), nets)
        require(ip not in nodes and len(nodes) < 256, "同组节点地址重复或超过 256 个")
        nodes.add(ip)
    require(groups and (not rules or groups.keys() == rules.keys()), "缺少可用分组，不移除最后一个节点")
    return groups


def by_id(objects):
    out = {}
    for obj in objects:
        key = obj["id"]
        require(ID.fullmatch(key) and key not in (".", "..") and key not in out,
                "基础配置中的资源 ID 无效或重复")
        out[key] = obj
    return out


def service_uses(cfg):
    linked, shared = {}, {a["serviceId"] for a in cfg.get("aiTargets", [])}
    for route in cfg["routes"]:
        if route.get("canaryServiceId"):
            shared.add(route["canaryServiceId"])
        aggregate = route.get("aggregate")
        if aggregate is not None:
            shared.update(source["serviceId"] for source in aggregate["sources"])
        if route.get("serviceId"):
            linked.setdefault(route["serviceId"], []).append(route)
    return linked, shared


def sync_targets(uses, service, listener, host, number, nets):
    """Refuse indirect consumers and non-owned metadata before replacing an endpoint set."""
    require(service and service["protocol"] == "http", "同步仅支持已有的 HTTP 服务")
    ident = service["id"]
    linked, shared = uses
    require(service.get("aggregatePaths", []) == [], "服务已有聚合路径授权，须手工更新节点")
    require(ident in linked and ident not in shared, "服务未绑定指定站点或被灰度、AI 部署、聚合源引用")
    for route in linked[ident]:
        require(route.get("listenerId") == listener and route.get("action") == "proxy"
                and not route.get("canaryServiceId") and route["host"].lower() == host,
                "服务由其他入口、域名或灰度分流共用")
    old = {}
    for node in service["endpoints"]:
        require(node.keys() <= {"host", "port", "weight", "backup", "drain"}
                and node["port"] == number and node.get("weight", 0) in (0, 1)
                and not node.get("backup") and not node.get("drain"),
                "特殊节点、端口变化或未知字段需人工处理")
        ip = address(node["host"], nets)
        require(ip not in old, "已有服务中存在重复节点")
        old[ip] = node
    require(0 < len(old) <= 256, "已有服务的节点数量无效")
    return old


def plan(base, rows, network, listener, rules, nets):
    groups = collect(rows, network, rules, nets)
    cfg = copy.deepcopy(base)
    ingress = by_id(cfg["listeners"]).get(listener)
    require(ingress and ingress["protocol"] in ("http", "https"), "需要已有的 HTTP(S) 监听器")
    services, routes = by_id(cfg.setdefault("services", [])), by_id(cfg.setdefault("routes", []))
    if rules:
        uses = service_uses(cfg)
    else:
        claimed = {r["host"].lower().rstrip(".") for r in cfg["routes"] if r["listenerId"] == listener}
    changes = []
    for group, (host, number, addresses) in sorted(groups.items()):
        if rules:
            ident = rules[group].service
            service = services.get(ident)
            old = sync_targets(uses, service, listener, host, number, nets)
            if old.keys() == addresses:
                continue
        else:
            ident, route_id = "docker-" + group, "docker-route-" + group
            require(ident not in services and route_id not in routes, "资源 ID 已存在，请先确认归属")
            patterns = {"", "*", host}
            if "." in host:
                patterns.add("*." + host.split(".", 1)[1])
            require(not claimed.intersection(patterns), "域名与已有路由重叠，不自动创建")
            old = {}
            service = {"id": ident, "protocol": "http", "preserveHost": True}
            cfg["services"].append(service)
            cfg["routes"].append({"id": route_id, "listenerId": listener, "host": host,
                                  "pathPrefix": "/", "action": "proxy", "serviceId": ident})
        service["endpoints"] = [old[ip] for ip in old if ip in addresses]
        for ip in sorted(addresses - old.keys()):
            node = {"host": ip, "port": number, "weight": 1, "backup": False}
            if old and "drain" in next(iter(old.values())):
                node["drain"] = False
            service["endpoints"].append(node)
        changes.append({"group": group, "host": host, "port": number, "serviceId": ident,
                        "added": sorted(addresses - old.keys()), "removed": sorted(old.keys() - addresses)})
    require(len(cfg["routes"]) <= 32768 and len(cfg["services"]) <= 4096, "超出路由或服务容量")
    return cfg, changes


def write_draft(path, config):
    # Never overwrite a previous draft, source configuration or token file.
    with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "wb") as out:
        out.write(json.dumps(config, ensure_ascii=False, indent=2, allow_nan=False).encode("utf-8"))
        out.write(b"\n")


def preview_candidate(api, candidate, changes, sync):
    require(len(json.dumps(candidate, allow_nan=False).encode()) <= MAX_BYTES - 256, "候选配置过大")
    if api is None:
        return
    preview = api("/preview", candidate)
    require(preview["trustedProxyChanges"] == [] and preview["warnings"] == [],
            "管理预览有警告，需人工检查")
    if sync:
        require(preview["config"] == candidate["config"] and isinstance(preview["changes"], list)
                and len(preview["changes"]) == len(changes)
                and all(isinstance(item, str) for item in preview["changes"]),
                "预览与节点更新不一致")


def publish(api, candidate, *, operation_id=None):
    op = operation_id or secrets.token_hex(16)
    print(f"operationId={op}", file=sys.stderr, flush=True)
    try:
        result = api("/publish", dict(candidate, operationId=op, reason="同步 Docker 服务节点"))
        require(result["ready"] is True and type(result["revision"]) is int
                and result["revision"] == candidate["baseRevision"] + 1
                and result["config"] == candidate["config"], "发布结果与预期不一致")
    except (Problem, KeyError, TypeError) as exc:
        cause = str(exc) if isinstance(exc, Problem) else "发布响应不完整"
        raise Problem(f"{cause}，请用原密钥核对 /operations/{op}，勿直接重发") from None
    return {"operationId": op, "revision": result["revision"]}


def run(args):
    rules, nets = bindings(args.sync), allowed_networks(args.allow_subnet)
    require(not args.docker_socket or args.docker, "--docker-socket 需要 --docker")
    require(bool(args.admin) == bool(args.token_file) and (not args.admin_ca or args.admin),
            "管理预览需同时指定 --admin 和 --token-file")
    may_apply = bool(args.docker and args.admin and rules and nets)
    require(args.apply is None or (may_apply and not args.output and re.fullmatch("[a-f0-9]{64}", args.apply)),
            "发布需要 --docker、--admin、--sync、--allow-subnet 和预览确认值，不能同时导出")
    rows = docker_rows(args.network, args.docker_socket or Path("/var/run/docker.sock")) \
        if args.docker else read_json(args.containers, MAX_BYTES * 2)
    if args.admin:
        api = Management(args.admin, access_key(args.token_file), args.admin_ca)
        state = api("/config")
        require(state["ready"] is True and type(state["revision"]) is int, "网关当前版本尚未就绪")
        base = state["config"]
    else:
        state = read_json(args.config, MAX_BYTES)
        base = state.get("config", state)
    config, changes = plan(base, rows, args.network, args.listener, rules, nets)
    report = {"changes": changes, "preview": "admin" if args.admin else "offline"}
    candidate = {"baseRevision": state.get("revision"), "config": config}
    preview_candidate(api if args.admin else None, candidate, changes, rules)
    if args.admin:
        report["baseRevision"] = candidate["baseRevision"]
        if changes and may_apply:
            # Bind approval to a specific snapshot and scope. Rebuilding from
            # live config avoids publishing an old or edited exported draft.
            approved = [args.admin, args.network, args.listener, sorted(args.sync),
                        sorted(args.allow_subnet), candidate, changes]
            plan_id = hashlib.sha256(json.dumps(approved, sort_keys=True).encode()).hexdigest()
            report["planId"] = plan_id
            if args.apply is not None:
                require(secrets.compare_digest(plan_id, args.apply), "候选内容已变更，请重新预览")
                report.update(publish(api, candidate))
    if args.output:
        write_draft(args.output, config)
    return report


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--containers", type=Path, help="脱敏的 Docker inspect 数组")
    source.add_argument("--docker", action="store_true", help="查询本机 Docker CLI")
    parser.add_argument("--docker-socket", type=Path)
    base = parser.add_mutually_exclusive_group(required=True)
    base.add_argument("--config", type=Path, help="基础配置或管理 API 配置响应")
    base.add_argument("--admin", help="运行实例管理地址")
    parser.add_argument("--token-file", type=Path)
    parser.add_argument("--admin-ca", type=Path)
    parser.add_argument("--network", required=True, help="指定实际网络名")
    parser.add_argument("--listener", required=True, help="现有 HTTP(S) 监听器 ID")
    parser.add_argument("--sync", action="append", default=[], metavar="GROUP=SERVICE@HOST:PORT")
    parser.add_argument("--allow-subnet", action="append", default=[], metavar="CIDR")
    parser.add_argument("--output", type=Path, help="新建完整候选配置文件")
    parser.add_argument("--apply", metavar="PLAN_ID", help="按上次预览确认值提交节点变化")
    try:
        print(json.dumps(run(parser.parse_args(argv)), ensure_ascii=False, sort_keys=True))
        return 0
    except Problem as error:
        print(str(error), file=sys.stderr)
    except FileExistsError:
        print("草案文件已存在，请选择新路径", file=sys.stderr)
    except (ValueError, OSError, AttributeError, KeyError, TypeError, RecursionError, OverflowError):
        print("输入、管理响应或文件无效，请核对格式、权限和依赖", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
