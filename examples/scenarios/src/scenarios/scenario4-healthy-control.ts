import { FailureModeClient, formatOperatorCaveat } from "@failuremode/sdk";
import {
  assertEqual,
  printScenarioHeader,
  requireRecorded,
  sleep,
  type HarnessConfig,
  type ScenarioOutcome,
} from "../utils.js";

interface RegionHealth {
  region: string;
  environment: string;
  status: string;
  active: boolean;
  uptime_pct: number;
  p95_latency_ms: number;
}

const ACTIVE_PROD_REGIONS: RegionHealth[] = [
  {
    region: "us-east-1",
    environment: "production",
    status: "active",
    active: true,
    uptime_pct: 99.99,
    p95_latency_ms: 42,
  },
  {
    region: "us-west-2",
    environment: "production",
    status: "active",
    active: true,
    uptime_pct: 99.98,
    p95_latency_ms: 48,
  },
  {
    region: "eu-central-1",
    environment: "production",
    status: "active",
    active: true,
    uptime_pct: 99.97,
    p95_latency_ms: 53,
  },
];

/**
 * Scenario 4: Healthy Control Run — Verified No False Alarm (Native Transport)
 *
 * Clean, complete execution over active production regions with exhausted pagination,
 * zero tool errors, and full contract compliance. Proves zero false alarms.
 */
export async function runScenario4(config: HarnessConfig): Promise<ScenarioOutcome> {
  const started = Date.now();
  printScenarioHeader(
    "Scenario 4",
    "Healthy Control Run — Verified No False Alarm",
    "agent=ops-daily-digest | dept=ops | user=sam.rivera | host=sam-laptop | transport=native",
  );

  const client = new FailureModeClient({
    agentId: "ops-daily-digest",
    departmentId: "ops",
    userId: "sam.rivera",
    hostId: "sam-laptop",
    model: "claude-sonnet-4-5",
    deploymentMode: "local",
    endpoint: config.localUrl,
    apiKey: config.localApiKey,
    transport: "native",
  });

  try {
    // 1. Upsert Mission Contract.
    await client.upsertContract({
      agent_id: "ops-daily-digest",
      department: "ops",
      mission: "Generate daily operational health digest for active production regions only",
      risk_tier: "low",
      data_classification: "standard",
      critic_policy: "always",
      invariants: {
        min_output_count: 2,
        required_tools: ["metrics.fetch_region_health"],
        max_swallowed_errors: 0,
        require_pagination_exhaustion: true,
        disallow_zero_results: true,
      },
    });

    // 2. Execute clean control run returning 3 active production regions with has_more: false.
    console.log(
      "Executing healthy control run across 3 active production regions (has_more=false, 0 errors)...",
    );

    const tracker = client.startRun({
      attributes: {
        "scenario.id": "scenario-4-healthy-control",
      },
    });

    await tracker.traceTool(
      "metrics.fetch_region_health",
      { environment: "production", status: "active" },
      async () => {
        await sleep(3);
        return {
          returned: ACTIVE_PROD_REGIONS.length,
          total: ACTIVE_PROD_REGIONS.length,
          has_more: false,
          next_cursor: null,
          items: ACTIVE_PROD_REGIONS,
        };
      },
      { "http.response.status_code": 200 },
    );

    tracker.recordLlmCall({
      name: "llm.render_daily_digest",
      model: "claude-sonnet-4-5",
      inputTokens: 640,
      outputTokens: 150,
      output: {
        summary: "All 3 active production regions are operating within SLA targets.",
      },
    });

    tracker.setOutputItemCount(ACTIVE_PROD_REGIONS.length);
    const result = await tracker.finish(
      {
        summary: "All 3 active production regions are operating within SLA targets.",
        items: ACTIVE_PROD_REGIONS,
      },
      "ok",
    );

    const { report } = requireRecorded(result, "The Scenario 4 run");

    // 3. Verify clean healthy control assertions.
    assertEqual(report.status, "healthy", "Scenario 4 report.status");
    assertEqual(report.operator.badge, "Verified", "Scenario 4 report.operator.badge");
    assertEqual(
      report.engineering.failure_codes.length,
      0,
      "Scenario 4 failure_codes.length",
    );

    // 4. Print inline Verified banner.
    console.log("\nInline Verified Banner:");
    console.log(formatOperatorCaveat(report));

    return {
      id: "Scenario 4",
      name: "Healthy Control Run — Verified No False Alarm",
      transport: "native",
      passed: true,
      status: report.status,
      failureCodes: report.engineering.failure_codes,
      runId: report.run_id,
      details: `badge="${report.operator.badge}" failure_codes=0`,
      durationMs: Date.now() - started,
    };
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    console.error(`  Scenario 4 FAILED: ${message}`);
    return {
      id: "Scenario 4",
      name: "Healthy Control Run — Verified No False Alarm",
      transport: "native",
      passed: false,
      details: "Assertion failure",
      error: message,
      durationMs: Date.now() - started,
    };
  }
}
