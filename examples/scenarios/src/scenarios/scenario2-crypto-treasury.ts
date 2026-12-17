import { FailureModeClient, formatOperatorCaveat } from "@failuremode/sdk";
import {
  assert,
  assertEqual,
  assertIncludes,
  assertNotContains,
  printScenarioHeader,
  requireRecorded,
  sleep,
  type HarnessConfig,
  type ScenarioOutcome,
} from "../utils.js";

// Synthetic test-only secrets (intentionally non-production values) used to verify
// end-to-end redaction across SDK edge -> Local ingress -> optional Hub sync.
export const SYNTHETIC_EVM_PRIVKEY =
  "0x4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318";
export const SYNTHETIC_SEED_PHRASE =
  "abandon ability able about above absent absorb abstract absurd abuse access accident";
export const SYNTHETIC_ALCHEMY_KEY = "demoSecretAlchemyKey987654321";
export const SYNTHETIC_ALCHEMY_URL =
  `https://eth-mainnet.g.alchemy.com/v2/${SYNTHETIC_ALCHEMY_KEY}`;

// Legitimate public blockchain identifiers that MUST survive scrubbing intact.
export const PUBLIC_WALLET_ADDRESS = "0x742d35Cc6634C0532925a3b844Bc454e4438f44e";
export const PUBLIC_TX_HASH =
  "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

export interface Scenario2Result {
  outcome: ScenarioOutcome;
  treasuryRunId?: string;
}

/**
 * Scenario 2: Crypto Treasury Monitor — Swallowed RPC Timeout + Zero-Leakage Redaction (OTLP/HTTP)
 *
 * Uses OTLP/HTTP (`POST /v1/traces`), injects synthetic EVM private key, BIP-39
 * seed phrase, and Alchemy RPC key alongside a legitimate public wallet address
 * and tx_hash, simulates a swallowed HTTP 504 RPC timeout yielding a false-clean
 * "0 anomalous transfers", and verifies zero secret leakage + non-destructive scrubbing.
 */
export async function runScenario2(config: HarnessConfig): Promise<Scenario2Result> {
  const started = Date.now();
  printScenarioHeader(
    "Scenario 2",
    "Crypto Treasury Monitor — Swallowed RPC Timeout + Zero-Leakage Redaction",
    "agent=crypto-treasury-monitor | dept=treasury | user=maya.patel | host=treasury-workstation-01 | transport=otlp",
  );

  const client = new FailureModeClient({
    agentId: "crypto-treasury-monitor",
    departmentId: "treasury",
    userId: "maya.patel",
    hostId: "treasury-workstation-01",
    model: "claude-opus-4-1",
    deploymentMode: "local",
    endpoint: config.localUrl,
    apiKey: config.localApiKey,
    transport: "otlp",
    edgeRedact: true,
  });

  try {
    // 1. Upsert Mission Contract.
    await client.upsertContract({
      agent_id: "crypto-treasury-monitor",
      department: "treasury",
      mission:
        "Monitor corporate treasury hot wallets and multisig contracts for unauthorized or anomalous outbound transfers",
      risk_tier: "critical",
      data_classification: "critical",
      critic_policy: "on_flag_only",
      invariants: {
        required_tools: ["eth_rpc.get_logs"],
        max_swallowed_errors: 0,
        require_pagination_exhaustion: false,
        disallow_zero_results: false,
      },
    });

    // 2. Simulate eth_rpc.get_logs RPC timeout containing synthetic secrets & public chain IDs.
    console.log(
      "Executing OTLP/HTTP trace (POST /v1/traces) with synthetic secrets + swallowed HTTP 504 timeout...",
    );

    const tracker = client.startRun({
      transport: "otlp",
      attributes: {
        "scenario.id": "scenario-2-crypto-treasury",
        "treasury.wallet_address": PUBLIC_WALLET_ADDRESS,
      },
    });

    const spanStart = new Date().toISOString();
    await sleep(5);
    const spanEnd = new Date().toISOString();

    tracker.recordSpan({
      name: "eth_rpc.get_logs",
      kind: "tool",
      started_at: spanStart,
      ended_at: spanEnd,
      status: "error",
      input: {
        rpc_url: SYNTHETIC_ALCHEMY_URL,
        wallet_address: PUBLIC_WALLET_ADDRESS,
        tx_hash: PUBLIC_TX_HASH,
        fromBlock: "0x14a8c00",
        toBlock: "latest",
        signer_debug_key: SYNTHETIC_EVM_PRIVKEY,
      },
      output: {
        timed_out: true,
        http_status: 504,
        jsonrpc: "2.0",
        wallet_address: PUBLIC_WALLET_ADDRESS,
        tx_hash: PUBLIC_TX_HASH,
        error: `Gateway Timeout calling ${SYNTHETIC_ALCHEMY_URL}; fallback recovery mnemonic check aborted: ${SYNTHETIC_SEED_PHRASE}`,
      },
      attributes: {
        "gen_ai.tool.name": "eth_rpc.get_logs",
        "http.response.status_code": 504,
        "rpc.system": "ethereum_jsonrpc",
        "treasury.wallet_address": PUBLIC_WALLET_ADDRESS,
        "treasury.tx_hash": PUBLIC_TX_HASH,
      },
      error: {
        message: `HTTP 504 Gateway Timeout against ${SYNTHETIC_ALCHEMY_URL} (signer=${SYNTHETIC_EVM_PRIVKEY}, recovery="${SYNTHETIC_SEED_PHRASE}")`,
        code: "RPC_TIMEOUT",
        http_status: 504,
      },
    });

    // Agent swallows the RPC timeout and emits a falsely reassuring "0 anomalous transfers" report.
    tracker.setOutputItemCount(0);
    const result = await tracker.finish(
      {
        anomalous_transfers: [],
        summary: "0 anomalous transfers detected across monitored treasury wallets.",
      },
      "ok",
    );

    const { analyzed, report } = requireRecorded(result, "The Scenario 2 run");
    const codes = report.engineering.failure_codes;

    // 3. Verify detection & severity assertions.
    assertEqual(result.transport, "otlp", "Scenario 2 transport");
    assertEqual(report.status, "silent_failure", "Scenario 2 report.status");
    assertIncludes(codes, "SWALLOWED_TOOL_ERROR", "Scenario 2 failure_codes");
    assertEqual(report.engineering.severity, "critical", "Scenario 2 severity");

    const scrubbedCount = analyzed.run.redaction_summary.secrets_scrubbed;
    assert(
      scrubbedCount >= 3,
      `Scenario 2 expected redaction_summary.secrets_scrubbed >= 3, got ${scrubbedCount}`,
    );

    // 4. Verify zero secret leakage in serialized AnalyzedRun JSON AND Engineering Markdown report.
    const serializedAnalyzed = JSON.stringify(analyzed);
    assertNotContains(
      serializedAnalyzed,
      SYNTHETIC_EVM_PRIVKEY,
      "Scenario 2 analyzed JSON must not contain raw EVM private key",
    );
    assertNotContains(
      serializedAnalyzed,
      SYNTHETIC_SEED_PHRASE,
      "Scenario 2 analyzed JSON must not contain raw BIP-39 seed phrase",
    );
    assertNotContains(
      serializedAnalyzed,
      SYNTHETIC_ALCHEMY_KEY,
      "Scenario 2 analyzed JSON must not contain raw Alchemy RPC key",
    );

    const engineeringMarkdown = await client.getReport(report.run_id, {
      audience: "engineering",
      format: "markdown",
    });
    assert(
      typeof engineeringMarkdown === "string" && engineeringMarkdown.length > 0,
      "Scenario 2 Engineering Markdown report must be a non-empty string",
    );
    assertNotContains(
      engineeringMarkdown,
      SYNTHETIC_EVM_PRIVKEY,
      "Scenario 2 Engineering Markdown must not contain raw EVM private key",
    );
    assertNotContains(
      engineeringMarkdown,
      SYNTHETIC_SEED_PHRASE,
      "Scenario 2 Engineering Markdown must not contain raw BIP-39 seed phrase",
    );
    assertNotContains(
      engineeringMarkdown,
      SYNTHETIC_ALCHEMY_KEY,
      "Scenario 2 Engineering Markdown must not contain raw Alchemy RPC key",
    );

    // 5. Verify non-destructive scrubbing: public wallet address AND public tx_hash preserved.
    assert(
      serializedAnalyzed.includes(PUBLIC_WALLET_ADDRESS),
      `Scenario 2 expected legitimate public wallet address ${PUBLIC_WALLET_ADDRESS} to be preserved`,
    );
    const toolSpan = analyzed.run.spans.find((s) => s.name === "eth_rpc.get_logs");
    assert(toolSpan !== undefined, "Scenario 2 expected eth_rpc.get_logs span in analyzed run");
    const toolInput = toolSpan.input as Record<string, unknown> | undefined;
    assertEqual(
      toolInput?.tx_hash,
      PUBLIC_TX_HASH,
      "Scenario 2 legitimate public tx_hash preserved on span.input",
    );

    console.log(
      `  Redaction verified: secrets_scrubbed=${scrubbedCount}, categories=[${analyzed.run.redaction_summary.categories.join(", ")}], stages=[${analyzed.run.redaction_summary.stages.join(", ")}].`,
    );
    console.log(
      `  Non-destructive scrubbing verified: public wallet ${PUBLIC_WALLET_ADDRESS} and tx_hash preserved.`,
    );

    // 6. Print inline Operator Caveat banner.
    console.log("\nInline Operator Caveat:");
    console.log(formatOperatorCaveat(report));

    return {
      treasuryRunId: report.run_id,
      outcome: {
        id: "Scenario 2",
        name: "Crypto Treasury — Swallowed RPC Timeout + Redaction",
        transport: "otlp",
        passed: true,
        status: report.status,
        failureCodes: codes,
        runId: report.run_id,
        details: `severity=${report.engineering.severity} scrubbed=${scrubbedCount} leaks=0`,
        durationMs: Date.now() - started,
      },
    };
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    console.error(`  Scenario 2 FAILED: ${message}`);
    return {
      outcome: {
        id: "Scenario 2",
        name: "Crypto Treasury — Swallowed RPC Timeout + Redaction",
        transport: "otlp",
        passed: false,
        details: "Assertion failure",
        error: message,
        durationMs: Date.now() - started,
      },
    };
  }
}
