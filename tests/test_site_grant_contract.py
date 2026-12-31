# /// script
# requires-python = ">=3.9"
# dependencies = ["PyYAML==6.0.3", "jsonschema==4.25.1"]
# ///
"""Static OpenAPI checks for the site grant boundary. No process or credentials required."""
from datetime import datetime, timedelta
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


API = Path(__file__).resolve().parents[1] / "docs" / "10-developer-api"
GRANTS = "/admin/v1/site-grants"
PREVIEW = GRANTS + "/preview"
REVOKE = GRANTS + "/{id}"
STATUS = "/admin/v1/site-status"
SITE_OPERATIONS = {
    (GRANTS, "get"): ("listSiteGrants", {400, 401, 403, 409}),
    (GRANTS, "post"): ("createSiteGrant", {400, 401, 403, 409}),
    (PREVIEW, "post"): ("previewSiteGrant", {400, 401, 403, 409}),
    (REVOKE, "delete"): ("revokeSiteGrant", {400, 401, 403, 404, 409}),
    (STATUS, "get"): ("getSiteStatus", {400, 401}),
}
METHODS = {"get", "put", "post", "delete", "options", "head", "patch", "trace"}


@unittest.skipUnless(Draft202012Validator, "requires the OpenAPI test dependencies")
class SiteGrantContract(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.document = (API / "openapi.yaml").read_text(encoding="utf-8")
        cls.manual = (API / "09-site-grants.md").read_text(encoding="utf-8")
        cls.spec = yaml.safe_load(cls.document)
        cls.root = Draft202012Validator(cls.spec)
        cls.schemas = cls.spec["components"]["schemas"]
        cls.ops = {(path, method): op for path, item in cls.spec["paths"].items()
                   for method, op in item.items() if method in METHODS}
        cls.preview, cls.new, cls.status = [
            json.loads(block) for block in re.findall(r"^```json\n(.*?)^```$", cls.manual, re.M | re.S)
        ]
        cls.site = cls.status["site"]
        cls.grant = dict(id="ab" * 16, listenerId="web-tls", host="shop.example.org",
                         createdBy="publisher", createdAt="2027-01-01T08:00:00.000Z",
                         expiresAt=cls.status["expiresAt"])

    def validator(self, schema):
        if isinstance(schema, str):
            schema = self.schemas[schema]
        return self.root.evolve(schema=schema)

    def response(self, path, method="get", code="200"):
        data = self.ops[path, method]["responses"][code]
        if "$ref" in data:
            data = self.spec["components"]["responses"][data["$ref"].split("/")[-1]]
        return data

    def success(self, path, method="get"):
        result = self.response(path, method)["content"]["application/json"]
        return self.validator(result["schema"])

    def test_each_api_operation_uses_its_own_credential_and_scope(self):
        # Include every operation so an inherited permission cannot let a
        # temporary credential reach an existing global API or vice versa.
        public = {"health", "status", "bootstrap", "login", "startOidc", "callbackOidc", "exchangeOidc"}
        admin = {"listUsers", "saveUser", "deleteUser", "listTokens", "createToken", "rotateToken",
                 "revokeToken", "listSiteGrants", "createSiteGrant", "previewSiteGrant", "revokeSiteGrant"}
        scoped = {
            "metrics:read": {"metrics", "hourlyMetrics", "pluginMetrics", "prometheus"},
            "config:read": {"readConfig", "simulate", "compareSimulation", "preview",
                            "listRevisions", "readRevision", "listCertificates"},
            "audit:read": {"listAudit", "listAuditPage"},
            "config:write": {"publish", "rollback", "getOperation"},
            "certificates:write": {"importCertificate"},
        }
        grants = {name: scope for scope, names in scoped.items() for name in names}
        self.assertEqual(len(self.spec["paths"]), 35)
        self.assertEqual(len(self.ops), 38)
        self.assertCountEqual([op["operationId"] for op in self.ops.values()],
                              public | admin | set(grants) | {"me", "logout", "getSiteStatus"})
        self.assertCountEqual(self.schemas["Scopes"]["items"]["enum"], scoped.keys())
        self.assertCountEqual(self.schemas["TokenKind"]["enum"], ["automation", "mcp", "skill"])
        self.assertCountEqual(self.schemas["Role"]["enum"], ["admin", "operator", "viewer"])
        schemes = self.spec["components"]["securitySchemes"]
        self.assertEqual(set(schemes), {"management", "accessKey", "siteGrant"})
        for scheme in schemes.values():
            self.assertEqual((scheme["type"], scheme["scheme"]), ("http", "bearer"))
        for pair, op in self.ops.items():
            name = op["operationId"]
            with self.subTest(endpoint=pair):
                if name in public:
                    expected = []
                elif name in admin:
                    expected = [{"management": []}]
                elif pair == (STATUS, "get"):
                    expected = [{"siteGrant": []}]
                else:
                    expected = [{"management": []}, {"accessKey": []}]
                self.assertCountEqual(op.get("security", self.spec["security"]), expected)
                if name in grants:
                    self.assertEqual(op["x-access-key-scope"], grants[name])
                else:
                    self.assertNotIn("x-access-key-scope", op)

    def test_paths_reject_query_inputs_and_describe_json_errors_without_caching(self):
        self.assertEqual({k for k in self.ops if k[0].startswith("/admin/v1/site-")}, set(SITE_OPERATIONS))
        for (path, method), (name, errors) in SITE_OPERATIONS.items():
            op = self.ops[path, method]
            self.assertEqual(op["operationId"], name)
            params = self.spec["paths"][path].get("parameters", []) + op.get("parameters", [])
            self.assertEqual([(p["in"], p["name"], p["required"]) for p in params],
                             [("path", "id", True)] if path == REVOKE else [])
            self.assertEqual("requestBody" in op, method == "post")
            self.assertEqual(set(op["responses"]), {"200", "default", *map(str, errors)})
            for code in op["responses"]:
                with self.subTest(path=path, method=method, code=code):
                    data = self.response(path, method, code)
                    self.assertEqual(data["headers"]["Cache-Control"]["schema"]["const"], "no-store")
                    self.assertEqual(data["headers"]["X-Request-Id"]["schema"]["format"], "uuid")
                    self.assertEqual(set(data["content"]), {"application/json"})
                    if code != "200":
                        check = self.validator(data["content"]["application/json"]["schema"])
                        check.validate({"error": "无效"})
                        for value in ({}, {"error": ""}, {"error": "无效", "token": "unexpected"}):
                            self.assertFalse(check.is_valid(value))

    def test_markdown_and_api_examples_agree_and_omit_credentials(self):
        for path, example in [(PREVIEW, self.preview), (GRANTS, self.new)]:
            body = self.ops[path, "post"]["requestBody"]
            self.assertTrue(body["required"])
            payload = body["content"]["application/json"]
            self.assertEqual(payload["example"], example)
            self.validator(payload["schema"]).validate(example)
        media = self.response(STATUS)["content"]["application/json"]
        self.assertEqual(media["example"], self.status)
        self.success(STATUS).validate(self.status)
        self.success(PREVIEW, "post").validate(self.site)
        self.assertEqual(self.site["host"], self.preview["host"].lower().removesuffix("."))
        self.assertEqual(self.site["host"], self.new["host"])
        self.assertEqual(self.new["listenerId"], self.preview["listenerId"])
        self.assertEqual(self.new["baseRevision"], self.preview["baseRevision"])
        self.assertNotRegex(self.document + self.manual, r"gp_site_[0-9A-Fa-f]{64}")
        self.assertNotIn("example", self.response(GRANTS, "post")["content"]["application/json"])

        def utc(value):
            parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
            self.assertEqual(parsed.utcoffset(), timedelta(0))
            return parsed

        cert = self.site["certificate"]
        checked = utc(self.site["checkedAt"])
        self.assertEqual(cert["validNow"], utc(cert["notBefore"]) <= checked < utc(cert["notAfter"]))
        self.assertLess(checked, utc(self.status["expiresAt"]))
        counts = self.site["routes"]
        self.assertEqual(counts["total"], sum(counts[k] for k in ("proxy", "static", "redirect", "aggregate")))
        self.assertLessEqual(counts["canary"], counts["proxy"])
        self.assertLessEqual(counts["exactPath"], counts["total"])

    def test_unsigned_revision_listener_ttl_and_strict_forms(self):
        for path, example in [(PREVIEW, self.preview), (GRANTS, self.new)]:
            payload = self.ops[path, "post"]["requestBody"]["content"]["application/json"]
            check = self.validator(payload["schema"])
            for field in example:
                self.assertFalse(check.is_valid({k: v for k, v in example.items() if k != field}))
            for other in (None, list(example.values()), dict(example, extra=True)):
                self.assertFalse(check.is_valid(other))
            for revision in (0, 2**64 - 1):
                check.validate(dict(example, baseRevision=revision, listenerId="a" * 64))
            for revision in (-1, 2**64, False, "12", 1.5):
                self.assertFalse(check.is_valid(dict(example, baseRevision=revision)))
            for name in ("", ".", "..", "a/b", "a\n", "a" * 65):
                self.assertFalse(check.is_valid(dict(example, listenerId=name)))
            if path == PREVIEW:
                self.assertFalse(check.is_valid(self.new))
            else:
                for ttl in (5, 15, 30, 60):
                    check.validate(dict(example, ttlMinutes=ttl))
                for ttl in (None, False, 0, 1, 10, 14.5, 61, "15"):
                    self.assertFalse(check.is_valid(dict(example, ttlMinutes=ttl)))

    def test_exact_dns_input_and_canonical_output(self):
        longest = "a." * 126 + "b"
        for host in ("localhost", "www2.example.org", "123.site", "0x1f.example", "example.0xg",
                     "shop-internal", "a" * 63 + ".example", longest):
            self.validator("SiteHost").validate(host)
            self.validator("SiteHostInput").validate(host.upper() + ".")
            self.assertFalse(self.validator("SiteHost").is_valid(host.upper() + "."))
        for host in ("", " ", ".example", "s.test..", "foo..test", "a\n", "-test", "test-", "a_b",
                     "a" * 64, longest + "c", longest + "c.", "example:443", "*", "*.x", "[::1]",
                     "127.0.0.1", "127.1.", "0x7f000001", "0x", "x.0X20", "x.0x.", "x.12", "例.test"):
            with self.subTest(host=host):
                self.assertFalse(self.validator("SiteHostInput").is_valid(host))
        for host in ("Shop.example.org", "shop.example.org."):
            self.assertFalse(self.validator("SiteHost").is_valid(host))

    def test_visitor_output_never_accepts_other_fields_or_wrong_certificate_kind(self):
        check = self.success(STATUS)
        check.validate(dict(self.status, site=dict(self.site, protocol="http", port=80, certificate=None)))
        for site in (dict(self.site, protocol="http"), dict(self.site, certificate=None),
                     dict(self.site, protocol="tls"), dict(self.site, checkedAt="2027-01-01T09:00:00+01:00"),
                     dict(self.site, port=0), dict(self.site, port=65536), dict(self.site, listenerId="web"),
                     dict(self.site, routes=dict(self.site["routes"], path="/")),
                     dict(self.site, certificate=dict(self.site["certificate"], issuer="hidden"))):
            self.assertFalse(check.is_valid(dict(self.status, site=site)))
        for field in ("revision", "grants", "token", "metrics", "createdBy", "id"):
            self.assertFalse(check.is_valid(dict(self.status, **{field: "hidden"})))
        for name, sample in (("SiteStatus", self.status), ("Site", self.site),
                             ("SiteRoutes", self.site["routes"]), ("SiteCertificate", self.site["certificate"]),
                             ("SiteGrant", self.grant)):
            self.assertEqual(set(self.schemas[name]["properties"]), set(sample))
            for field in sample:
                self.assertFalse(self.validator(name).is_valid({k: v for k, v in sample.items() if k != field}))
        maximum = self.schemas["Config"]["properties"]["routes"]["maxItems"]
        for key in self.site["routes"]:
            self.assertEqual(self.schemas["SiteRoutes"]["properties"][key]["maximum"], maximum)
            for invalid in (-1, maximum + 1, None):
                self.assertFalse(self.validator("SiteRoutes").is_valid(dict(self.site["routes"], **{key: invalid})))
        self.assertFalse(self.validator("SiteRoutes").is_valid(dict(self.site["routes"], total=0)))

    def test_only_issuance_returns_a_token_and_revocation_requires_the_id(self):
        issue = self.success(GRANTS, "post")
        # Generated dummy value only. The spec and the manual never contain a credential example.
        result = dict(grant=self.grant, site=self.site, token="gp_site_" + "a1" * 32)
        issue.validate(result)
        for token in (self.grant["id"], result["token"][:-1], result["token"] + "a",
                      result["token"].upper(), "gp_site_" + "A" * 64):
            self.assertFalse(issue.is_valid(dict(result, token=token)))
        self.assertFalse(issue.is_valid(dict(site=self.site, grant=self.grant)))
        listing = self.success(GRANTS)
        rows = [dict(self.grant, id=f"{n:032x}") for n in reversed(range(65))]
        listing.validate(dict(revision=0, grants=[]))
        listing.validate(dict(revision=12, grants=rows[:64]))
        self.assertFalse(listing.is_valid(dict(revision=12, grants=rows)))
        self.assertFalse(listing.is_valid(dict(revision=12, grants=[dict(self.grant, token=result["token"])])))
        self.assertFalse(listing.is_valid(dict(revision=12, grants=[], token=result["token"])))
        identifier = self.validator(self.ops[REVOKE, "delete"]["parameters"][0]["schema"])
        identifier.validate(self.grant["id"])
        for invalid in ("a" * 31, "f" * 33, "A" * 32, "z" * 32, "0" * 31 + "\n", result["token"]):
            self.assertFalse(identifier.is_valid(invalid))
        revoked = self.success(REVOKE, "delete")
        revoked.validate({"ok": True})
        self.assertFalse(revoked.is_valid({"ok": False}))


if __name__ == "__main__":
    unittest.main()
