#!/usr/bin/env python3
"""Optional, local MCP stdio server for aggregate GatePine metrics. Python 3.9+."""
import http.client
import ipaddress
import json
import math
import os
from pathlib import Path
import re
import socket
import ssl
import subprocess
import sys
import threading
import time
from urllib.parse import urlsplit

VERSION = "2025-11-25"
TIMEOUT = 5.0
MAX_LINE = 64 * 1024
MAX_BODY = 4 * 1024 * 1024
ORIGIN = "http://127.0.0.1:9080"
OVERVIEW, TRAFFIC, LLM, PLUGINS = ("gatepine_" + suffix for suffix in
                                    ("overview", "traffic", "llm", "plugins"))
TOOLS = {
    OVERVIEW: "实例就绪状态、进程累计请求与字节、连接数、HTTP P95 毫秒、CPU 百分比和常驻内存字节。空值表示暂无样本。",
    TRAFFIC: "最近 1 至 60 个 UTC 分钟桶的完成请求、错误与收发字节合计。含当前未完整分钟，启动前的桶按零填充。",
    LLM: "本进程模型请求与流状态、Token 计量覆盖率（0 到 1）及首次有效输出 P95 毫秒。observed=false 表示尚未观察。",
    PLUGINS: "保留插件样本的授权与报告占用、最终失败、已移除但仍占用的标识数。未就绪时不能据此判断归属。",
}
ERRORS = {-32700: "Parse error", -32600: "Invalid request", -32601: "Method not found",
          -32602: "Invalid params", -32002: "Server not initialized"}


def catalog():
    window = {"minutes": {"type": "integer", "minimum": 1, "maximum": 60, "default": 5}}
    return [{"name": name, "description": text,
             "inputSchema": {"type": "object", "additionalProperties": False,
                             "properties": window if name == TRAFFIC else {}},
             "annotations": {"readOnlyHint": True, "destructiveHint": False}}
            for name, text in TOOLS.items()]


def require(condition):
    if not condition:
        raise ValueError()


def unique(pairs):
    row = dict(pairs)
    require(len(row) == len(pairs))
    return row


def number(value):
    value = float(value)
    require(math.isfinite(value))
    return value


def decode(raw):
    return json.loads(raw.decode("utf-8"), object_pairs_hook=unique, parse_constant=number,
                      parse_float=number)


def encode(value):
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False, allow_nan=False)


def endpoint(origin):
    # Parse once at startup. A model cannot select an address, header or path.
    require(0 < len(origin) <= 320 and re.fullmatch(r"https?://[A-Za-z0-9.\[\]:-]+/?", origin))
    parsed = urlsplit(origin)
    require(parsed.hostname and not parsed.netloc.endswith(":") and parsed.port != 0)
    host = parsed.hostname
    if "[" in parsed.netloc or "]" in parsed.netloc:
        require(re.fullmatch(r"\[[a-fA-F0-9:.]+\](?::\d+)?", parsed.netloc))
        require(ipaddress.ip_address(host).version == 6)
    else:
        require(len(host) <= 253 and all(re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?", label)
                                         for label in host.split(".")))
    if parsed.scheme == "http":
        require(ipaddress.ip_address(host).is_loopback)
    return parsed


def flag(value):
    require(type(value) is bool)
    return value


def count(value):
    require(type(value) is int and 0 <= value < 2**64)
    return value


def measurement(value, optional=False):
    if optional and value is None:
        return None
    require(type(value) in (int, float) and 0 <= value < 2**64)
    return value


def plugins(data):
    enabled, rows = flag(data["enabled"]), data["rows"]
    require(count(data["capacity"]) == 512 and isinstance(rows, list) and len(rows) <= 4608)
    evictions = count(data["evictions"])
    require(enabled or (not rows and not evictions))
    result = dict(revision=count(data["revision"]), enabled=enabled, evictions=evictions,
                  configuredIds=0, sampledIds=0, removedWithPending=0, inFlight=0,
                  reportPending=0, reportFailed=0)
    for row in rows:
        config, sampled = flag(row["configured"]), flag(row["sampled"])
        result["configuredIds"] += config
        result["sampledIds"] += sampled
        for key in ("inFlight", "reportPending", "reportFailed"):
            result[key] += count(row[key])
            require(sampled or row[key] == 0)
        if not config and (row["inFlight"] or row["reportPending"]):
            result["removedWithPending"] += 1
    require(result["configuredIds"] <= 4096 and result["sampledIds"] <= 512)
    return result


def project(name, minutes, data):
    if name == PLUGINS:
        return plugins(data)
    result = dict(revision=count(data["revision"]), ready=flag(data["ready"]))
    traffic = ("requests", "errors", "bytesIn", "bytesOut")
    if name == TRAFFIC:
        series = data["series"]
        require(isinstance(series, list) and len(series) == 60)
        result["minutes"] = minutes
        for key in traffic:
            result[key] = sum(count(row[key]) for row in series[-minutes:])
    elif name == OVERVIEW:
        for key in (*traffic, "active", "uptimeSeconds"):
            result[key] = count(data[key])
        http_metric, connections = data["http"], data["connections"]
        samples = count(http_metric["samples"])
        p95 = measurement(http_metric["p95Ms"], optional=not samples)
        result.update(rps=measurement(data["rps"]), cpuPercent=measurement(data["cpuPercent"], optional=True),
                      rssBytes=count(data["rssBytes"]) or None,
                      connectionsActive=count(connections["active"]),
                      connectionsLimit=count(connections["limit"]), httpSamples=samples,
                      httpP95Ms=p95 if samples else None)
    elif name == LLM:
        result["observed"] = "llm" in data
        if "llm" in data:
            row = data["llm"]
            for key in ("requests", "errors", "activeStreams", "peakStreams", "completedStreams",
                        "cancelledStreams", "failedStreams", "inputTokens", "outputTokens",
                        "usageSamples", "usageUnknown", "firstContentSamples"):
                result[key] = count(row[key])
            coverage = measurement(row["usageCoverage"], optional=not result["requests"])
            require(coverage is None or coverage <= 1)
            first = measurement(row["firstContentP95Ms"], optional=not result["firstContentSamples"])
            result.update(usageCoverage=coverage, firstContentP95Ms=first)
    return result


def connection(address):
    # Explicit ports keep http.client from reparsing a colon in an IPv6 host.
    if address.scheme == "https":
        # LibreSSL can ignore SSL_CERT_FILE during default trust-store discovery.
        context = ssl.create_default_context(cafile=os.environ.get("SSL_CERT_FILE"))
        return http.client.HTTPSConnection(address.hostname, address.port or 443,
                                           timeout=TIMEOUT, context=context)
    return http.client.HTTPConnection(address.hostname, address.port or 80, timeout=TIMEOUT)


def snapshot(origin, name, minutes, key):
    # No redirects, proxy handlers, retries, stores or configurable request paths.
    try:
        client = connection(endpoint(origin))
    except (OSError, ValueError):
        return "unavailable"
    path = "/admin/v1/metrics/plugins" if name == PLUGINS else "/admin/v1/metrics"
    try:
        client.request("GET", path, headers={"Authorization": "Bearer " + key, "Accept": "application/json"})
        with client.getresponse() as reply:
            if reply.status != 200:
                return {401: "unauthorized", 403: "forbidden", 404: "incompatible_response"}.get(
                    reply.status, "unavailable")
            if reply.length is not None and reply.length > MAX_BODY:
                return "response_too_large"
            require(reply.headers.get_content_type() == "application/json")
            require(reply.getheader("Content-Encoding", "identity").lower() == "identity")
            body = reply.read(MAX_BODY + 1)
            if len(body) > MAX_BODY:
                return "response_too_large"
            require(not reply.length)
            return project(name, minutes, decode(body))
    except (socket.timeout, TimeoutError):
        return "timeout"
    except (OSError, http.client.HTTPException):
        return "unavailable"
    except (KeyError, ValueError, TypeError, RecursionError, OverflowError):
        return "incompatible_response"
    finally:
        client.close()


def tool_result(value):
    failed = isinstance(value, str)
    text = value if failed else encode(value)
    reply = {"isError": failed, "content": [{"type": "text", "text": text}]}
    if not failed:
        reply["structuredContent"] = value
    return reply


def response(ident, result):
    data = {"jsonrpc": "2.0", "id": ident}
    if type(result) is int:
        data["error"] = {"code": result, "message": ERRORS[result]}
    else:
        data["result"] = result
    sys.stdout.buffer.write(encode(data).encode("utf-8") + b"\n")
    sys.stdout.buffer.flush()


def valid_id(ident):
    return ((type(ident) is int and -(2**63) <= ident < 2**63) or
            (isinstance(ident, str) and len(ident.encode("utf-8", "replace")) <= 128 and
             not re.search(r"[\ud800-\udfff]", ident)))


class Server:
    def __init__(self, origin):
        self.origin, self.state = origin, "new"
        self.lock = threading.Lock()
        self.job = None

    def finish(self, proc, ident, deadline):
        # A whole-operation deadline covers DNS, TLS and trickling/chunked bodies.
        with proc:
            try:
                raw, _ = proc.communicate(timeout=max(0, deadline - time.monotonic()))
                value = decode(raw) if proc.returncode == 0 else "unavailable"
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.communicate()
                value = "timeout"
            except (OSError, ValueError):
                value = "unavailable"
        with self.lock:
            if self.job and self.job[0] is proc:
                self.job = None
                response(ident, tool_result(value))

    def cancel(self, ident):
        with self.lock:
            if not self.job or self.job[1] != ident:
                return
            proc, _, worker = self.job
            self.job = None
            proc.kill()
        worker.join()

    def call(self, ident, params):
        name, args = params.get("name"), params.get("arguments", {})
        if (params.keys() - {"name", "arguments"} or not isinstance(name, str) or
                name not in TOOLS or not isinstance(args, dict)):
            return -32602
        minutes = args.get("minutes", 5)
        allowed = {"minutes"} if name == TRAFFIC else set()
        if args.keys() - allowed or type(minutes) is not int or not 1 <= minutes <= 60:
            return tool_result("invalid_arguments")
        if self.job:
            return tool_result("busy")
        deadline = time.monotonic() + TIMEOUT
        try:
            # Explicitly exclude proxy settings, TLS key logging and unrelated credentials.
            allowed_env = ("GATEPINE_ACCESS_KEY", "SSL_CERT_FILE", "SSL_CERT_DIR", "SYSTEMROOT")
            proc = subprocess.Popen(
                [sys.executable, "-I", "-B", str(Path(__file__).resolve()), "--snapshot",
                 self.origin, name, str(minutes)], stdin=subprocess.DEVNULL,
                env={k: os.environ[k] for k in allowed_env if k in os.environ},
                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        except OSError:
            return tool_result("unavailable")
        worker = threading.Thread(target=self.finish, args=(proc, ident, deadline))
        self.job = proc, ident, worker
        worker.start()
        return None

    def request(self, ident, method, params):
        if not isinstance(params, dict) or not isinstance(params.pop("_meta", {}), dict):
            return -32602
        if method == "ping":
            return {} if not params else -32602
        if method == "initialize":
            if self.state != "new":
                return -32600
            info = params.get("clientInfo")
            if not (isinstance(params.get("protocolVersion"), str) and params["protocolVersion"]
                    and isinstance(params.get("capabilities"), dict) and isinstance(info, dict)
                    and all(isinstance(info.get(k), str) and info[k] for k in ("name", "version"))):
                return -32602
            self.state = "starting"
            return {"protocolVersion": VERSION, "capabilities": {"tools": {"listChanged": False}},
                    "serverInfo": {"name": "gatepine-readonly", "version": "0.1.0"}}
        if self.state != "ready":
            return -32002
        if method == "tools/list":
            return {"tools": catalog()} if not params else -32602
        if method == "tools/call":
            return self.call(ident, params)
        return -32601

    def message(self, obj):
        # We send no requests. Ignore unexpected replies instead of replying to an error.
        if (isinstance(obj, dict) and obj.get("jsonrpc") == "2.0" and "method" not in obj
                and "id" in obj and ("result" in obj or "error" in obj)):
            return
        if (not isinstance(obj, dict) or obj.get("jsonrpc") != "2.0"
                or not isinstance(obj.get("method"), str)):
            with self.lock:
                response(None, -32600)
            return
        params = obj.get("params", {})
        method = obj["method"]
        if "id" not in obj:
            if isinstance(params, dict):
                if method == "notifications/initialized" and self.state == "starting":
                    self.state = "ready"
                elif method == "notifications/cancelled" and valid_id(params.get("requestId")):
                    self.cancel(params["requestId"])
            return
        with self.lock:
            ident = obj["id"]
            if not valid_id(ident) or obj.keys() - {"id", "method", "jsonrpc", "params"}:
                response(None, -32600)
                return
            result = self.request(ident, method, params)
            if result is not None:
                response(ident, result)

    def serve(self, source):
        while raw := source.readline(MAX_LINE + 2):
            line = raw.removesuffix(b"\n").removesuffix(b"\r")
            if len(line) > MAX_LINE:
                while raw and not raw.endswith(b"\n"):
                    raw = source.readline(MAX_LINE + 2)
                with self.lock:
                    response(None, -32600)
                continue
            try:
                obj = decode(line)
            except (ValueError, RecursionError, OverflowError):
                with self.lock:
                    response(None, -32700)
                continue
            self.message(obj)
        # EOF lets the one outstanding operation complete within its deadline.
        job = self.job
        if job:
            job[2].join()


def main(args):
    key = os.environ.get("GATEPINE_ACCESS_KEY", "")
    try:
        require(re.fullmatch("gp_t_[a-f0-9]{64}", key))
        if len(args) == 4 and args[0] == "--snapshot":
            origin, name, minutes = args[1:]
            require(name in TOOLS and minutes.isdigit() and 1 <= int(minutes) <= 60)
            value = snapshot(origin, name, int(minutes), key)
            sys.stdout.buffer.write(encode(value).encode("utf-8"))
            return 0
        require(not args or (len(args) == 2 and args[0] == "--admin"))
        origin = args[1] if args else ORIGIN
        endpoint(origin)
    except (ValueError, UnicodeError):
        print("Expected a management origin (--admin) and GATEPINE_ACCESS_KEY.", file=sys.stderr)
        return 2
    try:
        Server(origin).serve(sys.stdin.buffer)
    except (BrokenPipeError, KeyboardInterrupt):
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
