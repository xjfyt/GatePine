#!/usr/bin/env python3
"""Explicitly approve and watch Docker endpoint changes on one GatePine instance."""
import argparse
from contextlib import contextmanager
import errno
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import signal
import stat
import sys
import threading
import urllib.error
import urllib.request

if __package__:
    from . import discover as d
else:
    import discover as d


STATE = "watch.json"
FORMAT = 1
CURRENT = object()
INVALID = (OSError, ValueError, TypeError, KeyError, AttributeError, OverflowError, RecursionError)


def digest(value):
    encoded = json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(encoded.encode("ascii")).hexdigest()


def scope(args):
    return digest([FORMAT, args.admin, str(args.state_dir.absolute()), str(args.token_file.absolute()),
                   str(args.admin_ca.absolute()) if args.admin_ca else None,
                   args.network, str(args.docker_socket), args.listener,
                   sorted(args.sync), sorted(args.allow_subnet), args.interval])


class Admin(d.Management):
    """Use the existing connection policy with an explicit limit on each response."""

    def __call__(self, path, data=None):
        body = None if data is None else json.dumps(data, allow_nan=False).encode()
        req = urllib.request.Request(self.base + path, body, self.headers)
        try:
            with self.opener.open(req, timeout=15) as res:
                raw = res.read(d.MAX_BYTES + 1)
                d.require(len(raw) <= d.MAX_BYTES, "管理响应超过 8 MiB，已停止")
                return json.loads(raw, object_pairs_hook=d.unique_object)
        except urllib.error.HTTPError as exc:
            exc.close()
            raise d.Problem(f"管理 API 返回 HTTP {exc.code}") from None
        except (http.client.HTTPException, OSError, ValueError):
            raise d.Problem("管理响应不确定，已停止") from None


@contextmanager
def locked(path):
    import fcntl
    folder = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        try:
            fcntl.flock(folder, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise d.Problem("本目录已在使用，未启动第二个同步进程") from None
        yield folder
    finally:
        os.close(folder)


def check_state(path, folder, expected=CURRENT):
    meta = os.fstat(folder)
    d.require(os.path.samestat(meta, path.lstat()) and meta.st_uid == os.geteuid()
              and not meta.st_mode & 0o077, "状态目录已替换或权限不符，需要属主专用目录")
    try:
        fd = os.open(STATE, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=folder)
    except FileNotFoundError:
        d.require(expected is None, "同步状态缺失，核对发布历史后重新批准")
        return
    with os.fdopen(fd, "rb") as source:
        meta = os.fstat(fd)
        d.require(stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1 and meta.st_uid == os.geteuid()
                  and not meta.st_mode & 0o077 and 0 < meta.st_size <= 1024, "状态文件或权限无效")
        raw = source.read(1025)
        d.require(len(raw) == meta.st_size, "读取时状态文件发生变化")
    record = json.loads(raw, object_pairs_hook=d.unique_object)
    checksum = record.pop("checksum")
    fields = {"format", "scope", "revision", "configHash"}
    d.require(set(record) in (fields, fields | {"operationId", "nextHash"})
              and type(record["revision"]) is int and checksum == digest(record),
              "状态校验失败，核对发布历史后重新批准")
    if expected is not CURRENT:
        d.require(record == expected, "状态已存在或发生变化，禁止覆盖")
    return record


def replace_state(path, folder, previous, record):
    # The lock is on the directory, so swapping the journal keeps the lock intact.
    name = "." + secrets.token_hex(16) + ".tmp"
    raw = json.dumps(dict(record, checksum=digest(record))).encode("ascii")
    d.require(len(raw) <= 1024, "同步状态超过容量")
    fd = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=folder)
    try:
        with os.fdopen(fd, "wb") as output:
            output.write(raw)
            output.flush()
            os.fsync(fd)
        check_state(path, folder, previous)
        os.replace(name, STATE, src_dir_fd=folder, dst_dir_fd=folder)
    finally:
        try:
            os.unlink(name, dir_fd=folder)
        except FileNotFoundError:
            pass
    try:
        os.fsync(folder)
    except OSError as exc:
        if exc.errno not in (errno.EINVAL, errno.ENOTSUP):
            raise


def snapshot(api, fingerprint):
    state = api("/config")
    d.require(state["ready"] is True and type(state["revision"]) is int
              and 0 < state["revision"] < 2**64 and isinstance(state["config"], dict),
              "需要已就绪且已有配置的实例")
    return {"format": FORMAT, "scope": fingerprint, "revision": state["revision"],
            "configHash": digest(state["config"])}, state["config"]


def report(status, revision, **extra):
    print(json.dumps(dict(status=status, revision=revision, **extra)), flush=True)


def next_state(record, config_hash):
    return dict(record, revision=record["revision"] + 1, configHash=config_hash)


def recover(api, folder, path, record):
    ident = record["operationId"]
    d.require(re.fullmatch("[0-9a-f]{32}", ident), "操作标识不完整，已停止")
    print(f"核对未决操作 operationId={ident}", file=sys.stderr, flush=True)
    receipt = api("/operations/" + ident)
    revision = record["revision"] + 1
    d.require(receipt["status"] == "applied" and type(receipt["revision"]) is int
              and receipt["revision"] == revision and type(receipt["currentRevision"]) is int
              and receipt["currentRevision"] == revision, "操作未确认为当前版本，须人工核对，禁止重发")
    current, _ = snapshot(api, record["scope"])
    d.require(current["revision"] == revision and current["configHash"] == record["nextHash"],
              "未决操作与当前配置不符，已停止")
    replace_state(path, folder, record, current)
    report("recovered", revision)
    return current


def inspect(args, config, rules, nets):
    rows = d.docker_rows(args.network, args.docker_socket)
    return d.plan(config, rows, args.network, args.listener, rules, nets)


def approve(args, folder, rules, nets, fingerprint):
    check_state(args.state_dir, folder, None)
    api = Admin(args.admin, d.access_key(args.token_file), args.admin_ca)
    record, config = snapshot(api, fingerprint)
    planned, changes = inspect(args, config, rules, nets)
    d.require(not changes and planned == config, "容器与现有节点不一致，请先用一次性命令核对")
    d.preview_candidate(api, {"baseRevision": record["revision"], "config": planned}, changes, True)
    approval = digest(record)
    if args.approve is None:
        report("review", record["revision"], groups=len(rules), approvalId=approval)
    else:
        d.require(secrets.compare_digest(approval, args.approve), "范围或基线已变化，请重新核对")
        replace_state(args.state_dir, folder, None, record)
        report("approved", record["revision"], groups=len(rules))


def tick(args, folder, rules, nets, record, pending, stopped):
    path = args.state_dir
    check_state(path, folder, record)
    api = Admin(args.admin, d.access_key(args.token_file), args.admin_ca)
    current, config = snapshot(api, record["scope"])
    d.require(current == record, "实例版本或配置已变化，停止同步，请人工核对后重新批准")
    try:
        planned, changes = inspect(args, config, rules, nets)
    except d.Problem as exc:
        print(f"本轮保留原配置。{exc}", file=sys.stderr, flush=True)
        return current, None, "unavailable"
    except INVALID:
        print("容器数据无效，本轮保留原配置", file=sys.stderr, flush=True)
        return current, None, "unavailable"
    if not changes:
        return current, None, "unchanged"
    desired = digest(planned)
    if pending != desired or stopped.is_set():
        return current, desired, "waiting"
    candidate = {"baseRevision": current["revision"], "config": planned}
    d.preview_candidate(api, candidate, changes, True)
    if stopped.is_set():
        return current, None, "stopped"
    # After this point, interruption must never lead to an automatic replay.
    op = secrets.token_hex(16)
    journal = dict(current, operationId=op, nextHash=desired)
    replace_state(path, folder, current, journal)
    if stopped.is_set():
        # The caller stopped during fsync, before any publication was attempted.
        replace_state(path, folder, journal, current)
        return current, None, "stopped"
    d.publish(api, candidate, operation_id=op)
    updated = next_state(current, desired)
    replace_state(path, folder, journal, updated)
    return updated, None, "published"


def watch(args, folder, rules, nets, fingerprint, stopped):
    record = check_state(args.state_dir, folder)
    d.require(record["format"] == FORMAT and record["scope"] == fingerprint,
              "同步范围或格式不符，请核对参数及原批准记录")
    if "operationId" in record:
        api = Admin(args.admin, d.access_key(args.token_file), args.admin_ca)
        record = recover(api, folder, args.state_dir, record)
    pending = None
    count = 0
    last = None
    while not stopped.is_set():
        count += 1
        record, pending, status = tick(args, folder, rules, nets, record, pending, stopped)
        if stopped.is_set() and status != "published":
            break
        if status != last or args.rounds or status == "waiting":
            report(status, record["revision"], round=count)
        last = status
        if count == args.rounds:
            return {"unavailable": 1, "waiting": 3}.get(status, 0)
        stopped.wait(args.interval)
    report("stopped", record["revision"])
    return 0


class Parser(argparse.ArgumentParser):
    def error(self, message):
        # argparse may echo tokens, service names or endpoints.
        self.exit(2, "参数不完整或格式错误，请用 --help 查看必填项\n")


def main(argv=None):
    parser = Parser(description=__doc__, allow_abbrev=False)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--review", action="store_true", help="核对零差异基线与范围")
    mode.add_argument("--approve", metavar="APPROVAL_ID", help="创建基线，不发布")
    mode.add_argument("--run", action="store_true", help="按已批准的范围同步节点")
    parser.add_argument("--network", required=True)
    parser.add_argument("--listener", required=True)
    parser.add_argument("--sync", action="append", required=True, metavar="GROUP=SERVICE@HOST:PORT")
    parser.add_argument("--allow-subnet", action="append", required=True, metavar="CIDR")
    parser.add_argument("--docker-socket", type=Path, default=Path("/var/run/docker.sock"))
    parser.add_argument("--admin", required=True)
    parser.add_argument("--token-file", required=True, type=Path)
    parser.add_argument("--admin-ca", type=Path)
    parser.add_argument("--state-dir", required=True, type=Path, help="现有的属主专用目录")
    parser.add_argument("--interval", type=int, default=30, help="轮次间隔，5 至 3600 秒")
    parser.add_argument("--rounds", type=int, help="仅 --run，1 至 10000，缺省持续运行")
    args = parser.parse_args(argv)
    try:
        d.require(os.name == "posix", "持续同步需要 Linux 或 macOS")
        d.require(5 <= args.interval <= 3600, "轮次间隔应为 5 至 3600 秒")
        d.require(args.rounds is None or args.run and 1 <= args.rounds <= 10000,
                  "轮数仅用于运行模式，范围为 1 至 10000")
        rules, nets = d.bindings(args.sync), d.allowed_networks(args.allow_subnet)
        fingerprint = scope(args)
        with locked(args.state_dir) as folder:
            if not args.run:
                approve(args, folder, rules, nets, fingerprint)
                return 0
            stopped = threading.Event()
            prior = {}
            try:
                for sig in (signal.SIGINT, signal.SIGTERM):
                    prior[sig] = signal.signal(sig, lambda *_: stopped.set())
                return watch(args, folder, rules, nets, fingerprint, stopped)
            finally:
                for sig, handler in prior.items():
                    signal.signal(sig, handler)
    except d.Problem as exc:
        print(str(exc), file=sys.stderr)
    except INVALID:
        print("状态、输入或响应无效，已停止。请核对目录、权限和未决操作", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
