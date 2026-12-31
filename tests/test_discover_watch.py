"""Explicitly approved Docker sync with fake containers and disposable instance state."""
import contextlib
import copy
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_discovery import (BINARY, LOCAL, NETWORK, NETS, SYNC, base, build,
                            fixture_ports, gateway, random_password, row)
from scripts import discover_watch as watch
sys.path.remove(str(Path(__file__).resolve().parent))

NEW = "172.30.0.20"
OTHER = "172.30.0.33"


class Fixture(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="gatepine-watch-")
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name)
        self.directory = self.folder / "state"
        self.directory.mkdir(mode=0o700)
        self.state = self.directory / watch.STATE
        self.key = self.folder / "operator.key"
        with os.fdopen(os.open(self.key, os.O_CREAT | os.O_WRONLY | os.O_EXCL, 0o600), "w") as output:
            output.write("private-marker")
        self.admin = "http://127.0.0.1:18711"
        self.args = ["--network", NETWORK, "--listener", "web", "--token-file", str(self.key),
                     "--state-dir", str(self.directory), "--sync", SYNC, "--allow-subnet", NETS[0]]
        # Never fall back to Docker even if an unexpected extra sample occurs.
        source = patch.object(watch.d, "docker_rows", side_effect=AssertionError)
        self.source = source.start()
        self.addCleanup(source.stop)

    def invoke(self, *extra, rows=(), expected=0):
        self.source.side_effect = rows
        out, err = io.StringIO(), io.StringIO()
        self.stopped = threading.Event()
        self.stopped.wait = Mock()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err), \
                patch.object(watch, "threading", SimpleNamespace(Event=lambda: self.stopped)):
            exit_code = watch.main([*self.args, "--admin", self.admin, *extra])
        self.assertEqual(exit_code, expected, out.getvalue() + err.getvalue())
        self.error = err.getvalue()
        stored = self.state.read_text() if self.state.is_file() else ""
        for private in ("private-marker", NEW, OTHER, "172.30.", LOCAL, "blog.example.org", "docker-blog"):
            self.assertNotIn(private, out.getvalue() + self.error + stored)
        return [json.loads(line) for line in out.getvalue().splitlines()]

    def approve(self, rows=None):
        initial = rows or [row()]
        review, = self.invoke("--review", rows=[initial])
        self.assertEqual(review["status"], "review")
        self.assertFalse(self.state.exists())
        self.invoke("--approve", review["approvalId"], rows=[initial])
        self.assertEqual(self.state.stat().st_mode & 0o777, 0o600)
        return review["approvalId"]

    def run_rounds(self, *inventory, expected=0):
        records = self.invoke("--run", "--rounds", str(max(len(inventory), 1)),
                              rows=inventory, expected=expected)
        return [item["status"] for item in records]


class Gate:
    def __init__(self):
        self.config = build(base(), [row()])[0]
        self.revision = 1
        self.preview = {}
        self.sent = []
        self.queries = []
        self.status = "applied"
        self.offline = False
        self.before_publish = None

    def __call__(self, path, body=None):
        if path == "/config":
            return dict(ready=True, revision=self.revision, config=copy.deepcopy(self.config))
        if path == "/preview":
            if self.before_publish:
                self.before_publish()
            return {**dict(trustedProxyChanges=[], warnings=[], config=copy.deepcopy(body["config"]),
                           changes=[] if self.config == body["config"] else ["updated"]), **self.preview}
        if path == "/publish":
            self.sent.append(body)
            if self.revision != body["baseRevision"]:
                raise watch.d.Problem("版本冲突")
            self.config = copy.deepcopy(body["config"])
            self.revision += 1
            if self.offline:
                raise watch.d.Problem("断线")
            return self("/config")
        if path.startswith("/operations/"):
            self.queries.append(path)
            return dict(status=self.status, revision=2, currentRevision=self.revision)
        raise AssertionError("unexpected management request")


@unittest.skipUnless(os.name == "posix", "requires a private POSIX directory")
class Watch(Fixture):
    def setUp(self):
        super().setUp()
        self.api = Gate()
        stub = patch.object(watch, "Admin", return_value=self.api)
        self.client = stub.start()
        self.addCleanup(stub.stop)

    def test_unchanged_approved_scope_only(self):
        self.run_rounds(expected=1)
        self.invoke("--review", rows=[[row(NEW)]], expected=1)
        review, = self.invoke("--review", rows=[[row()]])
        for extra in (["--interval", "5"], ["--allow-subnet", "172.24.0.0/16"],
                      ["--docker-socket", "/run/alternate"]):
            self.invoke("--approve", review["approvalId"], *extra, rows=[[row()]], expected=1)
        self.api.revision += 1
        self.invoke("--approve", review["approvalId"], rows=[[row()]], expected=1)
        approved = self.approve()
        self.invoke("--approve", approved, expected=1)
        self.invoke("--run", "--rounds", "1", "--interval", "60", expected=1)
        self.assertEqual(self.api.sent, [])

    def test_cadence_stop_and_no_implicit_daemon(self):
        for bad in (["--review", "--interval", "4"], ["--review", "--interval", "3601"],
                    ["--run", "--rounds", "0"], ["--approve", "abc", "--rounds", "9"]):
            self.invoke(*bad, expected=1)
        self.approve()
        self.api.before_publish = lambda: self.stopped.set()
        self.assertEqual(self.run_rounds([row(NEW)], [row(NEW)]), ["waiting", "stopped"])
        self.stopped.wait.assert_called_once_with(30)
        self.assertEqual(self.api.sent, [])
        self.assertNotIn("operationId", self.state.read_text())

    def test_stop_during_journal_write_leaves_approved_state_untouched(self):
        self.approve()
        before = self.state.read_bytes()
        replace = watch.replace_state

        def stop_after_write(path, folder, previous, record):
            replace(path, folder, previous, record)
            if "operationId" in record:
                self.stopped.set()

        with patch.object(watch, "replace_state", stop_after_write):
            self.assertEqual(self.run_rounds([row(NEW)], [row(NEW)]), ["waiting", "stopped"])
        self.assertEqual(self.state.read_bytes(), before)
        self.assertFalse(self.api.sent)

    def test_reordered_replicas_only_publish_after_two_complete_equal_rounds(self):
        self.approve()
        self.assertEqual(self.run_rounds([row(NEW)], expected=3), ["waiting"])
        first = [row(OTHER), row(NEW)]
        unrelated = row(group="unused", host="other.example.org")
        self.assertEqual(self.run_rounds([row(NEW)], [row()], first, first[::-1] + [unrelated], first),
                         ["waiting", "unchanged", "waiting", "published", "unchanged"])
        self.assertEqual(self.stopped.wait.call_count, 4)
        self.assertEqual(len(self.api.sent), 1)
        self.assertEqual(self.api.config, build(base(), first)[0])
        self.assertEqual(self.run_rounds(first), ["unchanged"])
        self.assertEqual(self.run_rounds([row()], [row()]), ["waiting", "published"])
        self.assertEqual([r["baseRevision"] for r in self.api.sent], [1, 2])

    def test_failure_resets_confirmation_and_preserves_last_good_set(self):
        self.approve()
        blocked = row(NEW)
        blocked["State"]["Health"] = {"Status": "starting"}
        for failure in ([], [blocked], [row("172.31.0.1")], [row()] * (watch.d.MAX_ROWS + 1),
                        watch.d.Problem("来源离线"), ValueError("private-marker")):
            self.assertEqual(self.run_rounds([row(NEW)], failure, [row(NEW)], expected=3),
                             ["waiting", "unavailable", "waiting"])
            self.assertTrue(self.error)
        self.run_rounds([], expected=1)
        self.assertEqual(self.api.sent, [])
        self.assertEqual(self.run_rounds([row(NEW)], [row(NEW)]), ["waiting", "published"])

    def test_missing_one_group_prohibits_partial_refresh(self):
        other = row(OTHER, group="static", host="assets.test")
        self.args += ["--sync", "static=docker-static@assets.test:8080"]
        self.api.config = build(base(), [row(), other])[0]
        self.approve([row(), other])
        self.run_rounds([row(NEW)], [row(NEW)], expected=1)
        self.assertFalse(self.api.sent)

    def test_stop_on_external_edit_even_same_revision_or_same_config(self):
        self.approve()
        self.api.config["services"][0]["note"] = "private-marker"
        self.run_rounds(expected=1)
        self.api.config["services"][0].pop("note")
        self.api.revision += 1
        self.run_rounds(expected=1)
        self.assertFalse(self.api.sent)

    def test_conflict_between_preview_and_publish_retains_pending_operation(self):
        self.approve()
        self.api.before_publish = lambda: setattr(self.api, "revision", 3)
        self.run_rounds([row(NEW)], [row(NEW)], expected=1)
        self.assertEqual(self.api.config, build(base(), [row()])[0])
        self.assertIn(self.api.sent[0]["operationId"], self.state.read_text())
        self.api.status = "failed"
        self.run_rounds(expected=1)
        self.assertEqual(len(self.api.sent), 1)

    def test_preview_drift_or_warning_stops_before_writing_intent(self):
        self.approve()
        for change in ({"trustedProxyChanges": ["web"]}, {"warnings": ["private-marker"]},
                       {"changes": []}, {"changes": "x"}, {"changes": [{}]}, {"config": {}}):
            self.api.preview = change
            self.run_rounds([row(NEW)], [row(NEW)], expected=1)
            self.assertNotIn("operationId", self.state.read_text())
        self.assertFalse(self.api.sent)

    def test_directory_permissions_lock_and_state_loss(self):
        self.approve()
        self.directory.chmod(0o755)
        self.run_rounds(expected=1)
        self.directory.chmod(0o700)
        with watch.locked(self.directory):
            self.run_rounds(expected=1)
            self.assertIn("已在使用", self.error)
        self.state.chmod(0o644)
        self.run_rounds(expected=1)
        self.state.chmod(0o600)
        saved = self.state.read_bytes()
        self.state.write_text('{"revision":3}')
        self.run_rounds(expected=1)
        self.state.write_bytes(saved)
        self.api.before_publish = self.state.unlink
        self.run_rounds([row(NEW)], [row(NEW)], expected=1)
        self.assertFalse(self.state.exists())
        self.assertFalse(self.api.sent)
        self.run_rounds(expected=1)

    def test_credential_file_must_remain_private_and_regular(self):
        self.approve()
        self.key.chmod(0o644)
        self.run_rounds(expected=1)
        self.key.chmod(0o600)
        self.key.write_text("replacement")
        self.run_rounds([row()])
        self.assertEqual(self.client.call_args.args[1], "replacement")
        self.key.unlink()
        self.key.symlink_to(self.state)
        self.run_rounds(expected=1)
        self.assertFalse(self.api.sent)

    def test_ambiguous_publication_only_recovers_from_exact_operation_and_content(self):
        self.approve()
        self.api.offline = True
        self.run_rounds([row(NEW)], [row(NEW)], expected=1)
        op = self.api.sent[0]["operationId"]
        self.assertIn(op, self.error)
        for status in ("unknown", "pending", "failed", "superseded"):
            self.api.status = status
            self.run_rounds(expected=1)
            self.assertIn(op, self.state.read_text())
        self.api.status = "applied"
        self.api.config["services"][0]["note"] = "new"
        self.run_rounds(expected=1)
        self.api.config["services"][0].pop("note")
        self.assertEqual(self.run_rounds([row(NEW)]), ["recovered", "unchanged"])
        self.assertEqual(set(self.api.queries), {"/operations/" + op})
        self.assertEqual(len(self.api.sent), 1)
        self.assertNotIn("operationId", self.state.read_text())


class Limits(unittest.TestCase):
    def test_management_input_is_bounded_without_echoing_remote_text(self):
        api = SimpleNamespace(base="http://127.0.0.1:17771/admin/v1", headers={}, opener=Mock())
        with patch.object(watch.d, "MAX_BYTES", 40):
            for response in (b'{"a":"private-marker","a":1}', b'private-marker', b' ' * 41):
                api.opener.open.return_value = io.BytesIO(response)
                with self.assertRaises(watch.d.Problem) as caught:
                    watch.Admin.__call__(api, "/config")
                self.assertNotIn("private-marker", str(caught.exception))
            api.opener.open.return_value = io.BytesIO(b'{"revision":1}')
            self.assertEqual(watch.Admin.__call__(api, "/config"), {"revision": 1})
            self.assertEqual(api.opener.open.call_args.kwargs["timeout"], 15)

    def test_cli_usage_error_never_echoes_arguments(self):
        err = io.StringIO()
        with contextlib.redirect_stderr(err), self.assertRaises(SystemExit) as caught:
            watch.main(["--run", "--interval", "private-marker"])
        self.assertEqual(caught.exception.code, 2)
        self.assertNotIn("private-marker", err.getvalue())


@unittest.skipUnless(BINARY and os.name == "posix", "requires GATEPINE_TEST_BINARY")
class Live(Fixture):
    def test_temporary_gateway_recovers_after_real_commit_without_its_response(self):
        ports = fixture_ports()
        with gateway(BINARY, self.folder, ports["admin"], False) as guest:
            api = guest.session("owner", random_password(), "admin", bootstrap=True)
            token = api.call("/tokens", {"name": "watch", "role": "operator", "ttlDays": 1,
                                        "scopes": ["config:read", "config:write"]})
            self.key.write_text(token["token"])
            self.admin = f"http://{LOCAL}:{ports['admin']}"
            original, _ = build(base(ports["web"]), [row()])
            original["services"][0]["note"] = "private-marker"
            api.call("/publish", dict(baseRevision=0, config=original, reason="Initial fixture"))
            self.approve()
            call = watch.Admin.__call__

            def drop_response(client, path, data=None):
                result = call(client, path, data)
                if path == "/publish":
                    raise watch.d.Problem("断线")
                return result

            with patch.object(watch.Admin, "__call__", drop_response):
                self.run_rounds([row(NEW)], [row(NEW)], expected=1)
            self.assertIn("operationId", self.state.read_text())
            self.assertNotIn(token["token"], self.state.read_text() + self.error)
            self.assertEqual(self.run_rounds([row(NEW)]), ["recovered", "unchanged"])
            current = api.call("/config")
            self.assertEqual(current["revision"], 2)
            service, = current["config"]["services"]
            self.assertEqual((service["note"], service["endpoints"][0]["host"]), ("private-marker", NEW))
            current["config"]["services"][0]["note"] = "new"
            api.call("/publish", dict(baseRevision=2, config=current["config"], reason="Operator"))
            self.run_rounds([row(OTHER)], [row(OTHER)], expected=1)
            self.assertEqual(api.call("/config")["revision"], 3)
