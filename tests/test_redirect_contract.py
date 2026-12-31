"""Validate the same-site redirect example and simulator against the public schema."""
import json
from pathlib import Path
import re
import unittest

try:
    import yaml
    from jsonschema import Draft202012Validator
except ModuleNotFoundError as error:
    if error.name not in ("yaml", "jsonschema"):
        raise
    Draft202012Validator = None


DOCS = Path(__file__).resolve().parents[1] / "docs"


@unittest.skipUnless(Draft202012Validator, "requires the OpenAPI test dependencies")
class RedirectContract(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        spec = yaml.safe_load((DOCS / "10-developer-api/openapi.yaml").read_text(encoding="utf-8"))
        schemas = spec["components"]["schemas"]
        cls.route = Draft202012Validator(spec).evolve(schema=schemas["Route"])
        cls.match = Draft202012Validator(spec).evolve(schema=schemas["Match"])
        doc = (DOCS / "03-config/01-configuration.md").read_text(encoding="utf-8")
        blocks = re.findall(r"^```json\n(.*?)^```$", doc, re.M | re.S)
        cls.sample, = [json.loads(block) for block in blocks if '"redirectKeepQuery"' in block]

    def test_same_site_and_default(self):
        self.assertIs(self.sample["redirectKeepQuery"], True)
        self.assertIs(self.route.schema["properties"]["redirectKeepQuery"]["default"], False)
        for target in (self.sample["redirect"], "/", "/a-b%20c", "/x/y/", "/" + "a" * 8191):
            self.route.validate(dict(self.sample, redirect=target))
        previous = dict(self.sample, redirect="https://old.example.org/details?fixed=1#top")
        del previous["redirectKeepQuery"]
        self.route.validate(previous)
        self.route.validate(dict(previous, redirectKeepQuery=False))

    def test_disallow_external_and_non_redirect_actions(self):
        for target in ("//example.org", "https://portal.example.org/a", "/?x=1", "/p#", "/x y",
                       "/a\\b", "/松", "relative", "/" + "x" * 8192):
            with self.subTest(target=target[:30]):
                self.assertFalse(self.route.is_valid(dict(self.sample, redirect=target)))
        proxy = dict(id="app", action="proxy", listenerId="web", serviceId="catalog")
        self.route.validate(dict(proxy, redirectKeepQuery=False))
        self.assertFalse(self.route.is_valid(dict(proxy, redirectKeepQuery=True)))
        for bad in (1, "true", None):
            self.assertFalse(self.route.is_valid(dict(self.sample, redirectKeepQuery=bad)))

    def test_match_reports_only_enabled_flag_on_redirect(self):
        branch = dict(serviceId="", percent=100, outcome="redirect", status=301, reasons=[], onlineChecks=[])
        reply = dict(routeId="api-slash", action="redirect", target="/api/", path="/api",
                     reasons=[], peerSource="unknown", policyIds=[], branches=[branch], redirectCode=301)
        self.match.validate(reply)
        self.match.validate(dict(reply, redirectKeepQuery=True))
        denied = dict(reply, redirectKeepQuery=True, branches=[dict(branch, status=400, outcome="deny")])
        self.match.validate(denied)
        self.assertFalse(self.match.is_valid(dict(reply, redirectKeepQuery=False)))
        del reply["redirectCode"]
        self.assertFalse(self.match.is_valid(dict(reply, redirectKeepQuery=True)))
        proxy = dict(reply, action="proxy", target="catalog",
                     branches=[dict(branch, serviceId="catalog", outcome="pass")])
        self.match.validate(proxy)
        self.assertFalse(self.match.is_valid(dict(proxy, redirectKeepQuery=True)))


if __name__ == "__main__":
    unittest.main()
