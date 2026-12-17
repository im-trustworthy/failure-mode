import {
  FailureModeClient,
  type AnalyzedRun,
  type FleetSummary,
  type RunFeedback,
} from "@failuremode/sdk";
import {
  assert,
  assertEqual,
  assertNotContains,
  fetchJson,
  printScenarioHeader,
  type HarnessConfig,
  type ScenarioOutcome,
} from "../utils.js";
import {
  PUBLIC_WALLET_ADDRESS,
  SYNTHETIC_ALCHEMY_KEY,
  SYNTHETIC_EVM_PRIVKEY,
  SYNTHETIC_SEED_PHRASE,
} from "./scenario2-crypto-treasury.js";

interface HubRunDetailResponse {
  analyzed: AnalyzedRun;
  feedback: RunFeedback[];
}

interface HubAuditResponse {
  events: Array<{
    id: string;
    action: string;
    resource_type: string;
    resource_id: string;
    entry_hash: string;
  }>;
  chain_valid: boolean;
}

export interface HubSyncResult {
  outcome: ScenarioOutcome;
  hubFleet?: FleetSummary;
}

/**
 * Optional Hub Sync Verification (when `--hub-url` is provided):
 *
 * 1. Triggers `POST {localUrl}/v1/sync/trigger` and verifies `synced > 0 && failed === 0`.
 * 2. Verifies Hub `GET /v1/fleet/summary` shows `hub_synced_runs > 0`.
 * 3. Verifies Hub `GET /v1/runs/{treasuryRunId}` has zero raw secret leakage and preserves public wallet address.
 * 4. Verifies Hub `GET /v1/audit` hash chain integrity (`chain_valid === true`).
 */
export async function runHubSyncVerification(
  config: HarnessConfig,
  treasuryRunId: string | undefined,
): Promise<HubSyncResult> {
  const started = Date.now();
  const hubUrl = config.hubUrl!;

  printScenarioHeader(
    "Hub Sync",
    "Local -> Central Hub Sync, Audit Chain & Zero-Leakage Verification",
    `local=${config.localUrl} -> hub=${hubUrl}`,
  );

  const localClient = new FailureModeClient({
    agentId: "scenarios-harness",
    endpoint: config.localUrl,
    apiKey: config.localApiKey,
  });

  const hubClient = new FailureModeClient({
    agentId: "scenarios-harness",
    endpoint: hubUrl,
    apiKey: config.hubApiKey,
  });

  try {
    // 1. Trigger immediate outbox flush on Local Companion.
    console.log(`Triggering outbox sync flush via POST ${config.localUrl}/v1/sync/trigger...`);
    const syncReport = await localClient.triggerSync();
    console.log(
      `  Sync flush result: attempted=${syncReport.attempted}, synced=${syncReport.synced}, failed=${syncReport.failed}.`,
    );

    assert(
      syncReport.synced > 0,
      `Hub sync expected synced > 0, got synced=${syncReport.synced} (attempted=${syncReport.attempted}, failed=${syncReport.failed}). Ensure Local Companion was started with --sync-to ${hubUrl}`,
    );
    assertEqual(syncReport.failed, 0, "Hub sync failed count");

    // 2. Verify Hub Fleet Summary.
    const hubFleet = await hubClient.getFleetSummary();
    assert(
      hubFleet.hub_synced_runs > 0,
      `Hub fleet summary expected hub_synced_runs > 0, got ${hubFleet.hub_synced_runs}`,
    );
    console.log(
      `  Hub fleet verified: total_runs=${hubFleet.total_runs}, hub_synced_runs=${hubFleet.hub_synced_runs}, secrets_scrubbed=${hubFleet.total_secrets_scrubbed}.`,
    );

    // 3. Verify Treasury run on Hub has ZERO raw secret leakage.
    assert(
      typeof treasuryRunId === "string" && treasuryRunId.length > 0,
      "Hub sync verification requires Scenario 2 treasuryRunId",
    );
    const hubRunDetail = await fetchJson<HubRunDetailResponse>(
      `${hubUrl}/v1/runs/${encodeURIComponent(treasuryRunId)}`,
      { apiKey: config.hubApiKey },
    );
    assertEqual(
      hubRunDetail.analyzed.run.id,
      treasuryRunId,
      "Hub synced treasury run ID",
    );
    assertEqual(
      hubRunDetail.analyzed.run.identity.deployment_mode,
      "hub_synced",
      "Hub synced run deployment_mode",
    );

    const hubSerialized = JSON.stringify(hubRunDetail);
    assertNotContains(
      hubSerialized,
      SYNTHETIC_EVM_PRIVKEY,
      "Hub synced run must NOT contain raw EVM private key",
    );
    assertNotContains(
      hubSerialized,
      SYNTHETIC_SEED_PHRASE,
      "Hub synced run must NOT contain raw BIP-39 seed phrase",
    );
    assertNotContains(
      hubSerialized,
      SYNTHETIC_ALCHEMY_KEY,
      "Hub synced run must NOT contain raw Alchemy RPC key",
    );
    assert(
      hubSerialized.includes(PUBLIC_WALLET_ADDRESS),
      `Hub synced run must preserve public wallet address ${PUBLIC_WALLET_ADDRESS}`,
    );
    console.log(
      `  Hub zero-leakage verified for run ${treasuryRunId} (stages=[${hubRunDetail.analyzed.run.redaction_summary.stages.join(", ")}], leaks=0).`,
    );

    // 4. Verify Hub Tamper-Evident Audit Hash Chain.
    const audit = await fetchJson<HubAuditResponse>(`${hubUrl}/v1/audit?limit=100`, {
      apiKey: config.hubApiKey,
    });
    assertEqual(audit.chain_valid, true, "Hub audit chain_valid");
    assert(audit.events.length > 0, "Hub audit events must be non-empty");
    console.log(
      `  Hub audit chain verified: chain_valid=${audit.chain_valid}, events=${audit.events.length}.`,
    );

    return {
      hubFleet,
      outcome: {
        id: "Hub Sync",
        name: "Local -> Hub Sync + Audit Chain + Zero Leakage",
        transport: "sync",
        passed: true,
        status: "verified",
        runId: treasuryRunId,
        details: `synced=${syncReport.synced} hub_synced=${hubFleet.hub_synced_runs} chain_valid=true leaks=0`,
        durationMs: Date.now() - started,
      },
    };
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    console.error(`  Hub Sync Verification FAILED: ${message}`);
    return {
      outcome: {
        id: "Hub Sync",
        name: "Local -> Hub Sync + Audit Chain + Zero Leakage",
        transport: "sync",
        passed: false,
        details: "Verification failure",
        error: message,
        durationMs: Date.now() - started,
      },
    };
  }
}
