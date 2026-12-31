"""Console route actions, conflicts and redaction on offline, synthetic exports."""
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.migrate import Unsupported, higress, parse_export  # noqa: E402

DNS = dict(name="api", type="dns", domain="origin.example", port=8080)
PREFIX = dict(matchType="PRE", matchValue="/old", caseSensitive=True)
REDIRECT = dict(enabled=True, status=308, url="https://new.example/app")


def route(**changes):
    return {"domains": ["app.example"], "path": PREFIX, "services": [{"name": "api.dns"}], **changes}


class HigressActions(unittest.TestCase):
    def test_trailing_slash_prefix_does_not_inherit_nginx_redirects(self):
        report = higress([route(path=dict(PREFIX, matchValue="/api/"))], [DNS])
        self.assertFalse(report["skipped"])
        proxy, = report["config"]["routes"]
        self.assertEqual((proxy["action"], proxy["pathPrefix"]), ("proxy", "/api"))
        self.assertNotIn("redirectKeepQuery", proxy)

    def test_invalid_json_fields_are_rejected_without_echo(self):
        for data in ('{"hidden-value": 1, "hidden-value": 2}', '{"weight":NaN}'):
            with self.assertRaises(Unsupported) as caught:
                parse_export(data)
            self.assertNotIn("hidden-value", str(caught.exception))

    def test_redirect_and_rewrite_disjoint_methods(self):
        rows = [route(methods=["GET"], redirect=REDIRECT, services=[]),
                route(methods=["POST"], rewrite=dict(enabled=True, path="/new")),
                route(methods=["PATCH"], rewrite=dict(enabled=True, path="/"))]
        report = higress(dict(total=3, pageNum=1, pageSize=10, data=rows), [DNS])
        self.assertFalse(report["skipped"])
        redirect, post, patch = report["config"]["routes"]
        self.assertEqual(redirect["redirectCode"], 308)
        self.assertEqual(redirect["redirect"], REDIRECT["url"])
        self.assertNotIn("serviceId", redirect)
        self.assertEqual(post["rewritePrefix"], "/new")
        self.assertEqual(patch["rewritePrefix"], "/")
        self.assertEqual(post["serviceId"], patch["serviceId"])
        self.assertEqual(len(report["config"]["services"]), 1)
        for methods in ([], ["GET", "DELETE"], ["POST"]):
            report = higress([*rows, route(methods=methods)], [DNS])
            self.assertTrue(report["skipped"])
            self.assertEqual(len(report["config"]["routes"]), 3)

    def test_invalid_actions_and_unknown_conditions_skip_entire_route(self):
        rewrite = dict(enabled=True, path="/new")
        redirects = [dict(REDIRECT, url=url) for url in (
            "https://new.example/app?key=hidden-value", "https://hidden-value@new.example",
            "http://999.888.777.1/app", "http://user:password@site.example/app",
            "https://new.example/$uri", "https://new.example/../admin", "//new.example")]
        for obj in [
            *(route(services=[], redirect=d) for d in [*redirects, dict(REDIRECT, status=200)]),
            route(redirect=REDIRECT), route(services=[], redirect=REDIRECT, rewrite=rewrite),
            route(rewrite=dict(rewrite, host="other.example")), route(rewrite=dict(path="/new")),
            route(rewrite=dict(rewrite, path="/new/")), route(rewrite=dict(rewrite, path="/$1")),
            route(rewrite=rewrite, path=dict(PREFIX, caseSensitive=False)),
            route(rewrite=rewrite, path=dict(PREFIX, matchValue="/")),
            route(headers=[dict(key="Authorization", matchType="EQUAL", matchValue="hidden-value")]),
            route(urlParams=[dict(key="token", matchValue="hidden-value")]),
            route(authConfig=dict(enabled=True)), route(unknown=dict(enabled=False)),
            route(timeout="1s"), route(path=dict(PREFIX, caseSensitive="false")),
        ]:
            with self.subTest(obj=obj):
                report = higress([obj], [DNS])
                self.assertTrue(report["skipped"])
                self.assertFalse(any(report["config"].values()))
                self.assertNotIn("hidden-value", str(report))

    def test_disabled_settings_never_enter_the_draft(self):
        off = dict(enabled=False, value="hidden-value")
        report = higress([route(rewrite=off, redirect=off, authConfig=off)], [DNS])
        self.assertFalse(report["skipped"])
        self.assertNotIn("hidden-value", str(report))
        self.assertNotIn("rewritePrefix", report["config"]["routes"][0])

    def test_conflicting_sources_do_not_pick_one_by_order(self):
        bad = dict(DNS, protocol="grpc")
        for sources in ([DNS, bad], [bad, DNS]):
            report = higress([route()], sources)
            self.assertTrue(report["skipped"])
            self.assertFalse(any(report["config"].values()))

    def test_partial_or_invalid_pagination(self):
        for meta in (dict(total=True), dict(pageNum=1), dict(total=1, pageNum=2),
                     dict(total=1, pageSize=0), dict(total=1, pageSize=True),
                     dict(hasMore=True), dict(success=False), dict(cursor="next")):
            with self.assertRaises(Unsupported):
                higress(dict(data=dict(data=[route()], **meta)), [DNS])
