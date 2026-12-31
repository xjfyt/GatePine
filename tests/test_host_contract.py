# /// script
# requires-python = ">=3.9"
# dependencies = ["PyYAML==6.0.3", "jsonschema==4.25.1"]
# ///
"""Check the documented service example and upstream host rules in OpenAPI."""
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
SERVICE = {"id": "catalog", "protocol": "http", "endpoints": [{"host": "192.0.2.40", "port": 9443}]}
NAME = {"mode": "requestName"}
AUTHORITY = {"mode": "requestAuthority"}
LONGEST = "a." * 126 + "b:65535"


@unittest.skipUnless(Draft202012Validator, "requires the OpenAPI test dependencies")
class HostContract(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        spec = yaml.safe_load((DOCS / "10-developer-api/openapi.yaml").read_text(encoding="utf-8"))
        schemas = spec["components"]["schemas"]
        cls.service = Draft202012Validator(spec).evolve(schema=schemas["Service"])
        cls.examples = schemas["HostHeader"]["examples"]

    def test_manual_and_schema_examples(self):
        page = (DOCS / "03-config/01-configuration.md").read_text(encoding="utf-8")
        blocks = re.findall(r"^```json\n(.*?)^```$", page, re.M | re.S)
        example, = [json.loads(block) for block in blocks if '"hostHeader"' in block]
        self.service.validate(example)
        self.assertIn(example["hostHeader"], self.examples)
        self.assertIn(NAME, self.examples)
        self.assertIn(AUTHORITY, self.examples)
        for host in self.examples:
            self.service.validate(dict(SERVICE, hostHeader=host))

    def test_legacy_and_request_name_modes(self):
        self.service.validate(SERVICE)
        self.service.validate(dict(SERVICE, preserveHost=True))
        for protocol in ("http", "https", "h2c"):
            self.service.validate(dict(SERVICE, protocol=protocol, llm=True, preserveHost=False,
                                       hostHeader=NAME, aggregatePaths=[]))
        for update in ({"preserveHost": True}, {"protocol": "tcp"}, {"protocol": "udp"},
                       {"aggregatePaths": ["/items"]}):
            with self.subTest(update=update):
                self.assertFalse(self.service.is_valid(dict(SERVICE, hostHeader=NAME, **update)))

    def test_literal_authority_keeps_the_legacy_contract_separate(self):
        for protocol in ("http", "https", "h2c"):
            self.service.validate(dict(SERVICE, protocol=protocol, hostHeader=AUTHORITY))
        for update in ({"preserveHost": True}, {"protocol": "tcp"}, {"protocol": "udp"},
                       {"aggregatePaths": ["/items"]}):
            with self.subTest(update=update):
                self.assertFalse(self.service.is_valid(dict(SERVICE, hostHeader=AUTHORITY, **update)))
        for host in (dict(AUTHORITY, value="site:80"), dict(AUTHORITY, value=None),
                     dict(AUTHORITY, keepDefaultPort=True), {"mode": "requestauthority"}):
            with self.subTest(host=host):
                self.assertFalse(self.service.is_valid(dict(SERVICE, hostHeader=host)))

    def test_rejects_non_objects_and_unknown_fields(self):
        for host in (None, {}, "requestName", ["requestName"], {"mode": "requestname"},
                     dict(NAME, value="site"), dict(NAME, extra=False), {"mode": "fixed"},
                     {"mode": "fixed", "value": "shop", "unknown": True}):
            with self.subTest(host=host):
                self.assertFalse(self.service.is_valid(dict(SERVICE, hostHeader=host)))

    def test_fixed_host_and_port_boundaries(self):
        def service(value):
            return dict(SERVICE, hostHeader={"mode": "fixed", "value": value})

        for value in ("app_web", "Origin.test:000080", "192.0.2.5:1", "[::1]", "[2001:db8::1]:443", LONGEST):
            self.service.validate(service(value))
        for value in (None, 80, "", "a ", "a\n", "https://shop", "user@shop", "$host", "*.test",
                      "a/b", "a.", "a..b", "-dash", "a-", "a" * 64, "a." * 127 + "b",
                      "::1", "[bad]", "[::1]x", "a:", "a:0", "a:+80", "a:65536", LONGEST + "0"):
            with self.subTest(value=value):
                self.assertFalse(self.service.is_valid(service(value)))


if __name__ == "__main__":
    unittest.main()
