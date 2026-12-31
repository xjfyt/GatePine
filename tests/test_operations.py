"""Recover the result of a management write without replaying the operation.

Each case runs the real gateway with a disposable data directory and loopback
admin listener. Set GATEPINE_TEST_BINARY to the executable to enable these tests.
"""
from concurrent.futures import ThreadPoolExecutor
import contextlib
import http.client
import json
import os
from pathlib import Path
import secrets
import sys
import tempfile
import threading
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.smoke import (  # noqa: E402
    Admin, LOCAL, TIMEOUT, fixture_ports, gateway, random_password,
)

BINARY = os.environ.get("GATEPINE_TEST_BINARY")


def publish(base, operation):
    return {"baseRevision": base, "config": {}, "operationId": operation, "reason": "trial"}


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY to run operation tests")
class Operations(unittest.TestCase):
    def setUp(self):
        data = tempfile.TemporaryDirectory(prefix="gatepine-operations-")
        self.addCleanup(data.cleanup)
        self.data = data.name
        self.password = random_password()
        self.instance = contextlib.ExitStack()
        self.addCleanup(self.instance.close)
        self.start(initialized=False)

    def start(self, initialized=True):
        self.instance.close()
        self.port = fixture_ports()["admin"]
        self.guest = self.instance.enter_context(gateway(BINARY, self.data, self.port, initialized))
        self.admin = self.guest.session("owner", self.password, "admin", bootstrap=not initialized)

    def expect(self, operation, status, current, revision=None, *, client=None):
        expected = {"status": status, "currentRevision": current}
        if revision is not None:
            expected["revision"] = revision
        # No copy of the configuration, reason, or other users' audit data.
        self.assertEqual((client or self.admin).call("/operations/" + operation), expected)

    def send(self, path, body, *, drop_response=False):
        headers = {"Content-Type": "application/json", "Authorization": "Bearer " + self.admin.token}
        with contextlib.closing(http.client.HTTPConnection(LOCAL, self.port, timeout=TIMEOUT)) as conn:
            conn.request("POST", "/admin/v1" + path, json.dumps(body).encode(), headers)
            if drop_response:
                # Wait until the gateway starts its reply, then close before the
                # status code or revision reaches the caller. No timing sleeps.
                self.assertTrue(conn.sock.recv(1))
                return None
            response = conn.getresponse()
            response.read()
            return response.status

    def test_lost_publish_and_rollback_responses_survive_restart(self):
        first, restore = secrets.token_hex(16), secrets.token_hex(16)
        self.expect(first, "unknown", 0)
        self.send("/publish", publish(0, first), drop_response=True)
        self.expect(first, "applied", 1, 1)
        self.start()
        self.expect(first, "applied", 1, 1)
        # A changed baseline would defeat revision comparison by itself.
        self.admin.call("/publish", publish(1, first), expected=(409,))
        self.expect(first, "applied", 1, 1)
        body = {"baseRevision": 1, "revision": 0, "reason": "restore", "operationId": restore}
        self.send("/rollback", body, drop_response=True)
        self.expect(restore, "applied", 2, 2)
        self.start()
        self.expect(first, "superseded", 2, 1)
        self.expect(restore, "applied", 2, 2)
        self.admin.call("/publish", publish(2, restore), expected=(409,))
        self.assertEqual([row["revision"] for row in self.admin.call("/revisions")], [2, 1])

    def test_duplicate_writers_produce_one_revision(self):
        op = secrets.token_hex(16)
        start = threading.Barrier(4, timeout=TIMEOUT)

        def submit(_):
            start.wait()
            return self.send("/publish", publish(0, op))

        with ThreadPoolExecutor(max_workers=4) as workers:
            self.assertEqual(sorted(workers.map(submit, range(4))), [200, 409, 409, 409])
        self.expect(op, "applied", 1, 1)
        self.assertEqual(len(self.admin.call("/revisions")), 1)
        events = self.admin.call("/audit")
        self.assertEqual(sum(e["action"] == "publish" for e in events), 1)

    def test_failed_preparation_has_no_revision(self):
        op = secrets.token_hex(16)
        invalid = publish(0, op)
        invalid["config"] = {"listeners": [{"id": "bad", "protocol": "unsupported"}]}
        self.admin.call("/publish", invalid, expected=(422,))
        self.expect(op, "failed", 0)
        self.admin.call("/publish", publish(0, op), expected=(409,))
        self.start()
        self.expect(op, "failed", 0)
        self.assertEqual(self.admin.call("/revisions"), [])

    def test_operation_bound_to_original_writer_and_write_grant(self):
        op = secrets.token_hex(16)
        path = "/operations/" + op
        self.admin.call("/publish", publish(0, op))
        self.guest.call(path, expected=(401,))
        for name, role in (("reader", "viewer"), ("writer", "operator")):
            password = random_password()
            self.admin.call("/users/" + name, {"role": role, "password": password}, method="PUT")
            user = self.guest.session(name, password, role)
            if role == "viewer":
                user.call(path, expected=(403,))
            else:
                self.expect(op, "unknown", 1, client=user)
                user.call("/publish", publish(1, op))
                self.expect(op, "applied", 2, 2, client=user)
        self.expect(op, "superseded", 2, 1)

        def issue(name, scope):
            issued = self.admin.call("/tokens", {"name": name, "role": "operator", "scopes": [scope]})
            return Admin(self.port, issued["token"])

        issue("read-only", "config:read").call(path, expected=(403,))
        writer = issue("publisher", "config:write")
        self.expect(op, "unknown", 2, client=writer)
        writer.call("/publish", publish(2, op))
        self.expect(op, "applied", 3, 3, client=writer)
        writer.call("/config", expected=(403,))
        self.expect(op, "unknown", 3, client=issue("another", "config:write"))
        self.expect(op, "superseded", 3, 1)

    def test_invalid_operation_ids_are_not_accepted(self):
        for op in (None, "", "a" * 31, "b" * 33, "A" * 32, "x" * 32):
            with self.subTest(op=op):
                self.assertEqual(self.send("/publish", publish(0, op)), 422)
                self.assertEqual(self.send("/rollback", {
                    "baseRevision": 0, "revision": 0, "reason": "trial", "operationId": op,
                }), 422)
                if op:
                    self.admin.call("/operations/" + op, expected=(422,))
        op = secrets.token_hex(16)
        self.assertEqual(self.send("/preview", publish(0, op)), 422)
        self.expect(op, "unknown", 0)
        self.assertEqual(self.admin.call("/revisions"), [])

    def test_reason_length_excludes_system_prefix_and_counts_unicode_scalars(self):
        # Legacy clients can omit the operation identifier on both endpoints.
        change = {"baseRevision": 0, "config": {}}
        restore = {"baseRevision": 1, "revision": 1}
        for reason in ("", "   \t", "松" * 300 + "🌲"):
            self.admin.call("/publish", dict(change, reason=reason), expected=(422,))
        self.admin.call("/publish", dict(change, reason="  " + "🌲" * 300 + "  "))
        for reason in ("", "   \t", "松" * 300 + "🌲"):
            self.admin.call("/rollback", dict(restore, reason=reason), expected=(422,))
        self.assertEqual(self.admin.call("/config")["revision"], 1)
        for base, reason in enumerate(("🌲", "松" * 299 + "🌲"), start=1):
            body = dict(restore, baseRevision=base, reason="  " + reason + "  ")
            self.assertEqual(self.admin.call("/rollback", body)["revision"], base + 1)
            self.assertTrue(self.admin.call("/revisions")[0]["reason"].endswith(reason))


if __name__ == "__main__":
    unittest.main()
