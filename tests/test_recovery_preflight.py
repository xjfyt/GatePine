"""All data, sockets and certificates used here belong to the disposable fixture."""
from contextlib import closing
import fcntl
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts import recovery
from scripts.smoke import HOST, LOCAL, PAGE, fetch, fixture_ports, gateway, make_cert, random_password

BINARY = os.getenv("GATEPINE_TEST_BINARY")
OPENSSL = shutil.which("openssl")
CANARY = "private-value-that-must-never-be-reported"
SITE = {"action": "static", "mount": "team/site", "spa": True}


def check(case, source, *options, success=True, environment=None):
    env = {k: os.environ[k] for k in ("PATH", "LANG") if k in os.environ}
    env.update(environment or {})
    command = [sys.executable, "-B", str(ROOT / "scripts/recovery.py"), "--source", str(source)]
    result = subprocess.run(command + list(map(str, options)), env=env, cwd=source.parent,
                            timeout=30, capture_output=True, encoding="utf-8")
    case.assertNotIn(CANARY, result.stdout + result.stderr)
    case.assertNotIn(str(source), result.stdout + result.stderr)
    case.assertEqual(result.stderr, "")
    case.assertEqual(result.returncode, 0 if success else 1, result.stdout)
    data = json.loads(result.stdout)
    case.assertEqual(data["ok"], success)
    return data


def snapshot(source):
    return {str(p.relative_to(source)): (p.stat().st_mtime_ns, p.read_bytes())
            for p in source.rglob("*") if p.is_file()}


@unittest.skipIf(sqlite3.sqlite_version_info < (3, 37, 0), "requires SQLite with STRICT tables")
class RecoveryPreflight(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="gp-check-", dir="/tmp")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.data = self.root / "stopped"
        self.out = self.root / "target"
        self.out.mkdir(mode=0o700)
        self.site = self.data / "sites/team/site"
        self.site.mkdir(parents=True)
        (self.site / "index.html").write_bytes(PAGE)
        (self.data / "certs").mkdir()
        (self.data / ".gatepine.lock").touch()
        with closing(sqlite3.connect(self.data / "auth.db")) as auth, auth:
            auth.executescript("""
                CREATE TABLE users(name TEXT PRIMARY KEY, password TEXT, role TEXT, disabled INTEGER);
                CREATE TABLE credentials(id TEXT PRIMARY KEY, label TEXT, owner TEXT REFERENCES users(name));
                CREATE TABLE token_meta(credential TEXT REFERENCES credentials(id));
                CREATE TABLE oidc_bindings(owner TEXT REFERENCES users(name));
            """)
            auth.execute("INSERT INTO users VALUES(?,?,'admin',0)", (CANARY, CANARY))
            auth.execute("INSERT INTO credentials VALUES ('fixture',?,?)", (CANARY, CANARY))
            auth.execute("INSERT INTO token_meta VALUES ('fixture')")
        with closing(sqlite3.connect(self.data / "gateway.db")) as db, db:
            db.executescript("""
                PRAGMA user_version=1;
                CREATE TABLE revisions(revision INTEGER PRIMARY KEY, content TEXT, reason TEXT) STRICT;
                CREATE TABLE operations(revision INTEGER) STRICT;
                CREATE TABLE audit(detail TEXT) STRICT;
            """)
            db.execute("INSERT INTO audit VALUES (?)", (CANARY,))
        self.publish(1, {"routes": [dict(SITE, note=CANARY)]})

    def publish(self, number, config):
        with closing(sqlite3.connect(self.data / "gateway.db")) as db, db:
            db.execute("INSERT OR REPLACE INTO revisions VALUES (?,?,?)",
                       (number, json.dumps(config), CANARY))

    def test_check_never_writes_and_copy_is_explicit_exclusive_and_private(self):
        scratch = self.root / "database copies #1"
        scratch.mkdir()
        before = snapshot(self.data)
        args = ["--destination", self.out, "--external", "sites/team/site", "--scratch", scratch]
        data = check(self, self.data, *args)
        self.assertFalse(data["copied"])
        self.assertNotIn("siteDigest", data)
        self.assertEqual(data["accounts"]["accessKeys"], 1)
        self.assertEqual(data["history"]["revision"], 1)
        self.assertEqual(data["external"], [{"ref": "sites/team/site", "visible": True}])
        self.assertEqual(list(self.out.iterdir()), [])
        self.assertEqual(snapshot(self.data), before)
        self.assertTrue(check(self, self.data, *args, "--copy")["copied"])
        self.assertEqual(list(scratch.iterdir()), [])
        self.assertEqual(snapshot(self.data), before)
        self.assertEqual((self.out / "sites/team/site/index.html").read_bytes(), PAGE)
        self.assertEqual((self.out / "auth.db").stat().st_mode & 0o077, 0)
        self.assertEqual(check(self, self.out)["history"], data["history"])
        saved = snapshot(self.out)
        failed = check(self, self.data, *args, "--copy", success=False)
        self.assertIn("target_not_empty", failed["errors"])
        self.assertEqual(snapshot(self.out), saved)

    def test_site_digest_format_order_boundaries_and_scope(self):
        # A raw path sort puts team.css ahead of team/site, unlike a recursive
        # directory walk. The hidden file name and content must stay private.
        sites = self.data / "sites"
        hidden = ("." + CANARY).encode()
        (sites / os.fsdecode(hidden)).write_bytes(CANARY.encode())
        (sites / "team.css").write_bytes(b"")
        (self.site / "empty").mkdir()
        large = b"a" * (2 * recovery.CHUNK) + b"z"
        (self.site / "松").write_bytes(large)
        entries = [(b"F", hidden, CANARY.encode()), (b"D", b"team", b""),
                   (b"F", b"team.css", b""), (b"D", b"team/site", b""),
                   (b"D", b"team/site/empty", b""), (b"F", b"team/site/index.html", PAGE),
                   (b"F", os.fsencode("team/site/松"), large)]
        wire = b"gatepine:sites:v1\0" + b"".join(
            tag + struct.pack(">Q", len(name)) + name + struct.pack(">Q", len(body)) + body
            for tag, name, body in entries)
        expected = "sites-v1-sha256:" + hashlib.sha256(wire).hexdigest()
        before = snapshot(self.data)
        info = check(self, self.data, "--site-digest")["siteDigest"]
        self.assertEqual(info, {"value": expected, "files": 4, "directories": 3,
                                "bytes": len(PAGE) + len(large) + len(CANARY)})
        self.assertEqual(snapshot(self.data), before)
        # Certificate assets, DB changes and timestamps do not affect sites/.
        (self.data / "certs" / "unused.pem").write_text(CANARY)
        self.publish(2, {})
        os.utime(self.site / "index.html", (1, 1))
        self.assertEqual(check(self, self.data, "--expect-site-digest", expected)["siteDigest"], info)

    def test_site_digest_stops_wrong_visible_mount_missing_asset_and_empty_directory(self):
        name = "sites/team/site"
        args = ["--external", name, "--destination", self.out]
        (self.site / "app.js").write_bytes(b"v1")
        (self.site / "empty").mkdir()
        expected = check(self, self.data, *args, "--site-digest")["siteDigest"]["value"]
        args.extend(["--expect-site-digest", expected, "--copy"])

        def rejected():
            report = check(self, self.data, *args, success=False)
            self.assertEqual(report["external"], [{"ref": name, "visible": True}])
            self.assertEqual(report["errors"], ["site_digest_mismatch"])
            self.assertFalse(report["copied"])
            self.assertEqual(list(self.out.iterdir()), [])

        # Simulate the view of a different bind mount at the same path.
        self.site.rename(self.root / "previous")
        self.site.mkdir()
        (self.site / "empty").mkdir()
        (self.site / "index.html").write_bytes(PAGE)
        asset = self.site / "app.js"
        asset.write_bytes(b"v2")
        rejected()
        asset.unlink()
        rejected()
        asset.write_bytes(b"v1")
        (self.site / "empty").rmdir()
        rejected()
        (self.site / "empty").mkdir()
        self.assertTrue(check(self, self.data, *args)["copied"])
        self.assertEqual(check(self, self.out, "--site-digest")["siteDigest"]["value"], expected)

    def test_site_digest_rejects_invalid_expectation_without_echo_or_copy(self):
        for value in ("", CANARY, "sites-v2-sha256:" + "a" * 64, "sites-v1-sha256:" + "F" * 64):
            report = check(self, self.data, "--destination", self.out, "--copy",
                           "--expect-site-digest", value, success=False)
            self.assertEqual(report["errors"], ["invalid_site_digest"])
            self.assertFalse(report["copied"])
            self.assertEqual(list(self.out.iterdir()), [])

    def test_site_digest_detects_length_change_while_reading(self):
        for delta in (-1, 1):
            entry = (self.site / "index.html", False, len(PAGE) + delta)
            with patch.object(recovery, "tree", return_value=[entry]):
                with self.assertRaisesRegex(recovery.Problem, "^site_size_changed$"):
                    recovery.site_digest(self.data)

    def test_site_change_between_check_and_copy_leaves_incomplete_marker(self):
        args = SimpleNamespace(source=self.data, destination=self.out, scratch=self.root, copy=True,
                               external=[], check_runtime=False, all_revisions=False,
                               site_digest=True, expect_site_digest=None)
        report = {"copied": False, "errors": [], "warnings": []}
        copy_data = recovery.copy_data

        def change_then_copy(*args, **kwargs):
            (self.site / "index.html").write_bytes(b"x" * len(PAGE))
            return copy_data(*args, **kwargs)

        with patch.object(recovery, "copy_data", side_effect=change_then_copy):
            with self.assertRaisesRegex(recovery.Problem, "^copied_site_mismatch$"):
                recovery.perform(args, report)
        self.assertFalse(report["copied"])
        self.assertTrue((self.out / ".incomplete").is_file())
        self.assertIn("unknown_root_entry", check(self, self.out, success=False)["errors"])

    def test_runtime_is_explicit_and_missing_plugin_cannot_be_copied_when_required(self):
        self.publish(1, {"policies": [
            {"apiKeyEnv": "GATEPINE_KEY_ACCOUNT"},
            {"consumers": [{"keyEnvs": ["GATEPINE_KEY_MAIN", "GATEPINE_KEY_NEXT"]}],
             "plugin": {"id": "meter-1"}},
        ], "aiTargets": [{"keyEnv": "GATEPINE_AI_MODEL"}]})
        with closing(sqlite3.connect(self.data / "auth.db")) as db, db:
            db.execute("INSERT INTO oidc_bindings VALUES (?)", (CANARY,))
        expected = {"GATEPINE_KEY_ACCOUNT", "GATEPINE_KEY_MAIN", "GATEPINE_KEY_NEXT",
                    "GATEPINE_AI_MODEL", "GATEPINE_PLUGIN_DIR", "GATEPINE_OIDC_ISSUER",
                    "GATEPINE_OIDC_CLIENT_ID", "GATEPINE_OIDC_CLIENT_SECRET", "GATEPINE_OIDC_REDIRECT_URI"}
        report = check(self, self.data)
        self.assertEqual({i["ref"] for i in report["dependencies"]}, expected | {"meter-1"})
        self.assertTrue(all(i["state"] == "unchecked" for i in report["dependencies"]))
        plugins = self.root / "plugins"
        plugins.mkdir(mode=0o700)
        env = {key: CANARY for key in expected}
        env["GATEPINE_PLUGIN_DIR"] = str(plugins)
        failed = check(self, self.data, "--check-runtime", "--destination", self.out, "--copy",
                       environment=env, success=False)
        self.assertEqual(list(self.out.iterdir()), [])
        self.assertEqual([d["ref"] for d in failed["dependencies"] if d["state"] == "missing"], ["meter-1"])
        with socket.socket(socket.AF_UNIX) as sock:
            sock.bind(str(plugins / "meter-1.sock"))
            check(self, self.data, "--check-runtime", environment=env)
            plugins.chmod(0o755)
            check(self, self.data, "--check-runtime", environment=env, success=False)
            plugins.chmod(0o700)
            del env["GATEPINE_KEY_NEXT"]
            check(self, self.data, "--check-runtime", environment=env, success=False)

    def test_source_lock_missing_nested_target_and_private_modes(self):
        marker = self.data / ".gatepine.lock"
        with marker.open("wb") as locked:
            fcntl.flock(locked, fcntl.LOCK_EX)
            blocked = check(self, self.data, "--destination", self.out, "--copy", success=False)
            self.assertIn("source_busy", blocked["errors"])
        check(self, self.data, "--copy", success=False)
        self.out.chmod(0o750)
        check(self, self.data, "--destination", self.out, "--copy", success=False)
        check(self, self.data, "--destination", self.site, "--copy", success=False)
        check(self, self.data, "--scratch", self.site, success=False)
        self.assertEqual(list(self.out.iterdir()), [])
        marker.unlink()
        self.assertIn("missing_lock", check(self, self.data, success=False)["errors"])
        self.assertFalse(marker.exists())

    def test_missing_files_and_former_revisions(self):
        (self.site / "index.html").unlink()
        failed = check(self, self.data, "--destination", self.out, "--copy",
                       "--external", "sites/team/site", success=False)
        self.assertIn("missing_external", failed["errors"])
        self.assertIn("dependency_unavailable", failed["errors"])
        self.assertEqual(list(self.out.iterdir()), [])
        self.site.rmdir()
        self.publish(2, {})
        report = check(self, self.data)
        self.assertEqual(report["warnings"], ["dependency_unavailable"])
        self.assertEqual(report["history"]["retained"], 2)
        check(self, self.data, "--all-revisions", success=False)
        self.publish(4, {})
        self.assertIn("invalid_history", check(self, self.data, success=False)["errors"])

    def test_symlinks_special_files_and_overlapping_paths_fail_closed(self):
        outside = self.root / "outside"
        outside.write_text(CANARY)
        alias = self.site / "alias"
        alias.symlink_to(outside)
        rejected = check(self, self.data, "--site-digest", "--destination", self.out, "--copy", success=False)
        self.assertIn("unexpected_file_type", rejected["errors"])
        alias.unlink()
        os.mkfifo(alias)
        check(self, self.data, success=False)
        alias.unlink()
        check(self, self.data, "--external", "sites/../../outside", success=False)
        self.publish(1, {"routes": [dict(SITE, mount="../../" + CANARY)]})
        check(self, self.data, "--destination", self.out, "--copy", success=False)
        self.assertEqual(list(self.out.iterdir()), [])

    def test_invalid_certificate_and_missing_key(self):
        self.publish(1, {"certificates": [{"certFile": "x.pem", "keyFile": "x.key"}]})
        certs = self.data / "certs"
        (certs / "x.pem").write_text(CANARY)
        self.assertEqual(check(self, self.data, success=False)["dependencies"][0]["state"], "missing")
        (certs / "x.key").write_text(CANARY)
        self.assertEqual(check(self, self.data, success=False)["dependencies"][0]["state"], "invalid")

    def test_consistency_checks_and_no_database_errors_in_report(self):
        with closing(sqlite3.connect(self.data / "auth.db")) as db, db:
            db.execute("UPDATE users SET disabled=1")
            db.execute("DELETE FROM token_meta")
        report = check(self, self.data, success=False)
        self.assertEqual(report["errors"], ["missing_key_permissions", "no_local_admin"])
        with closing(sqlite3.connect(self.data / "auth.db")) as db, db:
            db.execute("PRAGMA foreign_keys=OFF")
            db.execute("DELETE FROM users")
        self.assertIn("invalid_foreign_keys", check(self, self.data, success=False)["errors"])
        (self.data / "auth.db").write_text(CANARY)
        self.assertIn("invalid_database", check(self, self.data, success=False)["errors"])

    def test_hourly_snapshot_and_optional_journal_are_copied_verbatim(self):
        name = "metrics-hourly.db"
        (self.data / name).write_bytes(CANARY.encode())
        before = snapshot(self.data)
        self.assertFalse(check(self, self.data)["copied"])
        self.assertEqual(before, snapshot(self.data))
        journal = name + "-journal"
        (self.data / journal).write_bytes(b"journal-" + CANARY.encode())
        before = snapshot(self.data)
        report = check(self, self.data, "--destination", self.out, "--copy")
        self.assertTrue(report["copied"])
        self.assertEqual(before, snapshot(self.data))
        for entry in (name, journal):
            self.assertEqual(before[entry], snapshot(self.out)[entry])

    def test_orphan_hourly_journal_and_unrecognized_sidecars_stop_before_copy(self):
        for suffix, code in (("-journal", "orphan_hourly_journal"),
                             ("-wal", "unknown_root_entry"), ("-shm", "unknown_root_entry")):
            with self.subTest(suffix=suffix):
                orphan = self.data / ("metrics-hourly.db" + suffix)
                orphan.write_text(CANARY)
                report = check(self, self.data, "--destination", self.out, "--copy", success=False)
                self.assertIn(code, report["errors"])
                self.assertEqual(list(self.out.iterdir()), [])
                self.assertEqual(orphan.read_text(), CANARY)
                orphan.unlink()

    def test_cleanly_closed_wal_files_without_sidecars_are_readable(self):
        for filename in ("auth.db", "gateway.db"):
            with closing(sqlite3.connect(self.data / filename)) as db:
                self.assertEqual(db.execute("PRAGMA journal_mode=WAL").fetchone(), ("wal",))
            self.assertFalse((self.data / (filename + "-wal")).exists())
            self.assertFalse((self.data / (filename + "-shm")).exists())
        before = snapshot(self.data)
        report = check(self, self.data, "--destination", self.out, "--copy")
        self.assertEqual(report["history"]["revision"], 1)
        self.assertEqual(snapshot(self.data), before)
        self.assertEqual(snapshot(self.out).keys(), before.keys())

    def test_wal_snapshot_keeps_last_commit_without_creating_sidecars(self):
        backup = self.root / "wal-backup"
        shutil.copytree(self.data, backup)
        # Materialize a fixed snapshot where revision 2 exists solely in the WAL.
        with closing(sqlite3.connect(self.data / "gateway.db")) as db:
            db.execute("PRAGMA journal_mode=WAL")
            db.execute("INSERT INTO revisions VALUES (2,'{}','WAL only')")
            db.commit()
            for name in ["gateway.db", "gateway.db-wal"]:
                shutil.copyfile(self.data / name, backup / name)
        before = snapshot(backup)
        report = check(self, backup, "--destination", self.out, "--copy")
        self.assertEqual(report["history"]["revision"], 2)
        self.assertEqual(check(self, self.out)["history"], report["history"])
        self.assertEqual(snapshot(backup), before)


@unittest.skipUnless(BINARY and OPENSSL and sqlite3.sqlite_version_info >= (3, 37, 0),
                     "set GATEPINE_TEST_BINARY, install OpenSSL and SQLite 3.37+")
class RealColdRestore(unittest.TestCase):
    def test_stopped_gateway_through_two_copies_with_history_tls_and_accounts(self):
        ports = fixture_ports()
        password = random_password()
        with tempfile.TemporaryDirectory(prefix="gp-copy-") as directory:
            root = Path(directory).resolve()
            source, backup, restored = [root / name for name in ("live", "backup", "restored")]
            for path in (backup, restored):
                path.mkdir(mode=0o700)
            _, client, pem = make_cert(root, OPENSSL)
            site = source / "sites/team/site"
            site.mkdir(parents=True)
            (site / "index.html").write_bytes(PAGE)
            (site / "app.js").write_bytes(b"console.log(1)")
            history = {"GATEPINE_METRICS_HISTORY_HOURS": "24"}
            with gateway(BINARY, source, ports["admin"], False, extra_env=history) as guest:
                admin = guest.session("owner", password, "admin", bootstrap=True)
                cert = admin.call("/certificates/import", pem)
                config = {
                    "certificates": [cert],
                    "listeners": [{"id": "secure", "protocol": "https", "port": ports["secure"],
                                   "bind": LOCAL, "certificateIds": [cert["id"]]}],
                    "routes": [dict(SITE, id="home", listenerId="secure", host=HOST, pathPrefix="/")],
                }
                original = admin.call("/publish", {"baseRevision": 0, "config": config, "reason": "v1"})
                config["routes"][0]["note"] = CANARY
                admin.call("/publish", {"baseRevision": 1, "config": config, "reason": "v2"})
                self.assertEqual(fetch(ports["secure"], "/", tls=client)[1], PAGE)
                locked = check(self, source, "--copy", "--destination", backup, success=False)
                self.assertEqual(locked["errors"], ["source_busy"])
            first = check(self, source, "--site-digest", "--copy", "--destination", backup)
            digest = first["siteDigest"]["value"]
            second = check(self, backup, "--expect-site-digest", digest, "--copy", "--destination", restored)
            self.assertEqual(first["siteDigest"], second["siteDigest"])
            self.assertEqual(check(self, restored, "--expect-site-digest", digest)["siteDigest"],
                             first["siteDigest"])
            self.assertEqual(first["history"], second["history"])
            self.assertEqual(first["accounts"], second["accounts"])
            self.assertEqual((source / "metrics-hourly.db").read_bytes(),
                             (restored / "metrics-hourly.db").read_bytes())
            with gateway(BINARY, restored, ports["admin"], True, extra_env=history) as guest:
                fetch(ports["admin"], "/healthz")
                admin = guest.session("owner", password, "admin")
                self.assertEqual(admin.call("/config")["revision"], 2)
                self.assertEqual(admin.call("/revisions/1")["config"], original["config"])
                deadline = time.monotonic() + 10
                while True:
                    archive = admin.call("/metrics/hourly")
                    if archive["status"] != "starting" or time.monotonic() >= deadline:
                        break
                    time.sleep(0.02)
                self.assertEqual(archive["status"], "ready")
                self.assertEqual(sum((row["summary"] or {}).get("httpSamples", 0)
                                     for row in archive["series"]), 1)
                self.assertEqual(fetch(ports["secure"], "/", tls=client)[1], PAGE)
                self.assertEqual(fetch(ports["secure"], "/app.js", tls=client)[1], b"console.log(1)")
            (backup / "certs" / cert["keyFile"]).unlink()
            check(self, backup, success=False)


if __name__ == "__main__":
    unittest.main()
