"""The shared redaction cases: the Python scrubber must give the same output as the Rust one.

Every case in `sdks/fixtures/redaction_parity.json` is checked the way the Rust test checks it:
the output equals `expected`, the count equals `count`, a `keep` case comes back unchanged, and
no `absent` value survives anywhere in the output.
"""

from __future__ import annotations

import json
import unittest
from pathlib import Path

from failuremode import EdgeRedactor

FIXTURE = Path(__file__).resolve().parents[2] / "fixtures" / "redaction_parity.json"


def _load_cases():
    with FIXTURE.open(encoding="utf-8") as handle:
        return json.load(handle)["cases"]


class TestRedactionParity(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.cases = _load_cases()
        cls.redactor = EdgeRedactor()

    def test_fixture_has_cases(self) -> None:
        self.assertGreater(len(self.cases), 0)
        self.assertEqual(len({case["id"] for case in self.cases}), len(self.cases))

    def test_every_case_matches_the_rust_scrubber(self) -> None:
        for case in self.cases:
            with self.subTest(case=case["id"]):
                if case["kind"] == "text":
                    out, count, _ = self.redactor.scrub_str(case["input"])
                else:
                    out, count, _ = self.redactor.scrub_value(case["input"])
                # The checks report which case failed, not the values, so a failure stays short.
                self.assertTrue(out == case["expected"], "output differs from expected")
                self.assertEqual(count, case["count"], "secrets_scrubbed differs")
                if case["expect"] == "keep":
                    self.assertTrue(out == case["input"], "a keep case was changed")
                flat = out if isinstance(out, str) else json.dumps(out, ensure_ascii=False)
                for absent in case.get("absent", []):
                    self.assertTrue(absent not in flat, "a value that must be removed survived")


class TestIdentityFields(unittest.TestCase):
    """Who ran the agent is kept; a credential in an identity field is not."""

    def _run(self, user_id: str) -> dict:
        return {
            "id": "run-1",
            "identity": {
                "department_id": "sales",
                "user_id": user_id,
                "host_id": "build-host-7",
                "agent_id": "lead-finder",
                "deployment_mode": "local",
            },
            "started_at": "2026-12-09T12:00:00.000Z",
            "ended_at": "2026-12-09T12:00:01.000Z",
            "status": "ok",
            "spans": [],
            "final_output": "done",
            "attributes": {},
        }

    def test_an_email_used_as_a_user_id_is_kept(self) -> None:
        scrubbed, summary = EdgeRedactor().scrub_run(self._run("carol@example.com"))
        self.assertEqual(scrubbed["identity"]["user_id"], "carol@example.com")
        self.assertEqual(summary["secrets_scrubbed"], 0)

    def test_a_password_written_as_user_password_at_host_is_removed(self) -> None:
        for written, password, kept in [
            ("svc:Tr0ub4dor&3xyz@db.internal", "Tr0ub4dor&3xyz", "svc:[REDACTED:URL_CREDENTIALS]@db.internal"),
            ("admin:hunter2@10.0.0.5:5432", "hunter2", "admin:[REDACTED:URL_CREDENTIALS]@10.0.0.5:5432"),
            ("deploy:Open!Sesame@prod-db.example.com", "Open!Sesame", "deploy:[REDACTED:URL_CREDENTIALS]@prod-db.example.com"),
        ]:
            scrubbed, summary = EdgeRedactor().scrub_run(self._run(written))
            self.assertEqual(scrubbed["identity"]["user_id"], kept)
            self.assertNotIn(password, json.dumps(scrubbed))
            self.assertGreaterEqual(summary["secrets_scrubbed"], 1)
        who = "okta:carol.jones@example.com"
        scrubbed, summary = EdgeRedactor().scrub_run(self._run(who))
        self.assertEqual(scrubbed["identity"]["user_id"], who)
        self.assertEqual(summary["secrets_scrubbed"], 0)

    def test_a_credential_in_an_identity_field_is_scrubbed(self) -> None:
        jwt = (
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9."
            "eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkZha2UgVXNlciJ9."
            "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"
        )
        scrubbed, summary = EdgeRedactor().scrub_run(self._run(jwt))
        self.assertNotIn(jwt, json.dumps(scrubbed))
        self.assertGreaterEqual(summary["secrets_scrubbed"], 1)


if __name__ == "__main__":
    unittest.main()
