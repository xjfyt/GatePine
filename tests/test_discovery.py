"""Docker-label drafts and reviewed service refreshes. Never access an actual daemon."""
import contextlib
import copy
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts import discover as d  # noqa: E402
from scripts.smoke import LOCAL, fixture_ports, gateway, random_password  # noqa: E402

NETWORK = "pine_apps"
SYNC = "blog=docker-blog@blog.example.org:8080"
NETS = ["172.30.0.0/24"]
BINARY = os.environ.get("GATEPINE_TEST_BINARY")


def base(port=8080):
    listener = {"id": "web", "protocol": "http", "bind": LOCAL, "port": port}
    return {"listeners": [listener], "services": [], "routes": [], "certificates": [], "policies": []}


def row(ip="172.30.0.12", group="blog", host="blog.example.org", number="8080"):
    labels = {"gatepine.enable": "true", "gatepine.host": host, "gatepine.group": group,
              "gatepine.port": number, "unrelated": "private-marker"}
    networks = {"other": {"IPAddress": "172.27.0.20"}, NETWORK: {"IPAddress": ip}}
    return {"State": {"Status": "running"}, "Config": {"Labels": labels, "Env": ["private-marker"]},
            "NetworkSettings": {"Networks": networks}}


def build(config, rows, sync=(), nets=()):
    return d.plan(config, rows, NETWORK, "web", d.bindings(sync), d.allowed_networks(nets))


def invoke(*argv):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        status = d.main(["--network", NETWORK, "--listener", "web", *map(str, argv)])
    return status, out.getvalue(), err.getvalue()


class DiscoveryTests(unittest.TestCase):
    def test_desired_network_grouping_ipv6_and_opt_in(self):
        opted_out, unrelated, stopped = row(), row(), row()
        opted_out["Config"]["Labels"]["gatepine.enable"] = "false"
        del unrelated["NetworkSettings"]["Networks"][NETWORK]
        stopped["State"]["Status"] = "exited"
        ipv6 = row("", None, "Files.Example.ORG")
        ipv6["NetworkSettings"]["Networks"][NETWORK]["GlobalIPv6Address"] = "fd12::1"
        rows = [row(), row("172.30.0.11"), ipv6, opted_out, unrelated, stopped]
        cfg, diff = build(base(), rows)
        self.assertEqual((cfg, diff), build(base(), rows[::-1]))
        self.assertEqual([r["host"] for r in cfg["routes"]], ["blog.example.org", "files.example.org"])
        self.assertEqual(cfg["routes"][1]["serviceId"], "docker-files.example.org")
        self.assertEqual(diff[0]["added"], ["172.30.0.11", "172.30.0.12"])
        self.assertEqual(diff[1]["added"], ["fd12::1"])
        self.assertNotIn("private-marker", json.dumps([cfg, diff]))

    def test_no_ambiguous_host_node_or_implicit_adoption(self):
        for items in ([row(), row()], [row(), row(group="another")],
                      [row(), row(host="other.example.org")], [row(), row(number="443")]):
            with self.assertRaises(d.Problem):
                build(base(), items)
        for original in ["*", "*.example.org", "BLOG.EXAMPLE.ORG"]:
            cfg = base()
            cfg["routes"] = [dict(id="owned", host=original, listenerId="web", pathPrefix="/api")]
            with self.assertRaises(d.Problem):
                build(cfg, [row()])
        for key, ident in (("services", "docker-blog"), ("routes", "docker-route-blog")):
            cfg = base()
            cfg[key] = [{"id": ident, "host": "x.test", "listenerId": "web"}]
            with self.assertRaises(d.Problem):
                build(cfg, [row()])

    def test_invalid_declarations_and_unavailable_sources(self):
        for invalid in [row(host="127.0.0.1"), row(host="*.example.org"), row(host="bad host"),
                        row(number="0"), row(number="65536"), row(group="bad/name"),
                        row("127.0.0.1"), row("fe80::1"), row("::ffff:127.0.0.1"), row("0.0.0.0")]:
            with self.assertRaises(d.Problem):
                build(base(), [invalid])
        for health in ("unhealthy", "starting"):
            sick = row("172.30.0.11")
            sick["State"]["Health"] = {"Status": health}
            with self.assertRaises(d.Problem):
                build(base(), [row(), sick])
        with self.assertRaises(d.Problem):
            build(base(), [])
        with self.assertRaises(d.Problem):
            build(base(), [row()] * (d.MAX_ROWS + 1))
        with self.assertRaises(d.Problem):
            build(base(), [row(f"172.30.{i // 254}.{i % 254 + 1}") for i in range(257)])
        cfg = base()
        cfg["listeners"][0]["protocol"] = "tcp"
        with self.assertRaises(d.Problem):
            build(cfg, [row()])

    def test_sync_only_changes_whitelisted_endpoints_and_is_idempotent(self):
        old, _ = build(base(), [row(), row("172.30.0.15")])
        old["services"][0].update(note="博客", retries=2, maxInFlight=10, allowIps=["10.0.0.0/8"])
        old["routes"][0]["policyIds"] = ["internal"]
        old["extraResource"] = [{"future": "kept"}]
        original = copy.deepcopy(old)
        rows = [row(), row("172.30.0.21"), row("10.0.0.1", "else", "else.example.org")]
        updated, changes = build(old, rows, [SYNC], NETS)
        self.assertEqual(old, original)
        self.assertEqual(changes[0]["added"], ["172.30.0.21"])
        self.assertEqual(changes[0]["removed"], ["172.30.0.15"])
        original["services"][0]["endpoints"][1]["host"] = "172.30.0.21"
        self.assertEqual(updated, original)
        self.assertEqual(build(updated, rows[::-1], [SYNC], NETS), (updated, []))

    def test_sync_rejects_missing_groups_and_out_of_scope_updates(self):
        initial, _ = build(base(), [row()])
        for rows, sync, networks in [
                ([row()], [SYNC, "api=x@api.example.org:80"], NETS),
                ([row()], [SYNC, SYNC], NETS),
                ([row()], [SYNC.replace("blog=", "typo=")], NETS),
                ([row()], [SYNC.replace("docker-blog", "missing")], NETS),
                ([row(number="8081")], [SYNC], NETS),
                ([row(host="other.example.org")], [SYNC], NETS),
                ([row("172.30.1.4")], [SYNC], NETS),
                ([row("172.30.1.4")], [SYNC], ["172.30.1.0/24"]),
                ([row()], [SYNC], ["0.0.0.0/1", "128.0.0.0/1"])]:
            with self.assertRaises(d.Problem):
                build(initial, rows, sync, networks)
        for field, value in [("backup", True), ("weight", 25), ("drain", True), ("future", 1)]:
            cfg = copy.deepcopy(initial)
            cfg["services"][0]["endpoints"][0][field] = value
            with self.assertRaises(d.Problem):
                build(cfg, [row()], [SYNC], NETS)
        for attr, other in [("routes", dict(id="other", listenerId="web", host="other.test",
                                             action="proxy", serviceId="docker-blog")),
                            ("routes", dict(id="other", listenerId="web", host="other.test",
                                            canaryServiceId="docker-blog")),
                            ("aiTargets", dict(serviceId="docker-blog"))]:
            cfg = copy.deepcopy(initial)
            cfg.setdefault(attr, []).append(other)
            with self.assertRaises(d.Problem):
                build(cfg, [row()], [SYNC], NETS)

    def test_sync_excludes_aggregate_permissions_and_sources_even_at_approval(self):
        original, _ = build(base(), [row(), row("172.30.0.14", "news", "news.example.org")])
        blog, news = original["services"]
        news["aggregatePaths"] = ["/today", "/week"]
        blog["aggregatePaths"] = ["/summary"]
        for rows in ([row()], [row("172.30.0.20")]):
            with self.assertRaisesRegex(d.Problem, "聚合路径"):
                build(original, rows, [SYNC], NETS)

        # Also reject a source reference independently of the permission list.
        blog["aggregatePaths"] = []
        sources = [{"name": "today", "serviceId": news["id"], "path": "/today"},
                   {"name": "blog", "serviceId": blog["id"], "path": "/summary", "required": False}]
        original["routes"].append({"id": "summary", "listenerId": "web", "action": "aggregate",
                                   "host": "news.example.org", "aggregate": {"sources": sources}})
        for rows in ([row()], [row("172.30.0.20")]):
            with self.assertRaisesRegex(d.Problem, "聚合源"):
                build(original, rows, [SYNC], NETS)

        # A different service's aggregate must not block the approved group.
        sources[1].update(name="week", serviceId=news["id"], path="/week")
        refreshed, changes = build(original, [row("172.30.0.20")], [SYNC], NETS)
        self.assertEqual([entry["serviceId"] for entry in changes], [blog["id"]])
        self.assertEqual(refreshed["services"][1], news)
        self.assertEqual(refreshed["routes"], original["routes"])

    def test_offline_cli_exclusive_output_and_no_secrets(self):
        with tempfile.TemporaryDirectory() as folder:
            origin, source, draft = [Path(folder) / name for name in ("config", "containers", "draft")]
            cfg = base()
            cfg["policies"].append({"id": "test", "note": "sensitive-setting"})
            origin.write_text(json.dumps({"config": cfg, "revision": 7}))
            source.write_text(json.dumps([row()]))
            args = ["--config", origin, "--containers", source]
            with patch.object(d, "Management", side_effect=AssertionError), \
                    patch.object(d, "docker_rows", side_effect=AssertionError):
                code, stdout, stderr = invoke(*args, "--output", draft)
                self.assertEqual((code, stderr), (0, ""))
                self.assertEqual(json.loads(stdout)["preview"], "offline")
                self.assertNotIn("private-marker", stdout)
                self.assertNotIn("sensitive-setting", stdout)
                preserved = draft.read_text()
                if os.name == "posix":
                    self.assertEqual(draft.stat().st_mode & 0o077, 0)
                self.assertEqual(invoke(*args, "--output", draft)[0], 1)
                self.assertEqual(invoke(*args, "--apply", "a" * 64)[0], 1)
                source.write_text('[{"Config":{},"Config":{"note":"private-marker"}}]')
                code, out, err = invoke(*args)
                self.assertEqual(code, 1)
                self.assertNotIn("private-marker", out + err)
                self.assertEqual(draft.read_text(), preserved)

    def test_cli_fixed_projection_with_snapshot_consistency(self):
        first, second = "a" * 64, "b" * 64
        projection = [first, "running", None, "true", "blog.example.org", "8080", "blog",
                      ["172.30.0.12", ""]]
        calls = []

        def fake(command, **options):
            self.assertEqual(command[:3], ["docker", "--host", "unix:///run/example.sock"])
            self.assertNotIn("GATEPINE_TOKEN", options["env"])
            self.assertNotIn("DOCKER_CONTEXT", options["env"])
            if "inspect" in command:
                template = command[command.index("--format") + 1]
                self.assertNotIn("Env", template)
                self.assertIn("gatepine.group", template)
                self.assertIn(NETWORK, template)
                data = json.dumps(projection)
            else:
                self.assertIn("label=gatepine.enable=true", command)
                self.assertIn("network=" + NETWORK, command)
                data = calls.pop(0)
            options["stdout"].write((data + "\n").encode())

        sock = Path("/run/example.sock")
        with patch.object(d.subprocess, "run", side_effect=fake):
            calls[:] = [first, first]
            self.assertEqual(build(base(), d.docker_rows(NETWORK, sock)), build(base(), [row()]))
            calls[:] = [first, second]
            with self.assertRaises(d.Problem):
                d.docker_rows(NETWORK, sock)
            with self.assertRaises(d.Problem):
                d.docker_rows("bad/name", sock)
        with patch.object(d.subprocess, "run", side_effect=subprocess.TimeoutExpired([], 30)):
            with self.assertRaises(d.Problem):
                d.docker_rows(NETWORK, sock)

    def test_lost_acknowledgement_never_replays(self):
        with patch("sys.stderr", new_callable=io.StringIO) as output:
            calls = []

            def offline(path, body):
                calls.append((path, body))
                raise d.Problem("连接已断开")

            with self.assertRaisesRegex(d.Problem, "勿直接重发"):
                d.publish(offline, {"baseRevision": 1, "config": {}})
            self.assertEqual(len(calls), 1)
            self.assertIn(calls[0][1]["operationId"], output.getvalue())


@unittest.skipUnless(BINARY, "set GATEPINE_TEST_BINARY to verify the management contract")
class GatewayDiscoveryTests(unittest.TestCase):
    def test_reviewer_must_approve_current_live_snapshot(self):
        ports = fixture_ports()
        with tempfile.TemporaryDirectory(prefix="gatepine-discover-") as folder, \
                gateway(BINARY, folder, ports["admin"], False) as guest:
            admin = guest.session("owner", random_password(), "admin", bootstrap=True)
            token = admin.call("/tokens", {"name": "sync", "role": "operator", "ttlDays": 1,
                                           "scopes": ["config:read", "config:write"]})["token"]
            key = Path(folder) / "operator.key"
            with os.fdopen(os.open(key, os.O_CREAT | os.O_WRONLY | os.O_EXCL, 0o600), "w") as file:
                file.write(token)
            start = base(ports["web"])
            config, _ = build(start, [row()])
            admin.call("/publish", {"baseRevision": 0, "config": config, "reason": "Setup fixture"})
            args = ["--docker", "--admin", f"http://{LOCAL}:{ports['admin']}", "--token-file", key,
                    "--sync", SYNC, "--allow-subnet", NETS[0]]
            with patch.object(d, "docker_rows", return_value=[row("172.30.0.15")]) as docker:
                code, report, err = invoke(*args)
                self.assertEqual((code, err), (0, ""))
                first = json.loads(report)["planId"]
                self.assertEqual(admin.call("/config")["revision"], 1)
                self.assertEqual(invoke(*args[:-2], "--apply", first)[0], 1)
                docker.return_value = [row("172.30.0.16")]
                self.assertEqual(invoke(*args, "--apply", first)[0], 1)
                docker.return_value = [row("172.30.0.15")]
                config["services"][0]["note"] = "new note"
                admin.call("/publish", {"baseRevision": 1, "config": config, "reason": "Other editor"})
                self.assertEqual(invoke(*args, "--apply", first)[0], 1)
                current = json.loads(invoke(*args)[1])["planId"]
                code, out, err = invoke(*args, "--apply", current)
                self.assertEqual(code, 0, err)
                self.assertNotIn(token, report + out + err)
                self.assertEqual(json.loads(out)["revision"], 3)
                self.assertEqual(admin.call("/operations/" + json.loads(out)["operationId"])["status"],
                                 "unknown")  # The operation belongs to the scoped key.
                result = admin.call("/config")["config"]["services"][0]
                self.assertEqual(result["endpoints"][0]["host"], "172.30.0.15")
                self.assertEqual(result["note"], "new note")
                self.assertEqual(json.loads(invoke(*args)[1])["changes"], [])
                self.assertEqual(admin.call("/config")["revision"], 3)
