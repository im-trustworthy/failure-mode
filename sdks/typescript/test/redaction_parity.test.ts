import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { describe, it } from "node:test";
import { EdgeRedactor } from "../src/index.js";

/**
 * The shared fixture that the Rust, Python and TypeScript scrubbers are all checked against.
 * Every value in it is made up.
 */
interface ParityCase {
  id: string;
  kind: "text" | "json";
  input: unknown;
  expected: unknown;
  count: number;
  expect: "scrub" | "keep";
  absent?: string[];
}

// Compiled tests run from `dist-test/test/`, three folders below `sdks/`.
const FIXTURE = new URL("../../../fixtures/redaction_parity.json", import.meta.url);
const cases = (JSON.parse(readFileSync(FIXTURE, "utf8")) as { cases: ParityCase[] }).cases;

function run(redactor: EdgeRedactor, c: ParityCase): { out: unknown; count: number } {
  if (c.kind === "text") {
    const { value, summary } = redactor.scrubString(c.input as string);
    return { out: value, count: summary.secrets_scrubbed };
  }
  const { value, summary } = redactor.scrubValue(c.input);
  return { out: JSON.parse(JSON.stringify(value)) as unknown, count: summary.secrets_scrubbed };
}

describe("redaction parity fixture", () => {
  const redactor = new EdgeRedactor({ stage: "ingress" });

  it("has cases", () => {
    assert.ok(cases.length > 0);
  });

  for (const c of cases) {
    it(c.id, () => {
      const { out, count } = run(redactor, c);
      assert.deepStrictEqual(out, c.expected, `${c.id}: output differs from the fixture`);
      assert.equal(count, c.count, `${c.id}: secrets_scrubbed differs from the fixture`);
      if (c.expect === "keep") {
        assert.deepStrictEqual(out, c.input, `${c.id}: a value that should be kept was changed`);
      }
      const flat = typeof out === "string" ? out : JSON.stringify(out);
      for (const piece of c.absent ?? []) {
        assert.ok(!flat.includes(piece), `${c.id}: a piece that should be scrubbed is still there`);
      }
    });
  }
});

describe("identity fields", () => {
  const base = {
    id: "run-1",
    started_at: "2026-12-09T12:00:00.000Z",
    ended_at: "2026-12-09T12:00:01.000Z",
    status: "ok" as const,
    spans: [],
    final_output: "done",
    attributes: {},
  };
  const identity = {
    department_id: "sales",
    host_id: "build-host-7",
    agent_id: "lead-finder",
    deployment_mode: "local" as const,
  };

  it("keeps an email address used as a user id, because runs are attributed by it", () => {
    const run = { ...base, identity: { ...identity, user_id: "carol@example.com" } };
    const { run: scrubbed, summary } = new EdgeRedactor().scrubRun(run as never);
    assert.equal(scrubbed.identity.user_id, "carol@example.com");
    assert.equal(summary.secrets_scrubbed, 0);
  });

  it("removes a password written as user:password@host, and keeps a provider-prefixed email", () => {
    for (const [written, password, kept] of [
      ["svc:Tr0ub4dor&3xyz@db.internal", "Tr0ub4dor&3xyz", "svc:[REDACTED:URL_CREDENTIALS]@db.internal"],
      ["admin:hunter2@10.0.0.5:5432", "hunter2", "admin:[REDACTED:URL_CREDENTIALS]@10.0.0.5:5432"],
      ["deploy:Open!Sesame@prod-db.example.com", "Open!Sesame", "deploy:[REDACTED:URL_CREDENTIALS]@prod-db.example.com"],
    ]) {
      const run = { ...base, identity: { ...identity, user_id: written } };
      const { run: scrubbed, summary } = new EdgeRedactor().scrubRun(run as never);
      assert.equal(scrubbed.identity.user_id, kept);
      assert.ok(!JSON.stringify(scrubbed).includes(password));
      assert.ok(summary.secrets_scrubbed >= 1);
    }
    const who = "okta:carol.jones@example.com";
    const run = { ...base, identity: { ...identity, user_id: who } };
    const { run: scrubbed, summary } = new EdgeRedactor().scrubRun(run as never);
    assert.equal(scrubbed.identity.user_id, who);
    assert.equal(summary.secrets_scrubbed, 0);
  });

  it("still scrubs a credential put in an identity field", () => {
    const jwt =
      "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9." +
      "eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkZha2UgVXNlciJ9." +
      "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
    const run = { ...base, identity: { ...identity, user_id: jwt } };
    const { run: scrubbed, summary } = new EdgeRedactor().scrubRun(run as never);
    assert.ok(!JSON.stringify(scrubbed).includes(jwt));
    assert.ok(summary.secrets_scrubbed >= 1);
  });
});
