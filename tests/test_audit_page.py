"""Read synthetic management events from two isolated, independently capped stores."""
from concurrent.futures import ThreadPoolExecutor
import contextlib
import json
import os
from pathlib import Path
import sqlite3
import sys
import tempfile
import threading
import unittest
from urllib.parse import urlencode

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.smoke import Admin, fixture_ports, gateway, random_password  # noqa: E402

BINARY = os.environ.get("GATEPINE_TEST_BINARY")
PATH = "/audit/page"
SAMPLE = "2026-01-02T03:04:05.006Z"
TABLES = {
    "config": ("gateway.db", "audit", "created_at"),
    "identity": ("auth.db", "auth_audit", "created"),
}


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY to run audit pagination tests")
class AuditPage(unittest.TestCase):
    def setUp(self):
        data = tempfile.TemporaryDirectory(prefix="gatepine-audit-")
        self.addCleanup(data.cleanup)
        self.data = Path(data.name)
        self.password = random_password()
        self.instance = contextlib.ExitStack()
        self.addCleanup(self.instance.close)
        self.start(initialized=False)

    def start(self, initialized=True):
        self.instance.close()
        self.port = fixture_ports()["admin"]
        self.guest = self.instance.enter_context(gateway(BINARY, self.data, self.port, initialized))
        self.admin = self.guest.session("owner", self.password, "admin", bootstrap=not initialized)

    def page(self, client=None, status=200, **filters):
        return (client or self.admin).call(PATH + "?" + urlencode(filters), expected=(status,))

    def append(self, source, rows):
        filename, table, column = TABLES[source]
        records = []
        with contextlib.closing(sqlite3.connect(self.data / filename)) as db, db:
            for actor, action, detail, at in rows:
                row = db.execute(
                    f"INSERT INTO {table}(actor,action,detail,{column}) VALUES(?,?,?,?)",
                    (actor, action, detail, at),
                )
                records.append({
                    "source": source, "id": f"{source}:{row.lastrowid}", "createdAt": at,
                    "actor": actor, "action": action, "detail": detail,
                })
        return records

    def test_merge_ties_interleaved_writes_and_stable_first_page(self):
        sample, stores = [], {}
        for source, action in [("config", "publish"), ("identity", "login")]:
            stores[source] = self.append(source, [
                ("team", action, f"item {i}", f"2026-05-01T00:00:00.00{i % 5}Z")
                for i in range(405)
            ])
            sample.extend(stores[source])
        sample.sort(key=lambda e: (e["createdAt"], e["source"] == "config",
                                    int(e["id"].split(":")[1])), reverse=True)
        filters = {"actor": "team", "limit": 37}
        first = page = self.page(**filters)
        self.assertRegex(first["cursor"], r"^[0-9a-f]{32}$")
        self.assertEqual(len(page["items"]), 37)
        for source, action in [("identity", "login"), ("config", "publish")]:
            stores[source].extend(self.append(source, [
                ("team", action, "late backfill", SAMPLE),
                ("team", action, "newer", "2027-02-02T00:00:00.000Z"),
            ]))
        collected = list(page["items"])
        while page["nextCursor"] is not None:
            previous = page["nextCursor"]
            page = self.page(**filters, cursor=previous)
            self.assertEqual(page["cursor"], previous)
            self.assertTrue(0 < len(page["items"]) <= filters["limit"])
            collected.extend(page["items"])
            self.assertLessEqual(len(collected), len(sample))
        self.assertEqual(collected, sample)
        self.assertEqual(self.page(cursor=first["cursor"], **filters), first)
        self.assertEqual(self.page(**filters)["items"][0]["detail"], "newer")
        old = self.admin.call("/audit")
        self.assertEqual(len(old), 300)
        # Legacy order used all configuration events by ID, then just the
        # latest 200 identities by sequence, before a stable timestamp sort.
        prior = stores["config"][::-1] + stores["identity"][:-201:-1]
        prior.sort(key=lambda row: row["createdAt"], reverse=True)
        self.assertEqual(old, [
            {k: v for k, v in row.items() if k not in ("source", "id")}
            for row in prior[:300]
        ])

    def test_empty_store_and_retention_boundaries(self):
        initial = self.page()
        config = self.append("config", [("team", "publish", "site", SAMPLE)])
        self.assertEqual(self.page(cursor=initial["cursor"]), initial)
        config_only = self.page(source="config")
        self.assertEqual(config_only["items"], config)
        self.append("identity", [("trial", "login", str(i), SAMPLE) for i in range(2000)])
        # A real login applies auth.db's normal 2000-row retention rule.
        self.guest.session("owner", self.password, "admin")
        self.page(cursor=initial["cursor"], status=409)
        self.assertEqual(self.page(source="config", cursor=config_only["cursor"]), config_only)
        self.assertEqual(len(self.page(source="identity")["items"]), 50)

    def test_paging_while_searching_and_publishing(self):
        known = {item["id"] for item in self.page()["items"]}
        for source, action, count in [("config", "publish", 4500), ("identity", "login", 1700)]:
            rows = self.append(source, (
                ("lab", action, f"event-{i} " + "abc" * 300, f"2026-06-01T03:00:00.{i % 1000:03d}Z")
                for i in range(count)
            ))
            known.update(item["id"] for item in rows)
        first = self.page()
        start = threading.Barrier(3, timeout=15)

        def browse():
            start.wait()
            page = first
            collected = [item["id"] for item in page["items"]]
            while page["nextCursor"]:
                page = self.page(cursor=page["nextCursor"])
                collected.extend(item["id"] for item in page["items"])
                self.assertLessEqual(len(collected), len(known))
            self.assertEqual(len(collected), len(known))
            self.assertEqual(set(collected), known)

        def search():
            start.wait()
            for _ in range(30):
                self.assertEqual(self.page(q="no-such-phrase")["items"], [])

        def publish():
            start.wait()
            for i in range(30):
                self.assertEqual(self.admin.call("/me")["role"], "admin")
                change = {"baseRevision": i, "config": {}, "reason": "audit lab"}
                self.assertEqual(self.admin.call("/publish", change)["revision"], i + 1)

        with ThreadPoolExecutor(max_workers=3) as pool:
            jobs = [pool.submit(task) for task in (browse, search, publish)]
            for job in jobs:
                job.result()

    def test_server_side_filters_intersection_literals_and_millisecond_range(self):
        self.append("identity", [
            ("Team", "user.save", "名称 abc", SAMPLE),
            ("Team", "login.denied", "失败", SAMPLE),
            ("Team", "token.rotate", "rotate", SAMPLE),
        ])
        self.append("config", [
            ("Team", "publish", "100%_LITERAL 松关", SAMPLE),
            ("Team", "certificate.import", "100X_Literal", "2026-01-02T03:04:05.007Z"),
        ])

        def actions(**filters):
            return [item["action"] for item in self.page(actor="Team", **filters)["items"]]

        self.assertEqual(actions(category="config"), ["publish"])
        self.assertEqual(actions(category="certificate"), ["certificate.import"])
        self.assertEqual(actions(category="key"), ["token.rotate"])
        self.assertEqual(actions(category="denied"), ["login.denied"])
        self.assertEqual(actions(category="user"), ["login.denied", "user.save"])
        self.assertEqual(actions(source="config", category="user"), [])
        self.assertEqual(actions(q=" %_literal "), ["publish"])
        self.assertEqual(actions(q="松关"), ["publish"])
        self.assertEqual(actions(q="TEAM", action="user.save"), ["user.save"])
        self.assertEqual(actions(q="ABC", source="identity"), ["user.save"])
        self.assertEqual(self.page(actor="team")["items"], [])
        self.assertEqual(actions(**{
            "source": "config", "from": "2026-01-02T11:04:05.006+08:00",
            "until": "2026-01-02T03:04:05.007Z",
        }), ["publish"])
        single = self.page(limit=1, q="松关")
        self.assertIsNone(single["nextCursor"])

    def test_authentication_precedes_validation_and_old_grants_still_work(self):
        self.guest.call(PATH + "?limit=0", expected=(401,))
        password = random_password()
        self.admin.call("/users/reader", {"role": "viewer", "password": password}, method="PUT")
        viewer = self.guest.session("reader", password, "viewer")
        position = self.page(viewer, limit=1)["cursor"]
        self.page(limit=1, cursor=position, status=409)
        self.page(viewer, limit=2, cursor=position, status=409)
        self.page(viewer, limit=1, actor="owner", cursor=position, status=409)
        self.page(viewer, limit=1, cursor=position)
        relogin = self.guest.session("reader", password, "viewer")
        self.page(relogin, limit=1, cursor=position, status=409)

        def issue(name, scopes):
            token = self.admin.call("/tokens", {"name": name, "role": "viewer", **scopes})
            return Admin(self.port, token["token"]), token["id"]

        limited, _ = issue("config", {"scopes": ["config:read"]})
        limited.call(PATH + "?limit=0", expected=(403,))
        legacy, _ = issue("legacy", {})
        self.page(legacy)
        scoped, identifier = issue("timeline", {"scopes": ["audit:read"]})
        received = self.page(scoped)
        self.assertTrue(received["items"])
        self.assertFalse(any(s in json.dumps(received) for s in [scoped.token, password]))
        self.page(legacy, cursor=received["cursor"], status=409)
        rotated = self.admin.call("/tokens/" + identifier + "/rotate", {})
        renewed = Admin(self.port, rotated["token"])
        self.page(scoped, cursor=received["cursor"], status=401)
        self.assertEqual(self.page(renewed, cursor=received["cursor"]), received)
        self.admin.call("/tokens/" + identifier, method="DELETE")
        self.page(renewed, cursor=received["cursor"], status=401)
        current, login = self.page(), self.admin.token
        self.start()
        self.page(Admin(self.port, login), cursor=current["cursor"], status=409)
        self.page(cursor=self.page()["cursor"])

    def test_source_failure_does_not_return_a_partial_page(self):
        # Fault belongs to this disposable instance. A healthy source can
        # still be queried independently and no raw database error escapes.
        self.append("config", [("team", "publish", "healthy", SAMPLE)])
        with contextlib.closing(sqlite3.connect(self.data / "auth.db")) as db, db:
            db.execute("ALTER TABLE auth_audit RENAME TO temporary_unavailable")
        problem = self.page(status=503)
        self.assertEqual(set(problem), {"error"})
        self.assertNotIn("auth_audit", problem["error"])
        self.assertEqual(self.page(source="config")["items"][0]["detail"], "healthy")

    def test_reject_invalid_queries_without_echoing_search(self):
        for filters in (
            {"q": "  "}, {"q": "松" * 129}, {"q": "a\nb"}, {"actor": " "},
            {"actor": "a" * 513}, {"action": "x" * 129}, {"source": "unknown"},
            {"category": "all"}, {"limit": 0}, {"limit": 101}, {"limit": -1},
            {"cursor": "not-a-position"}, {"cursor": "F" * 32},
            {"from": SAMPLE, "until": SAMPLE}, {"from": SAMPLE, "until": "2026-01-01T00:00:00Z"},
            {"from": "2026-02-01"}, {"until": "2026-01-01T00:00:00.0001Z"},
        ):
            with self.subTest(filters=filters):
                self.assertIn("error", self.page(status=422, **filters))
        for raw in ("q=do-not-reflect&unknown=1", "q=do-not-reflect&q=q", "limit=1&limit=2"):
            error = self.admin.call(PATH + "?" + raw, expected=(422,))
            self.assertNotIn("do-not-reflect", json.dumps(error))
        self.page(cursor="a" * 32, status=409)
        self.page(q="松" * 128, limit=100)


if __name__ == "__main__":
    unittest.main()
