#!/usr/bin/env python3
"""Offline PEM check and opt-in Certbot → GatePine certificate deployment."""
import argparse
from contextlib import ExitStack, contextmanager
import copy
from datetime import datetime, timezone
import errno
import http.client
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import signal
import socket
import stat
import ssl
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request


class Problem(Exception):
    """Only explicitly sanitized messages from this class reach stderr."""


class Attempt:
    """Only controlled enum values and numeric revisions enter a status file."""

    def __init__(self):
        self.stage = "access"
        self.status = "checking"
        self.revision = None
        self.warning = False


def utc_stamp(epoch):
    return datetime.fromtimestamp(epoch, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def previous_checks(directory, name, identifier):
    try:
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
    except FileNotFoundError:
        return {}
    with os.fdopen(fd, "rb") as stream:
        meta = os.fstat(fd)
        if (not stat.S_ISREG(meta.st_mode) or meta.st_uid != os.geteuid()
                or meta.st_mode & 0o022 or meta.st_nlink != 1 or not 0 < meta.st_size <= 1024):
            raise Problem("旧续期报告文件或权限无效，已停止本轮")
        raw = stream.read(1025)
    try:
        old = json.loads(raw)
        dates = {"attemptedAt", "lastSuccessAt", "lastVerifiedAt", "nextCheckAt"}
        fields = dates | {"version", "id", "status", "warning", "revision", "errorCode"}
        if (len(raw) != meta.st_size or not isinstance(old, dict)
                or set(old) - fields or "attemptedAt" not in old or type(old.get("warning")) is not bool
                or type(old.get("version")) is not int or old["version"] != 1
                or old.get("id") != identifier or old.get("status") not in
                ("checking", "not_due", "unchanged", "deployed", "failed")):
            raise ValueError
        if "revision" in old and (type(old["revision"]) is not int or not 0 <= old["revision"] < 2**64):
            raise ValueError
        if ((old["status"] == "failed") != ("errorCode" in old)
                or "errorCode" in old and old["errorCode"] not in (
                    "access", "metadata", "issue", "inspect", "import", "preview", "publish",
                    "tls_rollback", "rollback_unconfirmed")):
            raise ValueError
        # Never copy arbitrary fields or text from an existing file.
        for key in dates.intersection(old):
            stamp = old[key]
            if not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z", stamp):
                raise ValueError
            datetime.fromisoformat(stamp[:-1] + "+00:00")
        return {key: old[key] for key in ("lastSuccessAt", "lastVerifiedAt") if key in old}
    except (TypeError, ValueError, RecursionError):
        raise Problem("旧续期报告格式或证书 ID 无效，已停止本轮") from None


def write_status(directory, name, row):
    data = (json.dumps(row, separators=(",", ":")) + "\n").encode("ascii")
    if len(data) > 1024:
        raise Problem("续期报告超过大小上限")
    temporary = "." + secrets.token_hex(16) + ".tmp"
    fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=directory)
    try:
        with os.fdopen(fd, "wb") as out:
            out.write(data)
            out.flush()
            os.fchmod(fd, 0o640)
            os.fsync(fd)
        os.replace(temporary, name, src_dir_fd=directory, dst_dir_fd=directory)
    finally:
        try:
            os.unlink(temporary, dir_fd=directory)
        except FileNotFoundError:
            pass
    try:
        os.fsync(directory)
    except OSError as exc:
        if exc.errno not in (errno.EINVAL, errno.ENOTSUP):
            raise


@contextmanager
def reporting(args):
    attempt = Attempt()
    if args.status_dir is None:
        yield attempt
        return
    import fcntl
    with ExitStack() as stack:
        name = args.id + ".json"
        try:
            directory = os.open(args.status_dir, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
            stack.callback(os.close, directory)
            meta = os.fstat(directory)
            if meta.st_uid != os.geteuid() or meta.st_mode & 0o022:
                raise Problem("续期报告目录必须归运行账户所有且仅允许属主写入")
            lock = os.open("." + args.id + ".lock", os.O_WRONLY | os.O_CREAT | os.O_NOFOLLOW
                           | os.O_NONBLOCK, 0o600, dir_fd=directory)
            stack.callback(os.close, lock)
            meta = os.fstat(lock)
            if (not stat.S_ISREG(meta.st_mode) or meta.st_uid != os.geteuid()
                    or meta.st_nlink != 1 or meta.st_mode & 0o077):
                raise Problem("续期报告锁文件或权限无效")
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise Problem("同一证书的续期检查正在进行，本轮跳过") from None
            row = previous_checks(directory, name, args.id)
            row.update(version=1, id=args.id, attemptedAt=utc_stamp(time.time()),
                       status="checking", warning=False)
            write_status(directory, name, row)
        except OSError:
            raise Problem("无法初始化续期报告，检查目录和权限，未开始本轮") from None
        try:
            yield attempt
        except BaseException:
            row.update(status="failed", errorCode=attempt.stage)
            raise
        else:
            now = utc_stamp(time.time())
            row.update(status=attempt.status, warning=attempt.warning, lastSuccessAt=now)
            if attempt.status in ("deployed", "unchanged"):
                row["lastVerifiedAt"] = now
        finally:
            if type(attempt.revision) is int and 0 <= attempt.revision < 2**64:
                row["revision"] = attempt.revision
            if args.watch:
                row["nextCheckAt"] = utc_stamp(time.time() + args.interval_hours * 3600)
            try:
                write_status(directory, name, row)
            except OSError:
                raise Problem("无法写入续期结果，请先核对发布历史及入口证书") from None


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def trust(cafile):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.load_default_certs()
    if cafile:
        ctx.load_verify_locations(cafile)
    return ctx


class Management:
    def __init__(self, address, token, ca):
        url = urllib.parse.urlsplit(address)
        if (not url.hostname or url.username is not None or url.password is not None
                or url.query or url.fragment or url.path not in ("", "/")
                or url.scheme not in ("http", "https")):
            raise Problem("管理地址必须是无路径、无凭据的 HTTP(S) 地址")
        if url.scheme == "http":
            try:
                local = ipaddress.ip_address(url.hostname).is_loopback
            except ValueError:
                local = False
            if not local:
                raise Problem("远程管理地址必须使用 HTTPS，本地 HTTP 请填写回环 IP")
        if not token or any(ch.isspace() for ch in token):
            raise Problem("请提供有效的管理令牌文件或 GATEPINE_TOKEN")
        self.base = address.rstrip("/") + "/admin/v1"
        self.headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json"}
        self.opener = urllib.request.build_opener(
            urllib.request.ProxyHandler({}), NoRedirect(),
            urllib.request.HTTPSHandler(context=trust(ca)))

    def __call__(self, path, data=None):
        body = None if data is None else json.dumps(data).encode()
        req = urllib.request.Request(self.base + path, body, self.headers)
        try:
            with self.opener.open(req, timeout=15) as res:
                return json.load(res)
        except urllib.error.HTTPError as exc:
            exc.close()
            raise Problem(f"管理 API {path} 返回 HTTP {exc.code}") from None
        except (http.client.HTTPException, OSError, ValueError):
            raise Problem(f"管理 API {path} 响应不确定，请核对发布历史") from None


CERTBOT_CONFIG = "/etc/letsencrypt"


def acme_directory(value):
    # Validate the original spelling: URL parsers can silently drop whitespace,
    # empty fragments and path components, or normalize an ambiguous address.
    if len(value) > 1024:
        return False
    match = re.fullmatch(
        r"https://(?:\[([0-9A-Fa-f:.]+)\]|([A-Za-z0-9.-]+))"
        r"(?::([0-9]{1,5}))?(/[A-Za-z0-9._~/-]+)", value)
    if not match:
        return False
    ipv6, host, port, path = match.groups()
    if (port and not 1 <= int(port) <= 65535) or "//" in path or any(
            part in (".", "..") for part in path.split("/")):
        return False
    try:
        if ipv6:
            ipaddress.IPv6Address(ipv6)
            return True
        if re.fullmatch(r"[0-9.]+", host):
            return str(ipaddress.IPv4Address(host)) == host
    except ValueError:
        return False
    return len(host) <= 253 and all(
        re.fullmatch(r"[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?", part)
        for part in host.split("."))


def acme_path(value):
    return (len(value) <= 512 and not value.endswith(" ")
            and re.fullmatch(r"/[A-Za-z0-9_./ -]+", value) is not None
            and all(part.strip() and part not in (".", "..") for part in value[1:].split("/")))


def acme_server(args):
    if args.acme_directory is None:
        if args.acme_ca_file is not None:
            raise Problem("--acme-ca-file 需要同时指定 --acme-directory")
        return []
    if args.source not in ("webroot", "dns"):
        raise Problem("自定义 ACME 目录仅适用于 webroot 或 dns 签发")
    if not acme_directory(args.acme_directory):
        raise Problem("--acme-directory 须为带目录路径的 HTTPS 地址，不能带凭据、查询或片段")
    if not acme_path(args.config_dir) or args.config_dir == CERTBOT_CONFIG:
        raise Problem("自定义 ACME 目录需要单独指定 --config-dir 绝对路径，不能使用默认目录")
    if args.acme_ca_file is not None and not acme_path(args.acme_ca_file):
        raise Problem("--acme-ca-file 须为受信 PEM 文件的绝对路径")
    return ["--server", args.acme_directory]


def check_acme_files(args):
    # Only reached for an explicit --apply. Recheck both paths on every tick.
    try:
        config = Path(args.config_dir).resolve()
        if config == Path(CERTBOT_CONFIG).resolve() or (config.exists() and not config.is_dir()):
            raise Problem("自定义 ACME 签发需独立的非默认 Certbot 配置目录")
    except (OSError, RuntimeError, ValueError):
        raise Problem("无法核对自定义 ACME 签发配置目录") from None
    if args.acme_ca_file is not None:
        try:
            if not Path(args.acme_ca_file).is_file():
                raise OSError
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
            context.load_verify_locations(cafile=args.acme_ca_file)
        except (OSError, ValueError):
            raise Problem("ACME CA 文件不可读或缺少可解析的 PEM 证书，已停止本轮") from None


def certbot_command(args):
    server = acme_server(args)
    if not (args.domain and args.email and args.agree_tos):
        raise Problem("Certbot 模式需明确提供域名、邮箱及 --agree-tos")
    argv = ["certbot", "certonly", "--non-interactive", "--keep-until-expiring",
            "--cert-name", args.id, "--config-dir", str(Path(args.config_dir)),
            "--agree-tos", "--email", args.email, *server]
    for flag, path in [("--work-dir", args.work_dir), ("--logs-dir", args.logs_dir)]:
        if path:
            argv.extend([flag, str(path)])
    for name in args.domain:
        if not re.fullmatch(r"(?:\*\.)?[a-zA-Z0-9][a-zA-Z0-9.-]*", name):
            raise Problem("域名格式无效，国际域名请用 ASCII 表示")
        argv.extend(["-d", name])
    if args.source == "webroot":
        if not args.webroot or any("*" in name for name in args.domain):
            raise Problem("HTTP-01 需指定 --webroot 且不能签发通配符")
        argv.extend(["--webroot", "-w", str(args.webroot)])
    else:
        plugin = args.dns_plugin or ""
        if not re.fullmatch(r"dns-[a-z][a-z0-9-]*", plugin) or not args.dns_credentials:
            raise Problem("DNS-01 需指定 DNS 插件及独立的凭据文件")
        argv.extend(["--" + plugin, "--" + plugin + "-credentials", str(args.dns_credentials)])
    return argv


def private_file(path):
    if not path.is_file() or (os.name == "posix" and path.stat().st_mode & 0o077):
        raise Problem("令牌或 DNS 凭据文件必须仅当前账户可读写")
    return path


def access_key(path):
    # Re-open on every tick so an atomic token-file replacement takes effect
    # without restarting. Check permissions on the opened file itself.
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    with os.fdopen(os.open(path, flags), "rb") as stream:
        meta = os.fstat(stream.fileno())
        if (not stat.S_ISREG(meta.st_mode) or not 0 < meta.st_size <= 4096
                or (os.name == "posix" and meta.st_mode & 0o077)):
            raise Problem("访问密钥应保存在仅属主可读的普通文件中")
        raw = stream.read(4097)
        if len(raw) != meta.st_size:
            raise Problem("访问密钥文件在读取期间被改动")
        return raw.decode("ascii").strip()


def issue(args):
    if args.dns_credentials:
        private_file(args.dns_credentials)
    env = {k: v for k, v in os.environ.items() if not k.startswith("GATEPINE_")}
    if args.acme_ca_file is not None:
        env["REQUESTS_CA_BUNDLE"] = args.acme_ca_file
    try:
        subprocess.run(certbot_command(args), check=True, timeout=600, env=env,
                       stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except (OSError, subprocess.SubprocessError):
        raise Problem("Certbot 未完成，检查其本地日志。未提交 GatePine 配置") from None


def inspect(directory, sni, ca, required_names=()):
    """Validate chain, SAN and key pair offline using a pair of memory BIOs."""
    cert_path, key_path = directory / "fullchain.pem", directory / "privkey.pem"
    for path, limit in ((cert_path, 1024 * 1024), (key_path, 64 * 1024)):
        if not path.is_file() or not 0 < path.stat().st_size <= limit:
            raise Problem("证书链或私钥文件缺失、类型错误或超出网关限额")
    pem = cert_path.read_text(encoding="ascii")
    key = key_path.read_text(encoding="ascii")
    server = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    server.load_cert_chain(cert_path, key_path, password=lambda: "")
    ci, co, si, so = (ssl.MemoryBIO() for _ in range(4))
    client = trust(ca).wrap_bio(ci, co, server_hostname=sni)
    origin = server.wrap_bio(si, so, server_side=True)
    for _ in range(16):
        try:
            client.do_handshake()
            break
        except ssl.SSLWantReadError:
            si.write(co.read())
        try:
            origin.do_handshake()
        except ssl.SSLWantReadError:
            pass
        ci.write(so.read())
    else:
        raise Problem("本地证书链握手未完成")
    der = client.getpeercert(binary_form=True)
    leaf = pem.split("-----END CERTIFICATE-----", 1)[0] + "-----END CERTIFICATE-----"
    if der != ssl.PEM_cert_to_DER_cert(leaf):
        raise Problem("读取期间证书文件发生变化，请重试")
    peer = client.getpeercert()
    names = {v.lower() for kind, v in peer.get("subjectAltName", ()) if kind in ("DNS", "IP Address")}
    if not set(required_names).issubset(names):
        raise Problem("候选证书未覆盖全部在用域名，停止自动轮换")
    # The gateway reports the earliest expiry across the supplied chain.
    # Decode intermediates separately without adding trust to the verifier.
    parsed = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    parsed.load_verify_locations(cadata=pem)
    expiry = min(ssl.cert_time_to_seconds(cert["notAfter"])
                 for cert in [peer, *parsed.get_ca_certs()])
    return pem, key, der, expiry


def probe(args):
    with socket.create_connection((args.connect, args.port), timeout=5) as sock:
        with trust(args.ca_file).wrap_socket(sock, server_hostname=args.sni) as tls:
            return tls.getpeercert(binary_form=True)


def current_cert(args):
    try:
        return probe(args)
    except OSError:
        # Expired certificates must still be replaceable. A post-publish
        # connection check with full peer validation remains mandatory.
        return None


def binding(args, config):
    listeners = config["listeners"]
    if args.create_bind is not None or args.create_port is not None:
        if not args.listener or not args.create_bind or not 0 < (args.create_port or 0) <= 65535:
            raise Problem("创建监听器需同时传入 --listener、--create-bind 和 --create-port")
        addr = str(ipaddress.ip_address(args.create_bind))
        existing = next((l for l in listeners if l["id"] == args.listener), None)
        if existing:
            if existing["bind"] != addr or existing["port"] != args.create_port:
                raise Problem("同名监听器地址或端口不匹配")
        else:
            if not args.allow_warnings:
                raise Problem("首次创建监听器需确认端口映射并指定 --allow-warnings")
            listeners.append({"id": args.listener, "bind": addr, "port": args.create_port,
                              "protocol": "https", "certificateIds": [], "maxConnections": 0})
    https = [l for l in listeners if l["protocol"] == "https"]
    if args.listener:
        https = [l for l in https if l["id"] == args.listener]
    bound = any(args.id in l["certificateIds"] for l in https)
    if not https or (not bound and not args.listener):
        raise Problem("证书未绑定到 HTTPS，请显式指定已有的 --listener")
    if not bound:
        https[0]["certificateIds"].append(args.id)
    return bound


def deploy(args, api, state, material, previous_expiry=None, attempt=None):
    attempt = attempt or Attempt()
    pem, key, der, expiry = material
    base = state["revision"]
    config = copy.deepcopy(state["config"])
    current = next((c for c in config["certificates"] if c["id"] == args.id), None)
    attempt.stage = "metadata"
    bound = binding(args, config)
    if bound and current and current_cert(args) == der:
        attempt.status, attempt.revision = "unchanged", base
        print("入口已经在使用该证书，跳过发布")
        return
    if previous_expiry is not None:
        attempt.stage = "inspect"
        if expiry <= previous_expiry:
            raise Problem("候选证书未延长有效期，保留当前版本")
    elif current:
        infos = api("/certificates")
        old = next((c for c in infos if c["id"] == args.id), None)
        if old and old.get("revision", base) != base:
            raise Problem("检查证书期间配置版本发生变化，请重新检查")
        days = int((expiry - time.time()) // 86400)
        attempt.stage = "inspect"
        if old and old["daysLeft"] > days:
            raise Problem("候选证书比在用证书更早到期，停止替换")
    attempt.stage = "import"
    ref = api("/certificates/import", {"id": args.id, "certPem": pem, "keyPem": key})
    if set(ref) != {"id", "certFile", "keyFile"} or ref["id"] != args.id:
        raise Problem("证书导入响应不符合预期")
    if current:
        config["certificates"][config["certificates"].index(current)] = ref
    else:
        config["certificates"].append(ref)
    proposal = {"baseRevision": base, "config": config, "reason": "证书轮换 " + args.id}
    attempt.stage = "preview"
    preview = api("/preview", proposal)
    if preview["warnings"] and not args.allow_warnings:
        raise Problem("预览存在警告，需人工核对后再授权发布")
    attempt.stage = "publish"
    try:
        published = api("/publish", proposal)
    except Problem:
        # The response might have been lost after commit. Never adopt another
        # writer's revision or publish twice.
        published = api("/config")
        if published["revision"] != base + 1 or published["config"] != config:
            raise
    rev = published["revision"]
    attempt.stage = "rollback_unconfirmed"
    for delay in (0, 1, 2):
        time.sleep(delay)
        if current_cert(args) == der:
            attempt.status, attempt.revision = "deployed", rev
            print(f"版本 {rev} 已通过 TLS 验证")
            return
    try:
        restored = api("/rollback", {"baseRevision": rev, "revision": base,
                                     "reason": "证书轮换验证失败 " + args.id})
    except Problem:
        raise Problem(f"版本 {rev} TLS 核验未通过，回滚未确认。请立即核对当前版本及版本 {base}") from None
    attempt.revision = restored["revision"]
    attempt.stage = "tls_rollback"
    raise Problem(f"TLS 核验未通过，已以版本 {restored['revision']} 恢复版本 {base} 的配置")


def parser():
    p = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    p.add_argument("--id", required=True, help="GatePine 证书 ID 与 Certbot 证书名称")
    p.add_argument("--sni", required=True, help="实际握手域名，不填通配符")
    p.add_argument("--listener", help="首次绑定使用已存在的 HTTPS 监听器 ID")
    p.add_argument("--create-bind", help="显式允许新建监听器，指定绑定 IP")
    p.add_argument("--create-port", type=int, help="新监听器在进程内使用的端口")
    p.add_argument("--source", choices=("pem", "webroot", "dns"), default="pem")
    p.add_argument("--pem-dir", type=Path)
    # Check paths before pathlib coalesces repeated slashes and dot segments.
    p.add_argument("--config-dir", default=CERTBOT_CONFIG, help="Certbot 配置目录，自定义 ACME 时指定独立绝对路径")
    p.add_argument("--acme-directory", help="受信 ACME 服务的完整 HTTPS 目录地址，仅适用于 webroot 或 dns")
    p.add_argument("--acme-ca-file", help="仅传给 Certbot 的 ACME 服务 CA 文件，需同时指定 --acme-directory")
    p.add_argument("--work-dir", type=Path, help="Certbot 工作目录")
    p.add_argument("--logs-dir", type=Path, help="Certbot 日志目录")
    p.add_argument("--domain", action="append", help="所有签发域名，重复传入")
    p.add_argument("--email")
    p.add_argument("--agree-tos", action="store_true")
    p.add_argument("--webroot", type=Path)
    p.add_argument("--dns-plugin")
    p.add_argument("--dns-credentials", type=Path)
    p.add_argument("--connect", default="127.0.0.1")
    p.add_argument("--port", type=int, default=443)
    p.add_argument("--ca-file", type=Path, help="额外信任的入口 CA")
    p.add_argument("--admin", default="http://127.0.0.1:9080")
    p.add_argument("--admin-ca", type=Path)
    p.add_argument("--token-file", type=Path)
    p.add_argument("--status-dir", type=Path, help="可选的续期报告目录，须为本机绝对路径且带 --apply")
    p.add_argument("--watch", action="store_true", help="持续轮换已绑定证书，须同时给出 --apply 和 --token-file")
    p.add_argument("--interval-hours", type=int, default=12, help="持续检查间隔 1 至 24 小时，默认 12")
    p.add_argument("--renew-before-days", type=int, help="仅在剩余指定天数以内轮换已绑定证书，1 至 90 天，持续模式默认 30")
    p.add_argument("--warn-days", type=int, default=14)
    p.add_argument("--allow-warnings", action="store_true")
    p.add_argument("--apply", action="store_true", help="允许联网、执行 Certbot 并发布")
    return p


def settings(args):
    if args.status_dir is not None and (
            not args.apply or os.name != "posix" or not args.status_dir.is_absolute()
            or not args.status_dir.name or ".." in args.status_dir.parts):
        raise Problem("续期报告要求 --apply 和已有的 POSIX 绝对路径目录")
    if args.watch:
        if not args.apply or not args.token_file:
            raise Problem("持续模式必须指定 --apply 和 --token-file")
        if args.renew_before_days is None:
            args.renew_before_days = 30
    if not 1 <= args.interval_hours <= 24:
        raise Problem("检查间隔必须在 1 到 24 小时之间")
    if args.renew_before_days is not None:
        if not 1 <= args.renew_before_days <= 90:
            raise Problem("到期门槛必须在 1 到 90 天之间")
        if args.create_bind is not None or args.create_port is not None or args.allow_warnings:
            raise Problem("到期自动检查仅支持已绑定证书，禁止创建监听器或忽略警告")
    if (not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}", args.id)
            or not 0 < args.port <= 65535 or not 0 <= args.warn_days <= 365
            or not args.sni or "*" in args.sni
            or (args.listener and not re.fullmatch(r"[A-Za-z0-9_.-]{1,64}", args.listener))):
        raise Problem("请检查证书 ID、端口、预警天数和 SNI")
    if args.source == "pem":
        acme_server(args)
        if not args.pem_dir:
            raise Problem("PEM 模式需提供 --pem-dir")
        directory = args.pem_dir
    else:
        if args.pem_dir:
            raise Problem("Certbot 模式从配置目录读取证书，请勿传入 --pem-dir")
        certbot_command(args)
        directory = Path(args.config_dir) / "live" / args.id
    return directory


def renewal_window(args, api, state, bound):
    if not bound or not any(c["id"] == args.id for c in state["config"]["certificates"]):
        raise Problem("自动轮换要求已绑定的同 ID 证书，请先完成首次部署")
    cert = next((c for c in api("/certificates") if c["id"] == args.id), None)
    if not cert or not cert.get("expiresAt") or not cert.get("names"):
        raise Problem("无法确认当前证书和有效期，不自动签发")
    if cert.get("revision", state["revision"]) != state["revision"]:
        raise Problem("检查证书期间配置版本发生变化，请重新检查")
    names = {name.lower() for name in cert["names"]}
    host = args.sni.rstrip(".").lower()
    if host not in names and ("." not in host or "*." + host.split(".", 1)[1] not in names):
        raise Problem("证书绑定与指定的 SNI 不一致")
    if args.source != "pem" and names != {name.lower() for name in args.domain}:
        raise Problem("签发域名与证书域名集合不一致，请先人工核对")
    expiry = datetime.fromisoformat(cert["expiresAt"].replace("Z", "+00:00"))
    if expiry.tzinfo is None:
        raise Problem("证书时间缺少时区")
    return expiry.timestamp(), names


def warning(days, threshold):
    if days < threshold:
        print("证书进入到期预警窗口", file=sys.stderr)
        return 2
    return 0


def run(args):
    directory = settings(args)
    with reporting(args) as attempt:
        result = check(args, directory, attempt)
        attempt.warning = result == 2
        return result


def check(args, directory, attempt):
    if args.acme_directory is not None:
        if not args.apply:
            print("自定义 ACME 参数检查完成，未读取文件、联网或发布")
            return 0
        attempt.stage = "issue"
        check_acme_files(args)
        attempt.stage = "access"
    if not args.apply and args.source != "pem" and not directory.exists():
        print("离线检查完成，尚无本地证书。未调用 Certbot 或管理 API")
        return 0
    previous_expiry, names = None, ()
    if args.apply:
        token = (access_key(args.token_file)
                 if args.token_file else os.environ.get("GATEPINE_TOKEN"))
        api = Management(args.admin, token, args.admin_ca)
        if api("/me").get("role") != "admin":
            raise Problem("证书轮换需要管理员权限")
        attempt.stage = "metadata"
        state = api("/config")
        bound = binding(args, copy.deepcopy(state["config"]))
        if args.renew_before_days is not None:
            previous_expiry, names = renewal_window(args, api, state, bound)
            left = previous_expiry - time.time()
            if left > args.renew_before_days * 86400:
                days = int(left // 86400)
                attempt.status, attempt.revision = "not_due", state["revision"]
                print(f"在用证书剩余 {days} 个整日，未到续期窗口")
                return warning(days, args.warn_days)
        if args.source != "pem":
            attempt.stage = "issue"
            issue(args)
    attempt.stage = "inspect"
    material = inspect(directory, args.sni, args.ca_file, names)
    days = int((material[3] - time.time()) // 86400)
    print(f"候选证书链和域名验证通过，剩余 {days} 个整日")
    if args.apply:
        deploy(args, api, state, material, previous_expiry, attempt)
    else:
        print("离线检查完成，未执行签发、联网或发布")
    return warning(days, args.warn_days)


def cycle(args):
    try:
        return run(args)
    except Problem as exc:
        print(str(exc), file=sys.stderr)
    except (OSError, ValueError, KeyError, TypeError, OverflowError, AttributeError):
        print("检查证书、文件权限、CA、域名和管理 API 的返回格式", file=sys.stderr)
    return 1


def watch(args, stop):
    # One cycle at a time. Wait the full interval even after failure. A stop
    # request interrupts idle waits but never cancels a publish or rollback.
    settings(args)
    while not stop.is_set():
        timestamp = datetime.now(timezone.utc).isoformat(timespec="seconds")
        print(f"{timestamp} 检查证书 {args.id}", flush=True)
        code = cycle(args)
        status = {0: "完成", 1: "失败", 2: "到期预警"}[code]
        print(f"检查{status}，{args.interval_hours} 小时后重试" if code
              else f"检查完成，{args.interval_hours} 小时后再次检查", flush=True)
        if stop.wait(args.interval_hours * 3600):
            break
    return 0


def main():
    args = parser().parse_args()
    if not args.watch:
        return cycle(args)
    stop = threading.Event()
    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, lambda *_: stop.set())
    try:
        return watch(args, stop)
    except (Problem, ValueError) as exc:
        print(str(exc) if isinstance(exc, Problem) else "参数无效", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
