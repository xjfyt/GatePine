#!/usr/bin/env python3
"""Inventory a stopped, trusted GatePine data directory. Only --copy writes a target."""
import argparse
from contextlib import closing
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import ssl
import stat
import sys
import tempfile

LOCK = ".gatepine.lock"
DATABASES = ("auth.db", "gateway.db")
DB_FILES = {db + suffix for db in DATABASES for suffix in ("", "-wal", "-shm", "-journal")}
# Optional history uses SQLite DELETE journaling. Preserve the database and
# any recovery journal untouched, without opening either in the scratch copy.
HOURLY = "metrics-hourly.db"
ROOT_ENTRIES = DB_FILES | {"sites", "certs", HOURLY, HOURLY + "-journal"}
OIDC = ("GATEPINE_OIDC_ISSUER", "GATEPINE_OIDC_CLIENT_ID",
        "GATEPINE_OIDC_CLIENT_SECRET", "GATEPINE_OIDC_REDIRECT_URI")
CHUNK = 256 * 1024
SITE_PREFIX = "sites-v1-sha256:"


class Problem(Exception):
    """Only constant, operator-facing codes may be returned to stdout."""


def require(condition, code="invalid_configuration"):
    if not condition:
        raise Problem(code)


def directory(path):
    require(stat.S_ISDIR(path.lstat().st_mode), "invalid_directory")
    return path.resolve(strict=True)


def empty_target(source, target):
    info = target.stat()
    require(target != source and source not in target.parents and target not in source.parents,
            "overlapping_directories")
    require(info.st_uid == os.geteuid() and not info.st_mode & 0o077
            and os.access(target, os.W_OK | os.X_OK), "private_target_required")
    with os.scandir(target) as entries:
        require(next(entries, None) is None, "target_not_empty")


def read_file(path):
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    handle = os.fdopen(os.open(path, flags), "rb")
    if not stat.S_ISREG(os.fstat(handle.fileno()).st_mode):
        handle.close()
        raise Problem("unexpected_file_type")
    return handle


def write_new(path):
    return os.fdopen(os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "wb")


def duplicate(source, destination, verify=False):
    digest = hashlib.sha256()
    with read_file(source) as src, write_new(destination) as dst:
        timestamp = os.fstat(src.fileno()).st_mtime_ns
        while chunk := src.read(CHUNK):
            dst.write(chunk)
            if verify:
                digest.update(chunk)
        if verify:
            dst.flush()
            os.utime(dst.fileno(), ns=(timestamp, timestamp))
            os.fsync(dst.fileno())
    if verify:
        check = hashlib.sha256()
        with read_file(destination) as copied:
            while chunk := copied.read(CHUNK):
                check.update(chunk)
        require(check.digest() == digest.digest(), "copy_mismatch")


def tree(root, current=None):
    """Validate the entire tree, including assets not used by the latest release."""
    with os.scandir(current or root) as items:
        for item in items:
            if current is None:
                if item.name == LOCK:
                    continue
                require(item.name in ROOT_ENTRIES, "unknown_root_entry")
                if item.name == HOURLY + "-journal":
                    # The regular-file check below validates the companion
                    # entry independently. Do not follow links during lookup.
                    require(os.path.lexists(root / HOURLY), "orphan_hourly_journal")
            path = Path(item.path)
            info = item.stat(follow_symlinks=False)
            folder = stat.S_ISDIR(info.st_mode)
            require(folder or stat.S_ISREG(info.st_mode), "unexpected_file_type")
            if current is None:
                require(folder == (item.name in ("sites", "certs")), "unexpected_file_type")
            require(os.access(path, os.R_OK), "unreadable_file")
            yield path, folder, info.st_size
            if folder:
                yield from tree(root, path)


def site_digest(root):
    """Inventory only the visible site tree. Keep path metadata, never file bodies."""
    base = root / "sites"
    require(stat.S_ISDIR(base.lstat().st_mode), "unexpected_file_type")
    # Order whole relative byte strings, independent of traversal and locale.
    entries = sorted((os.fsencode(path.relative_to(base)), folder, length)
                     for path, folder, length in tree(root, base))
    digest = hashlib.sha256(b"gatepine:sites:v1\0")
    files = size = 0
    for name, folder, length in entries:
        digest.update(b"D" if folder else b"F")
        digest.update(len(name).to_bytes(8, "big"))
        digest.update(name)
        digest.update((0 if folder else length).to_bytes(8, "big"))
        if folder:
            continue
        with read_file(base / os.fsdecode(name)) as handle:
            remaining = length
            while chunk := handle.read(CHUNK):
                remaining -= len(chunk)
                require(remaining >= 0, "site_size_changed")
                digest.update(chunk)
            require(remaining == 0, "site_size_changed")
        files += 1
        size += length
    return {"value": SITE_PREFIX + digest.hexdigest(), "files": files,
            "directories": len(entries) - files, "bytes": size}


def copy_data(source, target, sites=None):
    empty_target(source, target)
    with write_new(target / LOCK) as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        marker = target / ".incomplete"
        with write_new(marker):
            pass
        for path, folder, _ in tree(source):
            destination = target / path.relative_to(source)
            if folder:
                destination.mkdir(mode=0o700)
            else:
                duplicate(path, destination, verify=True)
        # Compare the whole result with the stopped source seen before the
        # first write. Keep the incomplete marker on any failure.
        if sites is not None:
            require(site_digest(target) == sites, "copied_site_mismatch")
        marker.unlink()


def site_name(name):
    require(isinstance(name, str) and len(name.encode()) <= 1024
            and all(p and not p.startswith(".") and len(p.encode()) <= 255
                    for p in name.split("/"))
            and not re.search(r"[\\:\x00-\x1f\x7f-\x9f]", name))
    return "sites/" + name


def cert_name(name):
    require(isinstance(name, str) and re.fullmatch(r"[a-zA-Z_0-9-][a-zA-Z_0-9.-]{0,254}", name))
    return "certs/" + name


def mount_name(name):
    if name in ("sites", "certs"):
        return name
    if name.startswith("sites/"):
        return site_name(name[6:])
    if name.startswith("certs/"):
        return cert_name(name[6:])
    raise Problem("invalid_external")


def scan_storage(source, scratch, target, args, report):
    mounts = {mount_name(entry) for entry in args.external}
    # A Docker bind can expose a directory under an unrelated absolute path.
    # Detect aliases before creating the temporary DB copies or destination lock.
    excluded = [path.stat() for path in (scratch, target) if path is not None]
    def check_overlap(path):
        info = path.stat()
        require(not any(os.path.samestat(info, item) for item in excluded),
                "overlapping_directories")

    check_overlap(source)
    files = size = 0
    for path, folder, length in tree(source):
        if folder:
            check_overlap(path)
            if path.is_mount():
                mounts.add(str(path.relative_to(source)))
        else:
            files += 1
            size += length
    report["storage"] = {"files": files, "bytes": size}
    if target and shutil.disk_usage(target).free < size:
        report["errors"].append("insufficient_space")
    for root in ("sites", "certs"):
        require((source / root).is_dir(), "missing_managed_directory")
    report["external"] = []
    for name in sorted(mounts):
        path = source / name
        if path.is_dir():
            with os.scandir(path) as entries:
                visible = next(entries, None) is not None
        else:
            visible = name.startswith("certs/") and path.is_file() and path.stat().st_size > 0
        report["external"].append({"ref": name, "visible": visible})
        if not visible:
            report["errors"].append("missing_external")


def references(config):
    """Extract allowlisted metadata, never return configuration values wholesale."""
    def objects(item, key):
        rows = item.get(key, [])
        require(isinstance(rows, list) and all(isinstance(r, dict) for r in rows))
        return rows

    def key_ref(value, prefix):
        require(isinstance(value, str) and len(value) <= 128
                and re.fullmatch(prefix + "[A-Z0-9_]+", value))
        return ("environment", value)

    require(isinstance(config, dict) and set(config) <= {
        "listeners", "services", "routes", "certificates", "policies", "aiTargets"})
    for route in objects(config, "routes"):
        if route.get("action") == "static":
            mount = site_name(route["mount"])
            yield ("site", mount)
            if route.get("spa"):
                yield ("spa", mount + "/index.html")
    for cert in objects(config, "certificates"):
        require(cert["certFile"] != cert["keyFile"])
        yield ("certificate", cert_name(cert["certFile"]), cert_name(cert["keyFile"]))
    for policy in objects(config, "policies"):
        if policy.get("apiKeyEnv", "") != "":
            yield key_ref(policy["apiKeyEnv"], "GATEPINE_KEY_")
        for consumer in objects(policy, "consumers"):
            names = consumer["keyEnvs"]
            require(isinstance(names, list) and 1 <= len(names) <= 4)
            for name in names:
                yield key_ref(name, "GATEPINE_KEY_")
        if policy.get("plugin") is not None:
            plugin = policy["plugin"]["id"]
            require(isinstance(plugin, str) and re.fullmatch("[A-Za-z0-9_-]{1,32}", plugin))
            yield ("environment", "GATEPINE_PLUGIN_DIR")
            yield ("plugin", plugin)
    for model in objects(config, "aiTargets"):
        if model.get("keyEnv", "") != "":
            yield key_ref(model["keyEnv"], "GATEPINE_AI_")


def open_checked(db):
    # Use ordinary WAL processing *on the temporary copy*. immutable=1 is not
    # appropriate when a transaction may only be present in the WAL.
    db.execute("PRAGMA trusted_schema=OFF")
    db.execute("PRAGMA query_only=ON")
    require(db.execute("PRAGMA integrity_check(1)").fetchone() == ("ok",), "invalid_database")
    require(db.execute("PRAGMA foreign_key_check").fetchone() is None, "invalid_foreign_keys")


def scalar(db, sql):
    return db.execute(sql).fetchone()[0]


def check_users(db, report):
    users = scalar(db, "SELECT count(*) FROM users")
    admins = scalar(db, "SELECT count(*) FROM users WHERE role='admin' AND disabled=0 AND password<>''")
    credentials = scalar(db, "SELECT count(*) FROM credentials WHERE label IS NOT NULL")
    oidc = scalar(db, "SELECT count(*) FROM oidc_bindings WHERE owner IS NOT NULL")
    report["accounts"] = {"users": users, "localAdmins": admins,
                          "accessKeys": credentials, "oidcBindings": oidc}
    if not admins:
        report["errors"].append("no_local_admin")
    missing = scalar(db, """SELECT count(*) FROM credentials c
        LEFT JOIN token_meta t ON t.credential=c.id WHERE c.label IS NOT NULL AND t.credential IS NULL""")
    if missing:
        report["errors"].append("missing_key_permissions")


def check_history(db, report):
    require(scalar(db, "PRAGMA user_version") == 1, "unsupported_database")
    count, first, latest = db.execute(
        "SELECT count(*),coalesce(min(revision),0),coalesce(max(revision),0) FROM revisions"
    ).fetchone()
    require(count == min(latest, 100) and first == (latest - count + 1 if count else 0),
            "invalid_history")
    pending = scalar(db, "SELECT count(*) FROM operations WHERE revision IS NULL")
    report["history"] = {"oldestRevision": first, "revision": latest, "retained": count,
                         "auditEvents": scalar(db, "SELECT count(*) FROM audit"),
                         "pendingOperations": pending}
    if pending:
        report["warnings"].append("pending_operations")
    deps = {}
    for revision, text in db.execute("SELECT revision,content FROM revisions ORDER BY revision"):
        for ref in references(json.loads(text)):
            deps[ref] = revision
    return deps


def databases(source, scratch, report):
    require(sqlite3.sqlite_version_info >= (3, 37, 0), "sqlite_3_37_required")
    with tempfile.TemporaryDirectory(dir=scratch, prefix="gatepine-recovery-") as directory_name:
        temporary = Path(directory_name)
        for name in DB_FILES:
            path = source / name
            if path.exists():
                duplicate(path, temporary / name)
            elif name in DATABASES:
                raise Problem("missing_database")
        for name in DATABASES:
            # Some SQLite builds cannot open a WAL database read-only after
            # clean shutdown removed its sidecars. Allow WAL maintenance on
            # this private copy only. open_checked still sets query_only=ON.
            uri = (temporary / name).as_uri() + "?mode=rw"
            with closing(sqlite3.connect(uri, uri=True)) as db:
                open_checked(db)
                if name == "auth.db":
                    check_users(db, report)
                else:
                    return check_history(db, report)


def dependency_state(source, key, runtime):
    kind, ref, *other = key
    if kind in ("environment", "plugin") and not runtime:
        return "unchecked"
    try:
        if kind == "environment":
            value = os.environ.get(ref, "").strip()
            if not value:
                return "missing"
            if ref == "GATEPINE_UPSTREAM_CA":
                if not Path(value).is_file():
                    return "missing"
                ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT).load_verify_locations(cafile=value)
        elif kind == "plugin":
            root = Path(os.environ.get("GATEPINE_PLUGIN_DIR", ""))
            if not root.is_absolute():
                return "invalid"
            info = root.lstat()
            if not stat.S_ISDIR(info.st_mode) or info.st_mode & 0o777 != 0o700:
                return "invalid"
            if not stat.S_ISSOCK((root / (ref + ".sock")).lstat().st_mode):
                return "invalid"
        elif kind == "site":
            if not (source / ref).is_dir():
                return "missing"
        elif kind == "spa":
            if not (source / ref).is_file():
                return "missing"
        else:
            chain, private = source / ref, source / other[0]
            if not chain.is_file() or not private.is_file():
                return "missing"
            if chain.stat().st_size > 1024 * 1024 or private.stat().st_size > 64 * 1024:
                return "invalid"
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            context.load_cert_chain(chain, private, password=lambda: b"")
        return "ok"
    except FileNotFoundError:
        return "missing"
    except (OSError, ValueError):
        return "invalid"


def inspect(source, scratch, target, args, report):
    scan_storage(source, scratch, target, args, report)
    expected = args.expect_site_digest
    if expected is not None:
        require(re.fullmatch(re.escape(SITE_PREFIX) + "[0-9a-f]{64}", expected), "invalid_site_digest")
    if args.site_digest or expected is not None:
        report["siteDigest"] = site_digest(source)
        if expected is not None and report["siteDigest"]["value"] != expected:
            report["errors"].append("site_digest_mismatch")
    try:
        deps = databases(source, scratch, report)
    except sqlite3.Error:
        raise Problem("invalid_database") from None
    except (KeyError, TypeError, ValueError, RecursionError):
        raise Problem("invalid_configuration") from None
    latest = report["history"]["revision"]
    if report["accounts"]["oidcBindings"] or (args.check_runtime and any(os.getenv(k) for k in OIDC)):
        deps.update({("environment", key): latest for key in OIDC})
    if args.check_runtime and os.getenv("GATEPINE_UPSTREAM_CA"):
        deps[("environment", "GATEPINE_UPSTREAM_CA")] = latest
    report["dependencies"] = []
    for key, revision in sorted(deps.items()):
        state = dependency_state(source, key, args.check_runtime)
        entry = {"kind": key[0], "ref": key[1], "revision": revision, "state": state}
        if key[0] == "certificate":
            entry["keyFile"] = key[2]
        report["dependencies"].append(entry)
        if state not in ("ok", "unchecked"):
            blocking = args.all_revisions or revision == latest
            report["errors" if blocking else "warnings"].append("dependency_unavailable")


def perform(args, report):
    source = directory(args.source)
    target = directory(args.destination) if args.destination else None
    scratch = directory(args.scratch)
    require(not args.copy or target, "destination_required")
    require(scratch != source and source not in scratch.parents and scratch != target,
            "overlapping_directories")
    if target:
        empty_target(source, target)
    try:
        handle = read_file(source / LOCK)
    except FileNotFoundError:
        raise Problem("missing_lock") from None
    with handle:
        try:
            fcntl.flock(handle, fcntl.LOCK_SH | fcntl.LOCK_NB)
        except BlockingIOError:
            raise Problem("source_busy") from None
        inspect(source, scratch, target, args, report)
        if args.copy and not report["errors"]:
            copy_data(source, target, report.get("siteDigest"))
            report["copied"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--source", type=Path, required=True, help="stopped data directory")
    parser.add_argument("--destination", type=Path, help="pre-existing private empty directory")
    parser.add_argument("--scratch", type=Path, default=Path("/tmp").resolve(), help="temporary DB copy parent")
    parser.add_argument("--external", action="append", default=[], help="required visible sites/ or certs/ mount")
    parser.add_argument("--check-runtime", action="store_true", help="check environment and plugin sockets")
    parser.add_argument("--all-revisions", action="store_true", help="require dependencies of every revision")
    parser.add_argument("--site-digest", action="store_true", help="inventory visible sites/ paths and content")
    parser.add_argument("--expect-site-digest", metavar="VALUE", help="require a recorded siteDigest.value")
    parser.add_argument("--copy", action="store_true", help="cold copy after a successful check")
    args = parser.parse_args()
    report = {"copied": False, "errors": [], "warnings": []}
    try:
        perform(args, report)
    except Problem as problem:
        report["errors"].append(str(problem))
    except (OSError, ValueError, RuntimeError, OverflowError):
        # System and parser errors can contain private paths or stored values.
        report["errors"].append("storage_error")
    for key in ("errors", "warnings"):
        report[key] = sorted(set(report[key]))
    report["ok"] = not report["errors"]
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return int(not report["ok"])


if __name__ == "__main__":
    sys.exit(main())
