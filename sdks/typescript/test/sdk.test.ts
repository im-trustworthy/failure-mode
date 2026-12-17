import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import http from "node:http";
import { after, before, beforeEach, describe, it } from "node:test";
import {
  BIP39_ENGLISH_WORDS,
  EdgeRedactor,
  FailureModeClient,
  FailureModeError,
  PLACEHOLDER_API_KEY,
  PLACEHOLDER_BEARER_TOKEN,
  PLACEHOLDER_BTC_WIF_KEY,
  PLACEHOLDER_CREDIT_CARD,
  PLACEHOLDER_EMAIL,
  PLACEHOLDER_EVM_PRIVKEY,
  PLACEHOLDER_JWT,
  PLACEHOLDER_PEM_PRIVKEY,
  PLACEHOLDER_RPC_KEY,
  PLACEHOLDER_SEED_PHRASE,
  PLACEHOLDER_SENSITIVE_FIELD,
  PLACEHOLDER_SOLANA_PRIVKEY,
  PLACEHOLDER_SSN,
  PLACEHOLDER_URL_CREDENTIALS,
  createClaudeAgentHooks,
  encodeRunToOtlp,
  formatOperatorCaveat,
  wrapAgent,
  type AnalyzedRun,
  type FleetSummary,
  type MissionContract,
  type RunFeedback,
  type RunReport,
  type SyncFlushReport,
  type UnredactedRun,
  type VerdictStatus,
} from "../src/index.js";
import { clearAnnouncements, describeReportingFailure } from "../src/notices.js";

function makeSampleRunReport(status: VerdictStatus, runId = "550e8400-e29b-41d4-a716-446655440000"): RunReport {
  const badge =
    status === "healthy"
      ? "Verified"
      : status === "caveat"
        ? "Needs review"
        : "Silent Failure Detected";

  return {
    run_id: runId,
    status,
    operator: {
      badge,
      what_happened:
        status === "healthy"
          ? "The agent completed all steps cleanly."
          : "The agent stopped after page 1 and missed remaining records.",
      impact:
        status === "healthy"
          ? "Your results are complete and ready to use."
          : "Only 25 of ~400 records were included in the output.",
      next_step:
        status === "healthy"
          ? "No action needed."
          : 'Re-run with full pagination enabled. Click "Send to Engineering" to escalate.',
    },
    engineering: {
      failure_codes: status === "healthy" ? [] : ["SILENT_PAGINATION_TRUNCATION"],
      severity: status === "healthy" ? "info" : status === "caveat" ? "medium" : "high",
      confidence: 0.94,
      evidence_summary: "Mock evidence summary",
      span_ids: ["span-1"],
      baseline: null,
      tier1_findings: [],
      critic: null,
      redaction_summary: {
        secrets_scrubbed: 0,
        categories: [],
        stages: ["edge", "local_ingress"],
      },
      identity: {
        department_id: "sales",
        user_id: "alice",
        host_id: "macbook-pro",
        agent_id: "lead-finder",
        deployment_mode: "local",
        agent_version: "1.2.3",
        model: "claude-sonnet-4-6",
      },
    },
    generated_at: "2026-12-09T14:00:00.000Z",
  };
}

function makeSampleAnalyzedRun(
  run: UnredactedRun,
  status: VerdictStatus = "healthy",
): AnalyzedRun {
  const edgeSummary = (run.attributes?.["failuremode.edge_redaction"] as
    | { secrets_scrubbed: number; categories: string[]; stages: string[] }
    | undefined) ?? {
    secrets_scrubbed: 0,
    categories: [],
    stages: [],
  };

  return {
    run: {
      ...run,
      redaction_summary: {
        secrets_scrubbed: edgeSummary.secrets_scrubbed,
        categories: [...edgeSummary.categories],
        stages: [...edgeSummary.stages, "local_ingress"],
      },
    },
    tier1: {
      findings: [],
      baseline_snapshot: null,
      should_escalate_to_critic: false,
    },
    critic: null,
    report: makeSampleRunReport(status, run.id),
  };
}

describe("BIP-39 wordlist integrity", () => {
  it("contains the exact official 2048-word BIP-39 English wordlist", () => {
    assert.equal(BIP39_ENGLISH_WORDS.length, 2048);
    const canonical = `${BIP39_ENGLISH_WORDS.join("\n")}\n`;
    const sha256 = createHash("sha256").update(canonical, "utf8").digest("hex");
    assert.equal(
      sha256,
      "2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda",
    );
  });
});

describe("EdgeRedactor zero-leakage scrubbing", () => {
  const redactor = new EdgeRedactor({
    customRules: [
      {
        name: "INTERNAL_TICKET",
        pattern: /ACME-SECRET-\d{6}/g,
        placeholder: "[REDACTED:ACME_SECRET]",
      },
    ],
  });

  it("scrubs PEM keys, RPC URLs, URL credentials, JWTs, Bearer tokens, and API keys", () => {
    const pem =
      "-----BEGIN EC PRIVATE KEY-----\nMHQCAQEEIFakeKeyMaterial1234567890\n-----END EC PRIVATE KEY-----";
    const alchemy = "https://eth-mainnet.g.alchemy.com/v2/AlchSecretKey99887766";
    const infura = "https://mainnet.infura.io/v3/1234567890abcdef1234567890abcdef";
    const quicknode = "https://billowing-sun.quiknode.pro/qnSecretToken1234567890/";
    const queryUrl = "https://api.example.com/v1/data?api_key=supersecret99&token=tok_xyz123";
    const basicAuth = "https://admin:s3cr3tP4ss@db.internal.example.com:5432/prod";
    const jwt =
      "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkFsaWNlIn0.dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const bearer = "Authorization: Bearer opaque_bearer_token_9876543210abcdef";
    const anthropicKey = "sk-ant-api03-abcdef1234567890abcdef1234567890";
    const openaiKey = "sk-proj-abcdef1234567890abcdef1234567890";
    const stripeKey = "sk_live_51AbCdEfGhIjKlMnOpQrStUvWx";
    const ghKey = "ghp_1234567890abcdef1234567890abcdef1234";
    const awsKey = "AKIAIOSFODNN7EXAMPLE";
    const gcpKey = "AIzaSyD-1234567890abcdefghijklmnopqrstu";
    const slackKey = "xoxb-123456789012-123456789012-abcdefghijklmnop";
    const fmKey = "fm_live_abcdef1234567890abcdef";

    assert.equal(redactor.scrubString(pem).value, PLACEHOLDER_PEM_PRIVKEY);
    assert.equal(
      redactor.scrubString(alchemy).value,
      `https://eth-mainnet.g.alchemy.com/v2/${PLACEHOLDER_RPC_KEY}`,
    );
    assert.equal(
      redactor.scrubString(infura).value,
      `https://mainnet.infura.io/v3/${PLACEHOLDER_RPC_KEY}`,
    );
    assert.equal(
      redactor.scrubString(quicknode).value,
      `https://billowing-sun.quiknode.pro/${PLACEHOLDER_RPC_KEY}/`,
    );
    assert.equal(
      redactor.scrubString(queryUrl).value,
      `https://api.example.com/v1/data?api_key=${PLACEHOLDER_RPC_KEY}&token=${PLACEHOLDER_RPC_KEY}`,
    );
    assert.equal(
      redactor.scrubString(basicAuth).value,
      `https://${PLACEHOLDER_URL_CREDENTIALS}@db.internal.example.com:5432/prod`,
    );
    assert.equal(redactor.scrubString(jwt).value, PLACEHOLDER_JWT);
    assert.equal(redactor.scrubString(bearer).value, `Authorization: ${PLACEHOLDER_BEARER_TOKEN}`);

    for (const key of [
      anthropicKey,
      openaiKey,
      stripeKey,
      ghKey,
      awsKey,
      gcpKey,
      slackKey,
      fmKey,
    ]) {
      const res = redactor.scrubString(`key=${key}`);
      assert.equal(res.value, `key=${PLACEHOLDER_API_KEY}`, `failed to redact ${key}`);
    }
  });

  it("scrubs EVM private keys while preserving 40-hex EVM addresses and public hash keys", () => {
    const evmPriv = `0x${"ab".repeat(32)}`;
    const evmAddr = "0x742d35Cc6634C0532925a3b844Bc454e4438f44e";
    const publicTxHash = `0x${"12".repeat(32)}`;
    const publicBlockHash = `0x${"34".repeat(32)}`;

    const payload = {
      wallet_address: evmAddr,
      tx_hash: publicTxHash,
      txHash: publicTxHash,
      transaction_hash: publicTxHash,
      block_hash: publicBlockHash,
      prev_hash: publicBlockHash,
      hash: publicBlockHash,
      "eth.tx_hash": publicTxHash,
      signer_key: evmPriv,
      log: `signed by ${evmAddr} using ${evmPriv}`,
    };

    const { value, summary } = redactor.scrubValue(payload);
    const out = value as Record<string, unknown>;

    assert.equal(out.wallet_address, evmAddr);
    assert.equal(out.tx_hash, publicTxHash);
    assert.equal(out.txHash, publicTxHash);
    assert.equal(out.transaction_hash, publicTxHash);
    assert.equal(out.block_hash, publicBlockHash);
    assert.equal(out.prev_hash, publicBlockHash);
    // A bare "hash" field names a public hash, as it does in the Rust scrubber.
    assert.equal(out.hash, publicBlockHash);
    assert.equal(out["eth.tx_hash"], publicTxHash);
    assert.equal(out.signer_key, PLACEHOLDER_EVM_PRIVKEY);
    assert.equal(out.log, `signed by ${evmAddr} using ${PLACEHOLDER_EVM_PRIVKEY}`);
    assert.ok(summary.categories.includes("EVM_PRIVKEY"));
    assert.equal(summary.secrets_scrubbed, 2);
  });

  it("scrubs Solana 64-byte arrays, BTC WIF keys, and BIP-39 seed phrases without prose false positives", () => {
    const solArray = Array.from({ length: 64 }, (_, i) => (i * 3) % 256);
    const solArrayStr = `[${solArray.join(", ")}]`;
    const btcWif = "5HueCGU8rMjxEXxiPuD5BDku4MkFqeZyd4dZ1jvhTVqvbTLvyTJ";
    const seed12 =
      "abandon ability able about above absent absorb abstract absurd abuse access accident";
    const legacy12 =
      "witch collapse practice feed shame open despair creek road again ice least";
    const prose =
      "The agent completed the customer research workflow and returned 42 leads from the api endpoint.";

    const { value } = redactor.scrubValue({
      solKeypair: solArray,
      solStr: `key=${solArrayStr}`,
      btc: btcWif,
      mnemonic_note: `backup: ${seed12}`,
      legacy_note: legacy12,
      summary: prose,
    });
    const out = value as Record<string, unknown>;

    assert.equal(out.solKeypair, PLACEHOLDER_SOLANA_PRIVKEY);
    assert.equal(out.solStr, `key=${PLACEHOLDER_SOLANA_PRIVKEY}`);
    assert.equal(out.btc, PLACEHOLDER_BTC_WIF_KEY);
    assert.equal(out.mnemonic_note, `backup: ${PLACEHOLDER_SEED_PHRASE}`);
    assert.equal(out.legacy_note, PLACEHOLDER_SEED_PHRASE);
    assert.equal(out.summary, prose);
  });

  it("scrubs PII (email, SSN, Luhn credit cards), sensitive fields, and custom regex rules", () => {
    const { value, summary } = redactor.scrubValue({
      email: "Contact alice.smith@example.com for details",
      ssn: "SSN 123-45-6789",
      cardAfterYear: "Year 2026 4111 1111 1111 1111 approved",
      invalidCard: "4111-1111-1111-1112",
      timestampMs: "1700000000000",
      password: "my-custom-passphrase",
      "http.request.header.authorization": "CustomScheme xyz",
      next_page_token: "cursor_page_2_abc",
      custom: "Ticket ACME-SECRET-123456 opened",
    });
    const out = value as Record<string, unknown>;

    assert.equal(out.email, `Contact ${PLACEHOLDER_EMAIL} for details`);
    assert.equal(out.ssn, `SSN ${PLACEHOLDER_SSN}`);
    assert.equal(out.cardAfterYear, `Year 2026 ${PLACEHOLDER_CREDIT_CARD} approved`);
    assert.equal(out.invalidCard, "4111-1111-1111-1112");
    assert.equal(out.timestampMs, "1700000000000");
    assert.equal(out.password, PLACEHOLDER_SENSITIVE_FIELD);
    assert.equal(out["http.request.header.authorization"], PLACEHOLDER_SENSITIVE_FIELD);
    assert.equal(out.next_page_token, "cursor_page_2_abc");
    assert.equal(out.custom, "Ticket [REDACTED:ACME_SECRET] opened");
    assert.ok(summary.categories.includes("EMAIL"));
    assert.ok(summary.categories.includes("SSN"));
    assert.ok(summary.categories.includes("CREDIT_CARD"));
    assert.ok(summary.categories.includes("SENSITIVE_FIELD"));
    assert.ok(summary.categories.includes("INTERNAL_TICKET"));
  });

  it("scrubRun scrubs all fields, attaches edge summary, preserves original, and leaks zero secrets", () => {
    const secretKey = `0x${"de".repeat(32)}`;
    const seed =
      "abandon ability able about above absent absorb abstract absurd abuse access accident";
    const apiKey = "sk-ant-api03-verysecretvalue1234567890";

    const originalRun: UnredactedRun = {
      id: "550e8400-e29b-41d4-a716-446655440000",
      identity: {
        department_id: "treasury",
        user_id: "bob",
        host_id: "laptop-1",
        agent_id: "wallet-agent",
        deployment_mode: "local",
        model: "claude-sonnet-4-6",
      },
      started_at: "2026-12-09T14:00:00.000Z",
      ended_at: "2026-12-09T14:00:02.000Z",
      status: "ok",
      spans: [
        {
          id: "span-1",
          parent_id: null,
          name: `call ${apiKey}`,
          kind: "tool",
          started_at: "2026-12-09T14:00:00.100Z",
          ended_at: "2026-12-09T14:00:01.000Z",
          status: "error",
          input: { private_key: secretKey, rpc: "https://mainnet.infura.io/v3/deadbeef12345678" },
          output: { seed },
          attributes: { "http.request.header.authorization": "Bearer topsecret_bearer_token_123456" },
          error: {
            message: `failed for alice@example.com with ${apiKey}`,
            code: "ERR_AUTH",
            http_status: 401,
          },
        },
      ],
      final_output: { summary: `Done for bob@example.com`, ticket: "ACME-SECRET-654321" },
      output_item_count: 1,
      token_count: 350,
      mission_override: `Audit wallet using ${seed}`,
      attributes: { note: `key ${secretKey}` },
    };

    const { run: scrubbed, summary } = redactor.scrubRun(originalRun);
    const serialized = JSON.stringify(scrubbed);

    // Zero raw secret leakage.
    assert.ok(!serialized.includes(secretKey));
    assert.ok(!serialized.includes(seed));
    assert.ok(!serialized.includes(apiKey));
    assert.ok(!serialized.includes("deadbeef12345678"));
    assert.ok(!serialized.includes("topsecret_bearer_token_123456"));
    assert.ok(!serialized.includes("alice@example.com"));
    assert.ok(!serialized.includes("bob@example.com"));
    assert.ok(!serialized.includes("ACME-SECRET-654321"));

    // Edge summary recorded in attributes.
    assert.deepEqual(summary.stages, ["edge"]);
    assert.ok(summary.secrets_scrubbed >= 9);
    assert.deepEqual(scrubbed.attributes["failuremode.edge_redaction"], summary);

    // Original input run was not mutated.
    assert.equal(originalRun.attributes["failuremode.edge_redaction"], undefined);
    assert.equal(originalRun.mission_override, `Audit wallet using ${seed}`);

    // Idempotency: scrubbing an already-scrubbed run yields 0 additional secrets scrubbed.
    const secondPass = redactor.scrubRun(scrubbed);
    assert.equal(secondPass.summary.secrets_scrubbed, 0);
  });
});

describe("OTLP/HTTP GenAI serializer", () => {
  it("encodes exact resource attributes, root span, child spans, and OTLP status expected by fm-core::otlp", () => {
    const run: UnredactedRun = {
      id: "550e8400-e29b-41d4-a716-446655440000",
      identity: {
        department_id: "sales",
        user_id: "alice",
        host_id: "workstation-1",
        agent_id: "lead-finder",
        deployment_mode: "cloud",
        agent_version: "2.1.0",
        model: "claude-sonnet-4-6",
      },
      started_at: "2026-12-09T14:00:00.000Z",
      ended_at: "2026-12-09T14:00:05.000Z",
      status: "ok",
      spans: [
        {
          id: "0123456789abcdef",
          parent_id: null,
          name: "crm.search_leads",
          kind: "tool",
          started_at: "2026-12-09T14:00:01.000Z",
          ended_at: "2026-12-09T14:00:02.500Z",
          status: "error",
          input: { query: "fintech", page: 2 },
          output: { items: [], next_cursor: "abc" },
          attributes: { "http.response.status_code": 429 },
          error: {
            message: "rate limited",
            code: "RATE_LIMIT",
            http_status: 429,
          },
        },
        {
          id: "fedcba9876543210",
          parent_id: null,
          name: "llm.claude",
          kind: "llm",
          started_at: "2026-12-09T14:00:03.000Z",
          ended_at: "2026-12-09T14:00:04.000Z",
          status: "ok",
          input: "Summarize leads",
          output: "Found 25 leads",
          attributes: { "gen_ai.usage.output_tokens": 128 },
          error: null,
        },
      ],
      final_output: { leads: [{ id: 1 }] },
      output_item_count: 1,
      token_count: 128,
      mission_override: "Collect all fintech leads",
      attributes: { env: "prod" },
    };

    const otlp = encodeRunToOtlp(run) as {
      resourceSpans: Array<{
        resource: { attributes: Array<{ key: string; value: Record<string, unknown> }> };
        scopeSpans: Array<{
          scope: { name: string; version: string };
          spans: Array<{
            traceId: string;
            spanId: string;
            parentSpanId?: string;
            name: string;
            startTimeUnixNano: string;
            endTimeUnixNano: string;
            attributes: Array<{ key: string; value: Record<string, unknown> }>;
            status?: { code: number; message?: string };
          }>;
        }>;
      }>;
    };

    assert.equal(otlp.resourceSpans.length, 1);
    const rs = otlp.resourceSpans[0];
    const resMap = new Map(rs.resource.attributes.map((kv) => [kv.key, kv.value]));

    assert.deepEqual(resMap.get("failuremode.department_id"), { stringValue: "sales" });
    assert.deepEqual(resMap.get("failuremode.user_id"), { stringValue: "alice" });
    assert.deepEqual(resMap.get("failuremode.host_id"), { stringValue: "workstation-1" });
    assert.deepEqual(resMap.get("failuremode.agent_id"), { stringValue: "lead-finder" });
    assert.deepEqual(resMap.get("failuremode.deployment_mode"), { stringValue: "cloud" });
    assert.deepEqual(resMap.get("failuremode.agent_version"), { stringValue: "2.1.0" });
    assert.deepEqual(resMap.get("gen_ai.request.model"), { stringValue: "claude-sonnet-4-6" });
    assert.deepEqual(resMap.get("service.name"), { stringValue: "lead-finder" });
    assert.deepEqual(resMap.get("env"), { stringValue: "prod" });

    const spans = rs.scopeSpans[0].spans;
    assert.equal(spans.length, 3);

    const root = spans[0];
    assert.equal(root.traceId, "550e8400e29b41d4a716446655440000");
    assert.equal(root.parentSpanId, undefined);
    assert.equal(root.spanId.length, 16);
    assert.match(root.startTimeUnixNano, /^\d+$/);
    assert.match(root.endTimeUnixNano, /^\d+$/);
    assert.deepEqual(root.status, { code: 1 });

    const rootAttrs = new Map(root.attributes.map((kv) => [kv.key, kv.value]));
    assert.deepEqual(rootAttrs.get("gen_ai.operation.name"), { stringValue: "invoke_agent" });
    assert.deepEqual(rootAttrs.get("failuremode.run_status"), { stringValue: "ok" });
    assert.deepEqual(rootAttrs.get("failuremode.output_item_count"), { intValue: "1" });
    assert.deepEqual(rootAttrs.get("failuremode.mission"), {
      stringValue: "Collect all fintech leads",
    });
    assert.deepEqual(rootAttrs.get("failuremode.final_output"), {
      stringValue: JSON.stringify({ leads: [{ id: 1 }] }),
    });
    // Avoids double-counting because child LLM span already reports tokens.
    assert.equal(rootAttrs.get("gen_ai.usage.output_tokens"), undefined);

    const toolSpan = spans[1];
    assert.equal(toolSpan.traceId, root.traceId);
    assert.equal(toolSpan.spanId, "0123456789abcdef");
    assert.equal(toolSpan.parentSpanId, root.spanId);
    assert.deepEqual(toolSpan.status, { code: 2, message: "rate limited" });

    const toolAttrs = new Map(toolSpan.attributes.map((kv) => [kv.key, kv.value]));
    assert.deepEqual(toolAttrs.get("gen_ai.operation.name"), { stringValue: "execute_tool" });
    assert.deepEqual(toolAttrs.get("gen_ai.tool.name"), { stringValue: "crm.search_leads" });
    assert.deepEqual(toolAttrs.get("gen_ai.tool.call.arguments"), {
      stringValue: JSON.stringify({ query: "fintech", page: 2 }),
    });
    assert.deepEqual(toolAttrs.get("gen_ai.tool.call.result"), {
      stringValue: JSON.stringify({ items: [], next_cursor: "abc" }),
    });
    assert.deepEqual(toolAttrs.get("http.response.status_code"), { intValue: "429" });

    const llmSpan = spans[2];
    const llmAttrs = new Map(llmSpan.attributes.map((kv) => [kv.key, kv.value]));
    assert.deepEqual(llmAttrs.get("gen_ai.operation.name"), { stringValue: "chat" });
    assert.deepEqual(llmAttrs.get("gen_ai.usage.output_tokens"), { intValue: "128" });
    assert.deepEqual(llmSpan.status, { code: 1 });
  });

  it("emits gen_ai.usage.output_tokens on root span when child spans do not report tokens", () => {
    const run: UnredactedRun = {
      id: "custom-non-uuid-run-id",
      identity: {
        department_id: "ops",
        user_id: "u1",
        host_id: "h1",
        agent_id: "ops-bot",
        deployment_mode: "local",
      },
      started_at: "2026-12-09T14:00:00.000Z",
      ended_at: "2026-12-09T14:00:01.000Z",
      status: "error",
      spans: [],
      final_output: "failed",
      token_count: 512,
      attributes: {},
    };

    const otlp = encodeRunToOtlp(run) as {
      resourceSpans: Array<{
        scopeSpans: Array<{
          spans: Array<{
            traceId: string;
            attributes: Array<{ key: string; value: Record<string, unknown> }>;
            status?: { code: number; message?: string };
          }>;
        }>;
      }>;
    };

    const root = otlp.resourceSpans[0].scopeSpans[0].spans[0];
    assert.match(root.traceId, /^[0-9a-f]{32}$/);
    const rootAttrs = new Map(root.attributes.map((kv) => [kv.key, kv.value]));
    assert.deepEqual(rootAttrs.get("gen_ai.usage.output_tokens"), { intValue: "512" });
    assert.equal(root.status?.code, 2);
  });
});

describe("Target auto-resolution", () => {
  const envKeys = [
    "FAILUREMODE_HUB_URL",
    "FAILUREMODE_LOCAL_URL",
    "FAILUREMODE_ENDPOINT",
    "FAILUREMODE_URL",
  ] as const;

  function withEnv(
    overrides: Partial<Record<(typeof envKeys)[number], string | undefined>>,
    fn: () => void,
  ): void {
    const saved: Record<string, string | undefined> = {};
    for (const key of envKeys) {
      saved[key] = process.env[key];
      delete process.env[key];
    }
    for (const [k, v] of Object.entries(overrides)) {
      if (v !== undefined) {
        process.env[k] = v;
      }
    }
    try {
      fn();
    } finally {
      for (const key of envKeys) {
        if (saved[key] === undefined) {
          delete process.env[key];
        } else {
          process.env[key] = saved[key];
        }
      }
    }
  }

  it("defaults to http://127.0.0.1:4318 and local deployment mode", () => {
    withEnv({}, () => {
      const client = new FailureModeClient({ agentId: "demo-agent" });
      assert.deepEqual(client.resolveTarget(), {
        endpoint: "http://127.0.0.1:4318",
        deploymentMode: "local",
      });
    });
  });

  it("resolves FAILUREMODE_LOCAL_URL and FAILUREMODE_ENDPOINT as local", () => {
    withEnv({ FAILUREMODE_LOCAL_URL: "http://127.0.0.1:5000/" }, () => {
      const client = new FailureModeClient({ agentId: "demo-agent" });
      assert.deepEqual(client.resolveTarget(), {
        endpoint: "http://127.0.0.1:5000",
        deploymentMode: "local",
      });
    });

    withEnv({ FAILUREMODE_ENDPOINT: "http://localhost:8080/" }, () => {
      const client = new FailureModeClient({ agentId: "demo-agent" });
      assert.deepEqual(client.resolveTarget(), {
        endpoint: "http://localhost:8080",
        deploymentMode: "local",
      });
    });
  });

  it("reads FAILUREMODE_URL too, as the Python SDK does, after FAILUREMODE_LOCAL_URL", () => {
    withEnv({ FAILUREMODE_URL: "http://127.0.0.1:4400/" }, () => {
      const client = new FailureModeClient({ agentId: "demo-agent" });
      assert.deepEqual(client.resolveTarget(), {
        endpoint: "http://127.0.0.1:4400",
        deploymentMode: "local",
      });
    });
    withEnv(
      { FAILUREMODE_URL: "http://127.0.0.1:4400", FAILUREMODE_LOCAL_URL: "http://127.0.0.1:5000" },
      () => {
        const client = new FailureModeClient({ agentId: "demo-agent" });
        assert.equal(client.resolveTarget().endpoint, "http://127.0.0.1:5000");
      },
    );
  });

  it("resolves FAILUREMODE_HUB_URL with precedence over local and infers cloud mode", () => {
    withEnv(
      {
        FAILUREMODE_HUB_URL: "https://hub.internal.corp/",
        FAILUREMODE_LOCAL_URL: "http://127.0.0.1:4318",
      },
      () => {
        const client = new FailureModeClient({ agentId: "demo-agent" });
        assert.deepEqual(client.resolveTarget(), {
          endpoint: "https://hub.internal.corp",
          deploymentMode: "cloud",
        });
      },
    );
  });

  it("prefers explicit config.endpoint over all env vars", () => {
    withEnv(
      {
        FAILUREMODE_HUB_URL: "https://hub.internal.corp",
        FAILUREMODE_LOCAL_URL: "http://127.0.0.1:4318",
      },
      () => {
        const client = new FailureModeClient({
          agentId: "demo-agent",
          endpoint: "http://127.0.0.1:9999/",
        });
        assert.deepEqual(client.resolveTarget(), {
          endpoint: "http://127.0.0.1:9999",
          deploymentMode: "local",
        });

        const explicitCloud = new FailureModeClient({
          agentId: "demo-agent",
          endpoint: "https://custom.hub/",
          deploymentMode: "cloud",
        });
        assert.deepEqual(explicitCloud.resolveTarget(), {
          endpoint: "https://custom.hub",
          deploymentMode: "cloud",
        });
      },
    );
  });
});

describe("formatOperatorCaveat", () => {
  it("renders crisp banners for healthy, caveat, and silent_failure", () => {
    const healthy = formatOperatorCaveat(makeSampleRunReport("healthy"), { color: false });
    assert.ok(healthy.includes("[VERIFIED]"));
    assert.ok(healthy.includes("What happened:"));
    assert.ok(healthy.includes("Impact:"));
    assert.ok(healthy.includes("Next step:"));
    assert.ok(healthy.includes("Run ID:"));
    assert.ok(!healthy.includes("\x1b["));

    const caveat = formatOperatorCaveat(makeSampleRunReport("caveat"), {
      color: false,
      includeRunId: false,
    });
    assert.ok(caveat.includes("[NEEDS REVIEW]"));
    assert.ok(!caveat.includes("Run ID:"));

    const failure = formatOperatorCaveat(makeSampleRunReport("silent_failure"), { color: false });
    assert.ok(failure.includes("[SILENT FAILURE DETECTED]"));
    assert.ok(failure.includes("Only 25 of ~400 records"));
  });

  it("supports ANSI color and respects NO_COLOR", () => {
    const prevNoColor = process.env.NO_COLOR;
    delete process.env.NO_COLOR;

    try {
      const colored = formatOperatorCaveat(makeSampleRunReport("silent_failure"), { color: true });
      assert.ok(colored.includes("\x1b["));

      process.env.NO_COLOR = "1";
      const suppressed = formatOperatorCaveat(makeSampleRunReport("silent_failure"), {
        color: true,
      });
      assert.ok(!suppressed.includes("\x1b["));
    } finally {
      if (prevNoColor === undefined) {
        delete process.env.NO_COLOR;
      } else {
        process.env.NO_COLOR = prevNoColor;
      }
    }
  });
});

describe("End-to-end FailureModeClient against mock HTTP server", () => {
  interface CapturedRequest {
    method: string;
    url: string;
    headers: http.IncomingHttpHeaders;
    bodyText: string;
    bodyJson: unknown;
  }

  let server: http.Server;
  let baseUrl: string;
  let captured: CapturedRequest[] = [];
  let nextVerdictStatus: VerdictStatus = "healthy";

  before(async () => {
    server = http.createServer((req, res) => {
      const chunks: Buffer[] = [];
      req.on("data", (chunk: Buffer) => chunks.push(chunk));
      req.on("end", () => {
        const bodyText = Buffer.concat(chunks).toString("utf8");
        let bodyJson: unknown = undefined;
        if (bodyText.trim().length > 0) {
          try {
            bodyJson = JSON.parse(bodyText);
          } catch {
            bodyJson = undefined;
          }
        }

        const url = req.url ?? "/";
        captured.push({
          method: req.method ?? "GET",
          url,
          headers: req.headers,
          bodyText,
          bodyJson,
        });

        const parsedUrl = new URL(url, "http://127.0.0.1");
        const pathname = parsedUrl.pathname;

        if (req.method === "GET" && pathname === "/healthz") {
          res.writeHead(200, { "Content-Type": "application/json" });
          res.end(
            JSON.stringify({
              status: "ok",
              mode: "local",
              version: "0.1.0",
              sync_enabled: false,
              critic_provider: "deterministic",
              auth_required: false,
            }),
          );
          return;
        }

        if (req.method === "POST" && pathname === "/v1/runs") {
          const run = bodyJson as UnredactedRun;
          const analyzed = makeSampleAnalyzedRun(run, nextVerdictStatus);
          res.writeHead(201, { "Content-Type": "application/json" });
          res.end(JSON.stringify(analyzed));
          return;
        }

        if (req.method === "POST" && pathname === "/v1/traces") {
          const runStub: UnredactedRun = {
            id: "550e8400-e29b-41d4-a716-446655440000",
            identity: {
              department_id: "sales",
              user_id: "alice",
              host_id: "macbook",
              agent_id: "lead-finder",
              deployment_mode: "local",
            },
            started_at: "2026-12-09T14:00:00.000Z",
            ended_at: "2026-12-09T14:00:01.000Z",
            status: "ok",
            spans: [],
            final_output: { ok: true },
            attributes: {},
          };
          const analyzed = makeSampleAnalyzedRun(runStub, nextVerdictStatus);
          res.writeHead(200, { "Content-Type": "application/json" });
          res.end(JSON.stringify({ accepted: 1, runs: [analyzed] }));
          return;
        }

        if (req.method === "PUT" && pathname.startsWith("/v1/contracts/")) {
          const contract = bodyJson as MissionContract;
          res.writeHead(200, { "Content-Type": "application/json" });
          res.end(JSON.stringify(contract));
          return;
        }

        if (req.method === "POST" && /^\/v1\/runs\/[^/]+\/feedback$/.test(pathname)) {
          const runId = pathname.split("/")[3];
          const fbReq = bodyJson as { kind: RunFeedback["kind"]; note?: string; actor?: string };
          const fb: RunFeedback = {
            run_id: runId,
            kind: fbReq.kind,
            note: fbReq.note ?? null,
            actor: fbReq.actor ?? "operator",
            created_at: "2026-12-09T14:05:00.000Z",
          };
          res.writeHead(201, { "Content-Type": "application/json" });
          res.end(JSON.stringify(fb));
          return;
        }

        if (req.method === "GET" && /^\/v1\/runs\/[^/]+\/report$/.test(pathname)) {
          const runId = pathname.split("/")[3];
          const fmt = parsedUrl.searchParams.get("format") ?? "json";
          const report = makeSampleRunReport("caveat", runId);
          if (fmt === "markdown") {
            res.writeHead(200, { "Content-Type": "text/markdown; charset=utf-8" });
            res.end("## Status: Needs review\n");
            return;
          }
          if (fmt === "cli") {
            res.writeHead(200, { "Content-Type": "text/plain; charset=utf-8" });
            res.end(formatOperatorCaveat(report, { color: false }));
            return;
          }
          res.writeHead(200, { "Content-Type": "application/json" });
          res.end(JSON.stringify(report));
          return;
        }

        if (req.method === "GET" && pathname === "/v1/fleet/summary") {
          const summary: FleetSummary = {
            total_runs: 12,
            healthy_runs: 10,
            caveat_runs: 1,
            silent_failure_runs: 1,
            total_secrets_scrubbed: 4,
            unique_agents: 2,
            unique_hosts: 1,
            local_runs: 12,
            cloud_runs: 0,
            hub_synced_runs: 0,
            top_failure_codes: [{ code: "SILENT_PAGINATION_TRUNCATION", count: 2 }],
            agents: [],
          };
          res.writeHead(200, { "Content-Type": "application/json" });
          res.end(JSON.stringify(summary));
          return;
        }

        if (req.method === "POST" && pathname === "/v1/sync/trigger") {
          const syncReport: SyncFlushReport = { attempted: 3, synced: 3, failed: 0 };
          res.writeHead(200, { "Content-Type": "application/json" });
          res.end(JSON.stringify(syncReport));
          return;
        }

        res.writeHead(404, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ error: "not found" }));
      });
    });

    await new Promise<void>((resolve) => {
      server.listen(0, "127.0.0.1", () => resolve());
    });
    const addr = server.address();
    assert.ok(addr && typeof addr === "object");
    baseUrl = `http://127.0.0.1:${addr.port}`;
  });

  after(async () => {
    await new Promise<void>((resolve, reject) => {
      server.close((err) => (err ? reject(err) : resolve()));
    });
  });

  it("submits native /v1/runs with auth header, edge pre-redaction, and prints operator caveat on non-healthy", async () => {
    captured = [];
    nextVerdictStatus = "silent_failure";
    const printedBanners: string[] = [];

    const client = new FailureModeClient({
      agentId: "lead-finder",
      departmentId: "sales",
      userId: "alice",
      hostId: "macbook",
      model: "claude-sonnet-4-6",
      endpoint: baseUrl,
      apiKey: "fm_live_testkey1234567890",
      printOperatorCaveat: true,
      caveatWriter: (banner) => printedBanners.push(banner),
    });

    const tracker = client.startRun({
      missionOverride: "Find 100 fintech leads",
      attributes: { campaign: "q4" },
    });

    const secretEvmKey = `0x${"ff".repeat(32)}`;
    const toolOut = await tracker.traceTool(
      "crm.search",
      { query: "fintech", secret: secretEvmKey },
      async () => ({ items: [{ id: 1, email: "ceo@acme.io" }], has_more: true }),
      { "http.response.status_code": 200 },
    );
    assert.equal(toolOut.items.length, 1);

    tracker.recordLlmCall({
      model: "claude-sonnet-4-6",
      prompt: "Summarize leads",
      completion: "Returned 1 lead",
      inputTokens: 100,
      outputTokens: 50,
    });
    tracker.setOutputItemCount(1).setAttribute("source", "unit-test");

    const result = await tracker.finish({ items: toolOut.items });
    assert.equal(result.status, "silent_failure");
    assert.equal(result.transport, "native");
    assert.ok(result.edge_redaction);
    assert.ok(result.edge_redaction.secrets_scrubbed >= 2);
    assert.equal(printedBanners.length, 1);
    assert.ok(printedBanners[0].includes("[SILENT FAILURE DETECTED]"));
    // A local companion's button is "Flag for follow-up", so the banner says that.
    assert.ok(printedBanners[0].includes('Click "Flag for follow-up" to escalate.'), printedBanners[0]);
    assert.ok(!printedBanners[0].includes("Send to Engineering"), printedBanners[0]);

    assert.equal(captured.length, 1);
    const req = captured[0];
    assert.equal(req.method, "POST");
    assert.equal(req.url, "/v1/runs");
    assert.equal(req.headers.authorization, "Bearer fm_live_testkey1234567890");

    // Verify raw secrets never touched the wire.
    assert.ok(!req.bodyText.includes(secretEvmKey));
    assert.ok(!req.bodyText.includes("ceo@acme.io"));

    const wireRun = req.bodyJson as UnredactedRun;
    assert.equal(wireRun.spans.length, 2);
    assert.equal(wireRun.token_count, 150);
    assert.equal(wireRun.output_item_count, 1);
    assert.ok(wireRun.attributes["failuremode.edge_redaction"]);
  });

  it("submits OTLP /v1/traces when transport is otlp", async () => {
    captured = [];
    nextVerdictStatus = "healthy";

    const client = new FailureModeClient({
      agentId: "lead-finder",
      departmentId: "sales",
      endpoint: baseUrl,
      transport: "otlp",
    });

    const tracker = client.startRun();
    await tracker.traceTool("search", { q: "test" }, async () => ["a", "b"]);
    const result = await tracker.finish(["a", "b"]);

    assert.equal(result.transport, "otlp");
    assert.equal(result.status, "healthy");
    assert.equal(captured.length, 1);
    assert.equal(captured[0].url, "/v1/traces");

    const payload = captured[0].bodyJson as { resourceSpans?: unknown[] };
    assert.ok(Array.isArray(payload.resourceSpans));
    assert.equal(payload.resourceSpans.length, 1);
  });

  it("wrapAgent wraps async agent functions and records traceTool failures cleanly", async () => {
    captured = [];
    nextVerdictStatus = "caveat";

    const client = new FailureModeClient({
      agentId: "research-agent",
      departmentId: "research",
      endpoint: baseUrl,
    });

    const runResearch = wrapAgent(
      client,
      async (topic: string, tracker) => {
        const docs = await tracker.traceTool("web.search", { topic }, async () => [
          { title: "Doc 1" },
          { title: "Doc 2" },
        ]);
        await assert.rejects(
          () =>
            tracker.traceTool("web.fetch", { url: "https://blocked.example" }, async () => {
              const err = Object.assign(new Error("Too Many Requests"), {
                status: 429,
                code: "HTTP_429",
              });
              throw err;
            }),
          /Too Many Requests/,
        );
        return { topic, docs };
      },
      {
        missionOverride: "Gather docs on topic",
        extractOutputItemCount: (out) => out.docs.length,
      },
    );

    const { output, analysis } = await runResearch("silent failures");
    assert.equal(output.docs.length, 2);
    assert.ok(analysis, "analysis is present when FailureMode is reachable");
    assert.equal(analysis.status, "caveat");

    const wireRun = captured[0].bodyJson as UnredactedRun;
    assert.equal(wireRun.output_item_count, 2);
    assert.equal(wireRun.spans.length, 2);
    assert.equal(wireRun.spans[1].status, "error");
    assert.equal(wireRun.spans[1].error?.http_status, 429);
    assert.equal(wireRun.spans[1].error?.code, "HTTP_429");
    assert.equal(wireRun.spans[1].attributes["http.response.status_code"], 429);

    // Verify wrapAgent reports status="error" and rethrows when the agent fails.
    captured = [];
    const failingAgent = client.wrapAgent(async () => {
      throw new Error("boom");
    });
    await assert.rejects(() => failingAgent(undefined), /boom/);
    assert.equal(captured.length, 1);
    assert.equal((captured[0].bodyJson as UnredactedRun).status, "error");
  });

  it("wrapAgent fails open by default: a reporting failure returns the output with analysis null", async () => {
    const unreachable: typeof globalThis.fetch = async () => {
      throw new TypeError("fetch failed: connect ECONNREFUSED");
    };
    const downClient = new FailureModeClient({
      agentId: "research-agent",
      endpoint: "http://127.0.0.1:1",
      fetch: unreachable,
    });

    // Default (failOpen omitted): the agent's output survives a down daemon.
    const tolerant = downClient.wrapAgent(async (topic: string) => ({ topic, docs: [1, 2, 3] }));
    const tolerantResult = await tolerant("silent failures");
    assert.deepEqual(tolerantResult.output, { topic: "silent failures", docs: [1, 2, 3] });
    assert.equal(tolerantResult.analysis, null);
    // @ts-expect-error analysis is `RunFinishResult | null` unless `failOpen: false` is passed.
    const uncheckedStatus = (): unknown => tolerantResult.analysis.status;
    assert.throws(uncheckedStatus, TypeError);

    // Explicit `failOpen: true` behaves the same through the standalone helper.
    const explicit = wrapAgent(downClient, async () => "done", { failOpen: true });
    assert.deepEqual(await explicit(undefined), {
      output: "done",
      analysis: null,
      recorded: false,
      paused: false,
      queued: false,
    });

    // An HTTP error from FailureMode is a reporting failure too.
    const erroring: typeof globalThis.fetch = async () =>
      new Response("upstream exploded", { status: 503 });
    const erroringClient = new FailureModeClient({
      agentId: "research-agent",
      endpoint: "http://127.0.0.1:1",
      fetch: erroring,
    });
    const viaHttpError = await erroringClient.wrapAgent(async () => 42)(undefined);
    assert.deepEqual(viaHttpError, {
      output: 42,
      analysis: null,
      recorded: false,
      paused: false,
      queued: false,
    });

    // The agent's own exception is always rethrown unchanged, even when reporting it fails.
    const failing = downClient.wrapAgent(async () => {
      throw new Error("agent boom");
    });
    await assert.rejects(() => failing(undefined), /agent boom/);
  });

  it("wrapAgent with failOpen false stays strict: reporting failures throw and analysis is non-null", async () => {
    captured = [];
    nextVerdictStatus = "healthy";

    // Reachable server: the strict overload types `analysis` as non-null (no check needed).
    const upClient = new FailureModeClient({
      agentId: "research-agent",
      departmentId: "research",
      endpoint: baseUrl,
    });
    const strict = upClient.wrapAgent(async (n: number) => n * 2, { failOpen: false });
    const strictResult = await strict(21);
    assert.equal(strictResult.output, 42);
    assert.equal(strictResult.analysis.status, "healthy");
    assert.equal(captured.length, 1);
    assert.equal((captured[0].bodyJson as UnredactedRun).status, "ok");

    const unreachable: typeof globalThis.fetch = async () => {
      throw new TypeError("fetch failed: connect ECONNREFUSED");
    };
    let attempts = 0;
    const countingUnreachable: typeof globalThis.fetch = async (...args) => {
      attempts += 1;
      return unreachable(...args);
    };

    // Per-call `failOpen: false` overrides the client's fail-open default.
    const downClient = new FailureModeClient({
      agentId: "research-agent",
      endpoint: "http://127.0.0.1:1",
      fetch: countingUnreachable,
    });
    const strictDown = downClient.wrapAgent(async () => "done", { failOpen: false });
    await assert.rejects(() => strictDown(undefined), /fetch failed/);
    // A successful run is reported once; it is not re-sent as an errored run.
    assert.equal(attempts, 1);

    // Client-level `failOpen: false` is inherited by wrapAgent...
    const strictClient = new FailureModeClient({
      agentId: "research-agent",
      endpoint: "http://127.0.0.1:1",
      fetch: unreachable,
      failOpen: false,
    });
    await assert.rejects(() => strictClient.wrapAgent(async () => "done")(undefined), /fetch failed/);
    // ...and a per-call `failOpen: true` overrides it back.
    const overridden = await strictClient.wrapAgent(async () => "done", { failOpen: true })(undefined);
    assert.deepEqual(overridden, {
      output: "done",
      analysis: null,
      recorded: false,
      paused: false,
      queued: false,
    });

    // The agent's own exception still wins in strict mode.
    const failing = strictClient.wrapAgent(async () => {
      throw new Error("agent boom");
    });
    await assert.rejects(() => failing(undefined), /agent boom/);

    // `submitRun` / `finish` stay strict regardless of the client's fail-open default.
    await assert.rejects(() => downClient.startRun().finish({ ok: true }), /fetch failed/);
  });

  it("respects printOperatorCaveat and printVerifiedCaveat flags on healthy runs", async () => {
    nextVerdictStatus = "healthy";
    const silentBanners: string[] = [];
    const quietClient = new FailureModeClient({
      agentId: "quiet-agent",
      endpoint: baseUrl,
      printOperatorCaveat: true,
      printVerifiedCaveat: false,
      caveatWriter: (b) => silentBanners.push(b),
    });
    await quietClient.startRun().finish({ ok: true });
    assert.equal(silentBanners.length, 0);

    const verboseBanners: string[] = [];
    const verboseClient = new FailureModeClient({
      agentId: "verbose-agent",
      endpoint: baseUrl,
      printOperatorCaveat: true,
      printVerifiedCaveat: true,
      caveatWriter: (b) => verboseBanners.push(b),
    });
    await verboseClient.startRun().finish({ ok: true });
    assert.equal(verboseBanners.length, 1);
    assert.ok(verboseBanners[0].includes("[VERIFIED]"));
  });

  it("createClaudeAgentHooks records PreToolUse, PostToolUse, and PostToolUseFailure spans", async () => {
    captured = [];
    nextVerdictStatus = "healthy";

    const client = new FailureModeClient({
      agentId: "claude-code-agent",
      departmentId: "eng",
      endpoint: baseUrl,
    });

    const tracker = client.startRun();
    const hooks = createClaudeAgentHooks(tracker);

    await hooks.PreToolUse(
      { tool_name: "crm.list", tool_input: { page: 1 } },
      "toolu_01",
    );
    await hooks.PostToolUse(
      { tool_name: "crm.list", tool_response: { count: 25, has_more: true } },
      "toolu_01",
    );

    await hooks.PreToolUse(
      { tool_name: "crm.list", tool_input: { page: 2 } },
      "toolu_02",
    );
    await hooks.PostToolUseFailure(
      {
        tool_name: "crm.list",
        error: { message: "Upstream timeout", status: 504, code: "ETIMEDOUT" },
      },
      "toolu_02",
    );

    await tracker.finish({ count: 25 });

    const wireRun = captured[0].bodyJson as UnredactedRun;
    assert.equal(wireRun.spans.length, 2);

    assert.equal(wireRun.spans[0].name, "crm.list");
    assert.equal(wireRun.spans[0].kind, "tool");
    assert.equal(wireRun.spans[0].status, "ok");
    assert.deepEqual(wireRun.spans[0].input, { page: 1 });
    assert.deepEqual(wireRun.spans[0].output, { count: 25, has_more: true });
    assert.equal(wireRun.spans[0].attributes["claude.tool_use_id"], "toolu_01");

    assert.equal(wireRun.spans[1].name, "crm.list");
    assert.equal(wireRun.spans[1].status, "error");
    assert.deepEqual(wireRun.spans[1].input, { page: 2 });
    assert.equal(wireRun.spans[1].error?.message, "Upstream timeout");
    assert.equal(wireRun.spans[1].error?.http_status, 504);
    assert.equal(wireRun.spans[1].error?.code, "ETIMEDOUT");
  });

  it("supports upsertContract, getReport, submitFeedback, getFleetSummary, triggerSync, and health", async () => {
    captured = [];
    const client = new FailureModeClient({
      agentId: "lead-finder",
      departmentId: "sales",
      endpoint: baseUrl,
    });

    const contract: MissionContract = {
      agent_id: "lead-finder",
      mission: "Return all qualified leads without pagination truncation",
      department: "sales",
      risk_tier: "high",
      data_classification: "restricted",
      invariants: {
        min_output_count: 10,
        max_output_count: null,
        required_tools: ["crm.search"],
        max_swallowed_errors: 0,
        require_pagination_exhaustion: true,
        disallow_zero_results: true,
      },
      critic_policy: { sample_pct: { pct: 0.25 } },
    };

    const saved = await client.upsertContract(contract);
    assert.deepEqual(saved, contract);

    const jsonReport = (await client.getReport("550e8400-e29b-41d4-a716-446655440000", {
      audience: "both",
      format: "json",
    })) as RunReport;
    assert.equal(jsonReport.status, "caveat");

    const mdReport = await client.getReport("550e8400-e29b-41d4-a716-446655440000", {
      audience: "operator",
      format: "markdown",
    });
    assert.equal(typeof mdReport, "string");
    assert.ok((mdReport as string).includes("Needs review"));

    const cliReport = await client.getReport("550e8400-e29b-41d4-a716-446655440000", {
      audience: "operator",
      format: "cli",
    });
    assert.equal(typeof cliReport, "string");
    assert.ok((cliReport as string).includes("[NEEDS REVIEW]"));

    const fb = await client.submitFeedback(
      "550e8400-e29b-41d4-a716-446655440000",
      "confirm_failure",
      "Confirmed by operator alice@example.com",
      "alice",
    );
    assert.equal(fb.kind, "confirm_failure");
    assert.equal(fb.note, `Confirmed by operator ${PLACEHOLDER_EMAIL}`);

    const fleet = await client.getFleetSummary("sales");
    assert.equal(fleet.total_runs, 12);
    assert.equal(fleet.silent_failure_runs, 1);

    const sync = await client.triggerSync();
    assert.deepEqual(sync, { attempted: 3, synced: 3, failed: 0 });

    const health = await client.health();
    assert.equal(health.status, "ok");

    // Verify FailureModeError is raised on non-2xx responses.
    await assert.rejects(
      () =>
        new FailureModeClient({
          agentId: "x",
          endpoint: `${baseUrl}/nonexistent`,
        }).health(),
      (err: unknown) => err instanceof FailureModeError && err.status === 404,
    );
  });
});

describe("Answers that are not a recording", () => {
  const PAUSED_LINE =
    "FailureMode is paused on this computer, so this run was not recorded. Run `failuremode resume` to record again.";
  const ENDPOINT = "http://127.0.0.1:1";

  const pausedNative = (): Response =>
    new Response(
      JSON.stringify({
        recorded: false,
        paused: true,
        queued: false,
        accepted: 0,
        run_ids: [],
        evicted_oldest: false,
        message:
          "Capture is paused, so this was not recorded. Run `failuremode resume` to record again.",
      }),
      { status: 201, headers: { "Content-Type": "application/json" } },
    );

  const pausedOtlp = (): Response =>
    new Response(
      JSON.stringify({
        recorded: false,
        paused: true,
        queued: false,
        accepted: 0,
        runs: [],
        run_ids: [],
        evicted_oldest: 0,
        message:
          "Capture is paused, so this was not recorded. Run `failuremode resume` to record again.",
      }),
      { status: 200, headers: { "Content-Type": "application/json" } },
    );

  const recordedNative = (init?: RequestInit): Response => {
    const run = JSON.parse(String(init?.body)) as UnredactedRun;
    return new Response(JSON.stringify(makeSampleAnalyzedRun(run, "healthy")), {
      status: 201,
      headers: { "Content-Type": "application/json" },
    });
  };

  function clientWith(
    respond: (init?: RequestInit) => Response | Promise<Response>,
    extra?: { transport?: "native" | "otlp"; failOpen?: boolean; endpoint?: string },
  ): { client: FailureModeClient; lines: string[]; calls: () => number } {
    const lines: string[] = [];
    let calls = 0;
    const fetchImpl: typeof globalThis.fetch = async (_url, init) => {
      calls += 1;
      return respond(init);
    };
    const client = new FailureModeClient({
      agentId: "pause-agent",
      endpoint: extra?.endpoint ?? ENDPOINT,
      fetch: fetchImpl,
      transport: extra?.transport,
      failOpen: extra?.failOpen,
      caveatWriter: (line) => lines.push(line),
    });
    return { client, lines, calls: () => calls };
  }

  beforeEach(() => {
    clearAnnouncements();
  });

  it("finish resolves with recorded false and paused true on the native and OTLP paused answers", async () => {
    for (const transport of ["native", "otlp"] as const) {
      clearAnnouncements();
      const { client, lines, calls } = clientWith(
        () => (transport === "otlp" ? pausedOtlp() : pausedNative()),
        { transport },
      );

      const result = await client.startRun().finish({ ok: true });
      assert.equal(result.recorded, false);
      assert.equal(result.paused, true);
      assert.equal(result.queued, false);
      assert.equal(result.status, "paused");
      assert.equal(result.report, null);
      assert.equal(result.analyzed, null);
      assert.equal(result.transport, transport);
      assert.equal(result.caveat, PAUSED_LINE);
      if (!result.recorded) {
        assert.equal(result.message, PAUSED_LINE);
      }
      // One request, no second try.
      assert.equal(calls(), 1);

      // Two more runs: still no exception, and the line is not repeated.
      await client.startRun().finish({ ok: true });
      await client.startRun().finish({ ok: true });
      assert.equal(calls(), 3);
      assert.deepEqual(lines, [PAUSED_LINE]);
    }
  });

  it("wrapAgent keeps the agent's output while paused, in fail-open and in strict mode", async () => {
    const open = clientWith(() => pausedNative());
    const tolerant = await open.client.wrapAgent(async (n: number) => n + 1)(1);
    assert.deepEqual(tolerant, {
      output: 2,
      analysis: null,
      recorded: false,
      paused: true,
      queued: false,
    });

    const strict = clientWith(() => pausedNative(), { failOpen: false });
    const strictResult = await strict.client.wrapAgent(async () => "done", { failOpen: false })(
      undefined,
    );
    assert.equal(strictResult.output, "done");
    assert.equal(strictResult.recorded, false);
    assert.equal(strictResult.paused, true);
    assert.equal(strictResult.analysis.recorded, false);
    assert.equal(strictResult.analysis.report, null);
    assert.equal(strict.calls(), 1);

    // The agent's own error still reaches the caller unchanged while paused.
    const failing = open.client.wrapAgent(async () => {
      throw new Error("agent boom");
    });
    await assert.rejects(() => failing(undefined), /agent boom/);

    // One line for the whole process so far, shared by both clients' server.
    assert.deepEqual([...open.lines, ...strict.lines], [PAUSED_LINE]);
  });

  it("says a later pause again once a run has been recorded in between", async () => {
    let paused = true;
    const { client, lines } = clientWith((init) => (paused ? pausedNative() : recordedNative(init)));

    await client.startRun().finish({ ok: true });
    await client.startRun().finish({ ok: true });
    assert.equal(lines.length, 1);

    paused = false;
    const recorded = await client.startRun().finish({ ok: true });
    assert.equal(recorded.recorded, true);
    assert.equal(recorded.paused, false);
    assert.equal(recorded.status, "healthy");
    assert.equal(lines.length, 1);

    paused = true;
    await client.startRun().finish({ ok: true });
    await client.startRun().finish({ ok: true });
    assert.deepEqual(lines, [PAUSED_LINE, PAUSED_LINE]);
  });

  it("treats a queued answer as accepted, not recorded and not failed", async () => {
    const { client, lines } = clientWith(
      () =>
        new Response(
          JSON.stringify({ queued: true, accepted: 1, run_ids: ["r-1"], evicted_oldest: 0 }),
          { status: 202, headers: { "Content-Type": "application/json" } },
        ),
      { transport: "otlp" },
    );
    const result = await client.startRun().finish({ ok: true });
    assert.equal(result.recorded, false);
    assert.equal(result.paused, false);
    assert.equal(result.queued, true);
    assert.equal(result.status, "queued");
    assert.equal(result.report, null);

    const wrapped = await client.wrapAgent(async () => 7)(undefined);
    assert.deepEqual(wrapped, {
      output: 7,
      analysis: null,
      recorded: false,
      paused: false,
      queued: true,
    });
    assert.deepEqual(lines, []);
  });

  it("passes on a not-recorded answer the server gives for another reason, and says it once", async () => {
    const { client, lines } = clientWith(
      () =>
        new Response(
          JSON.stringify({ recorded: false, message: "This agent is switched off in Settings." }),
          { status: 201 },
        ),
    );
    const result = await client.startRun().finish({ ok: true });
    await client.startRun().finish({ ok: true });
    assert.equal(result.recorded, false);
    assert.equal(result.paused, false);
    assert.equal(result.queued, false);
    assert.equal(result.status, "not_recorded");
    assert.deepEqual(lines, [
      "FailureMode did not record this run: This agent is switched off in Settings.",
    ]);
  });

  it("names the address the SDK used in the command it suggests, and only when it is not the default", () => {
    const refused = new TypeError("fetch failed: connect ECONNREFUSED");
    assert.match(
      describeReportingFailure(refused, "http://127.0.0.1:4318").line,
      /Run `failuremode status` to check it\.$/,
    );
    assert.match(
      describeReportingFailure(refused, "http://127.0.0.1:4400/").line,
      /Run `failuremode status --server http:\/\/127\.0\.0\.1:4400` to check it\.$/,
    );
    const serverError = Object.assign(new Error("boom"), { status: 503 });
    assert.match(
      describeReportingFailure(serverError, "http://127.0.0.1:4400").line,
      /Run `failuremode doctor --server http:\/\/127\.0\.0\.1:4400` to see why\.$/,
    );
  });

  it("fails open but says so once for an unreachable server, a 4xx, a 5xx and an unreadable body", async () => {
    const abort = (): Response => {
      const err = new Error("This operation was aborted");
      err.name = "AbortError";
      throw err;
    };
    const cases: Array<{
      name: string;
      respond: () => Response;
      expect: RegExp;
    }> = [
      {
        name: "unreachable",
        respond: () => {
          throw new TypeError("fetch failed: connect ECONNREFUSED");
        },
        expect: /^FailureMode could not be reached at http:\/\/127\.0\.0\.1:1, so this run was not recorded\. Your agent was not affected\. Run `failuremode status --server http:\/\/127\.0\.0\.1:1` to check it\.$/,
      },
      {
        name: "timed out",
        respond: abort,
        expect: /^FailureMode did not answer in time at http:\/\/127\.0\.0\.1:1, so this run was not recorded\./,
      },
      {
        name: "401",
        respond: () => new Response("unauthorized", { status: 401 }),
        expect: /^FailureMode refused this run \(HTTP 401\), so it was not recorded\. Your agent was not affected\. Check the FailureMode API key\.$/,
      },
      {
        name: "422",
        respond: () => new Response("bad run", { status: 422 }),
        expect: /^FailureMode refused this run \(HTTP 422\), so it was not recorded\. Your agent was not affected\. Run `failuremode doctor --server http:\/\/127\.0\.0\.1:1` to see why\.$/,
      },
      {
        name: "503",
        respond: () => new Response("upstream exploded", { status: 503 }),
        expect: /^FailureMode had a problem of its own \(HTTP 503\), so this run was not recorded\./,
      },
      {
        name: "not JSON",
        respond: () => new Response("<html>proxy login</html>", { status: 200 }),
        expect: /^FailureMode sent an answer the SDK could not read, so this run may not have been recorded\./,
      },
      {
        name: "JSON without a report",
        respond: () => new Response("{}", { status: 201 }),
        expect: /^FailureMode sent an answer the SDK could not read/,
      },
      {
        name: "OTLP answer with no runs",
        respond: () => new Response(JSON.stringify({ accepted: 0, runs: [] }), { status: 200 }),
        expect: /^FailureMode sent an answer the SDK could not read/,
      },
      {
        name: "a JSON list",
        respond: () => new Response("[]", { status: 200 }),
        expect: /^FailureMode sent an answer the SDK could not read/,
      },
    ];

    for (const testCase of cases) {
      clearAnnouncements();
      const { client, lines, calls } = clientWith(testCase.respond);
      const agent = client.wrapAgent(async () => "agent output");

      const first = await agent(undefined);
      assert.deepEqual(
        first,
        { output: "agent output", analysis: null, recorded: false, paused: false, queued: false },
        testCase.name,
      );
      assert.equal(calls(), 1, `${testCase.name}: one request, no second try`);
      assert.equal(lines.length, 1, `${testCase.name}: one line`);
      assert.match(lines[0], testCase.expect, testCase.name);
      assert.ok(!lines[0].includes("\n"), `${testCase.name}: a single line`);

      // The same failure again is not announced again.
      await agent(undefined);
      await agent(undefined);
      assert.equal(lines.length, 1, `${testCase.name}: not repeated`);

      // Without fail-open the same answer is an exception, never a recording.
      await assert.rejects(() => client.startRun().finish({ ok: true }), Error, testCase.name);
    }
  });

  it("reports an unreadable success answer as a FailureModeError, never as a recording", async () => {
    const { client } = clientWith(() => new Response("{}", { status: 201 }));
    await assert.rejects(
      () => client.startRun().finish({ ok: true }),
      (err: unknown) => {
        assert.ok(err instanceof FailureModeError);
        assert.equal(err.status, 201);
        assert.equal(err.unreadable, true);
        assert.match(err.message, /without a run report/);
        return true;
      },
    );
  });

  it("announces a reporting failure even when the agent itself threw", async () => {
    const { client, lines } = clientWith(() => new Response("nope", { status: 500 }));
    const failing = client.wrapAgent(async () => {
      throw new Error("agent boom");
    });
    await assert.rejects(() => failing(undefined), /agent boom/);
    assert.equal(lines.length, 1);
    assert.match(lines[0], /HTTP 500/);
  });

  it("never lets a broken notice sink break the agent, and never prints credentials from the address", async () => {
    const broken = new FailureModeClient({
      agentId: "pause-agent",
      endpoint: ENDPOINT,
      fetch: async () => pausedNative(),
      caveatWriter: () => {
        throw new Error("sink is closed");
      },
    });
    const viaBroken = await broken.wrapAgent(async () => "still fine")(undefined);
    assert.equal(viaBroken.output, "still fine");
    assert.equal(viaBroken.paused, true);

    clearAnnouncements();
    const { client, lines } = clientWith(
      () => {
        throw new TypeError("fetch failed");
      },
      { endpoint: "https://ingest:s3cr3t-pass@hub.example.com/base?token=abc123" },
    );
    await client.wrapAgent(async () => 1)(undefined);
    assert.equal(lines.length, 1);
    assert.ok(lines[0].includes("https://hub.example.com/base"));
    assert.ok(!lines[0].includes("s3cr3t-pass"));
    assert.ok(!lines[0].includes("abc123"));
  });
});
