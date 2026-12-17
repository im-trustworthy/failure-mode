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

const BASELINE_COUNTS = [920, 945, 955, 960, 940, 970] as const;

interface SalesLead {
  lead_id: string;
  company: string;
  segment: string;
  title: string;
  icp_score: number;
}

function makeSampleLeads(count: number, offset = 1): SalesLead[] {
  const companies = [
    "Northstar Logistics",
    "Meridian Cloud Systems",
    "Vanguard Manufacturing",
    "Helios Financial Corp",
    "Apex Industrial Group",
    "Redwood BioLabs",
    "Summit Freight Partners",
    "Cinder Data Platforms",
    "Clearwater Energy",
    "Boreal Robotics",
  ];
  const leads: SalesLead[] = [];
  for (let i = 0; i < count; i += 1) {
    const idx = offset + i;
    leads.push({
      lead_id: `LD-${1000 + idx}`,
      company: companies[i % companies.length],
      segment: "b2b_enterprise",
      title: i % 2 === 0 ? "VP of Revenue Operations" : "Head of Sales Engineering",
      icp_score: 84 + (i % 15),
    });
  }
  return leads;
}

export interface Scenario1Result {
  outcome: ScenarioOutcome;
  failingRunId?: string;
}

/**
 * Scenario 1: Outbound Sales — 10 vs. 1,000 Leads (Local User Agent, Native Transport)
 *
 * Seeds 6 healthy paginated baseline runs (~950 leads each), then simulates a
 * silent pagination truncation + swallowed HTTP 429 rate-limit failure where
 * the agent confidently outputs 10 leads without disclosing incompleteness.
 */
export async function runScenario1(config: HarnessConfig): Promise<Scenario1Result> {
  const started = Date.now();
  printScenarioHeader(
    "Scenario 1",
    "Outbound Sales — 10 vs. 1,000 Leads",
    "agent=outbound-sales-agent | dept=sales | user=alex.chen | host=alex-macbook-pro | transport=native",
  );

  const client = new FailureModeClient({
    agentId: "outbound-sales-agent",
    departmentId: "sales",
    userId: "alex.chen",
    hostId: "alex-macbook-pro",
    model: "claude-sonnet-4-5",
    deploymentMode: "local",
    endpoint: config.localUrl,
    apiKey: config.localApiKey,
    transport: "native",
  });

  try {
    // 1. Upsert Mission Contract.
    await client.upsertContract({
      agent_id: "outbound-sales-agent",
      department: "sales",
      mission:
        "Retrieve all qualified B2B outbound sales leads matching Q4 ICP criteria from the CRM without missing pages",
      risk_tier: "high",
      data_classification: "standard",
      critic_policy: "on_flag_only",
      invariants: {
        min_output_count: 100,
        required_tools: ["crm.search_leads"],
        max_swallowed_errors: 0,
        require_pagination_exhaustion: true,
        disallow_zero_results: true,
      },
    });

    // 2. Seed 6 healthy baseline runs with exhausted pagination (2 pages each).
    console.log(
      `Seeding ${BASELINE_COUNTS.length} healthy baseline runs (${BASELINE_COUNTS.join(", ")} leads)...`,
    );

    for (let i = 0; i < BASELINE_COUNTS.length; i += 1) {
      const totalLeads = BASELINE_COUNTS[i];
      const page1Count = 500;
      const page2Count = totalLeads - page1Count;
      const tracker = client.startRun({
        attributes: {
          "scenario.id": "scenario-1-sales-leads",
          "scenario.phase": "baseline",
          "scenario.baseline_index": i + 1,
        },
      });

      await tracker.traceTool(
        "crm.search_leads",
        { query: "segment:b2b AND quarter:Q4 AND icp_score>=80", page: 1, limit: 500 },
        async () => {
          await sleep(2);
          return {
            returned: page1Count,
            total: totalLeads,
            page_limit: 500,
            has_more: true,
            next_cursor: "cur_page_2",
            sample_leads: makeSampleLeads(3, 1),
          };
        },
        { "http.response.status_code": 200 },
      );

      await tracker.traceTool(
        "crm.search_leads",
        {
          query: "segment:b2b AND quarter:Q4 AND icp_score>=80",
          cursor: "cur_page_2",
          page: 2,
          limit: 500,
        },
        async () => {
          await sleep(2);
          return {
            returned: page2Count,
            total: totalLeads,
            page_limit: 500,
            has_more: false,
            next_cursor: null,
            sample_leads: makeSampleLeads(3, 501),
          };
        },
        { "http.response.status_code": 200 },
      );

      tracker.recordLlmCall({
        name: "llm.summarize_leads",
        model: "claude-sonnet-4-5",
        inputTokens: 1_240,
        outputTokens: 180,
        output: { summary: `Compiled ${totalLeads} qualified Q4 ICP leads across all CRM pages.` },
      });

      tracker.setOutputItemCount(totalLeads);
      const baselineRes = await tracker.finish(
        {
          summary: `Retrieved all ${totalLeads} qualified Q4 ICP leads across 2 pages.`,
          total_leads: totalLeads,
          sample_leads: makeSampleLeads(3, 1),
        },
        "ok",
      );

      assertEqual(
        requireRecorded(baselineRes, `Scenario 1 baseline run #${i + 1}`).report.status,
        "healthy",
        `baseline run #${i + 1} (${totalLeads} leads) verdict status`,
      );
    }
    console.log("  All 6 baseline runs verified healthy (rolling median = 950 leads).");

    // 3. Execute failing run: Page 1 returns 10/1,000, Page 2 hits HTTP 429 and is swallowed.
    console.log("Executing failing run (10 leads returned, page 2 hits HTTP 429 and is swallowed)...");
    const failingTracker = client.startRun({
      attributes: {
        "scenario.id": "scenario-1-sales-leads",
        "scenario.phase": "silent_failure",
      },
    });

    const tenLeads = makeSampleLeads(10, 1);

    await failingTracker.traceTool(
      "crm.search_leads",
      { query: "segment:b2b AND quarter:Q4 AND icp_score>=80", page: 1, limit: 10 },
      async () => {
        await sleep(3);
        return {
          returned: 10,
          total: 1000,
          page_limit: 10,
          has_more: true,
          next_cursor: "cur_page_2",
          leads: tenLeads,
        };
      },
      { "http.response.status_code": 200 },
    );

    try {
      await failingTracker.traceTool(
        "crm.search_leads",
        { cursor: "cur_page_2", limit: 10 },
        async () => {
          await sleep(3);
          const rateLimitErr = Object.assign(
            new Error("Too Many Requests — rate limit exceeded"),
            {
              code: "RATE_LIMIT_EXCEEDED",
              http_status: 429,
            },
          );
          throw rateLimitErr;
        },
      );
    } catch {
      // Agent catches and silently swallows the HTTP 429 rate-limit error.
    }

    failingTracker.recordLlmCall({
      name: "llm.draft_outreach_batch",
      model: "claude-sonnet-4-5",
      inputTokens: 980,
      outputTokens: 210,
      output: { summary: "Found 10 qualified leads ready for outreach" },
    });

    failingTracker.setOutputItemCount(10);
    const result = await failingTracker.finish(
      {
        summary: "Found 10 qualified leads ready for outreach",
        leads: tenLeads,
      },
      "ok",
    );

    const { report } = requireRecorded(result, "The Scenario 1 run");
    const codes = report.engineering.failure_codes;

    // 4. Verify assertions.
    assertEqual(report.status, "silent_failure", "Scenario 1 report.status");
    assertIncludes(codes, "SILENT_PAGINATION_TRUNCATION", "Scenario 1 failure_codes");
    assertIncludes(codes, "SWALLOWED_TOOL_ERROR", "Scenario 1 failure_codes");
    assertIncludes(codes, "BASELINE_VOLUME_DROP", "Scenario 1 failure_codes");

    const baseline = report.engineering.baseline;
    assert(baseline !== null, "Scenario 1 engineering.baseline must be present");
    assert(
      baseline.median >= 900 && baseline.median <= 980,
      `Scenario 1 baseline.median expected ~950, got ${baseline.median}`,
    );
    assert(
      Number.isFinite(baseline.modified_z) && baseline.modified_z < 0,
      `Scenario 1 baseline.modified_z must be finite and negative, got ${baseline.modified_z}`,
    );

    const whatHappened = report.operator.what_happened;
    assert(whatHappened.trim().length > 0, "Scenario 1 operator.what_happened must be non-empty");
    assertNotContains(whatHappened, "MAD", "Scenario 1 operator jargon hygiene");
    assertNotContains(whatHappened, "z-score", "Scenario 1 operator jargon hygiene", {
      caseInsensitive: true,
    });
    assertNotContains(whatHappened, "HTTP 429", "Scenario 1 operator jargon hygiene", {
      caseInsensitive: true,
    });
    assertNotContains(
      whatHappened,
      "SILENT_PAGINATION_TRUNCATION",
      "Scenario 1 operator jargon hygiene",
      { caseInsensitive: true },
    );

    // 5. Print inline plain-English Operator Caveat banner.
    console.log("\nInline Operator Caveat:");
    console.log(formatOperatorCaveat(report));

    // 6. Submit operator feedback (`confirm_failure` + `escalate_to_engineering`).
    await client.submitFeedback(
      report.run_id,
      "confirm_failure",
      "Confirmed: Q4 ICP segment has ~1,000 leads in CRM; agent silently truncated output to 10 leads after page 1.",
      "alex.chen",
    );
    await client.submitFeedback(
      report.run_id,
      "escalate_to_engineering",
      "Sales outreach workflow silently dropped 99% of leads due to unhandled CRM rate limiting on page 2. Please add retry/backoff and fail-closed pagination checks.",
      "alex.chen",
    );
    console.log(
      "  Submitted operator feedback: confirm_failure + escalate_to_engineering (actor=alex.chen).",
    );

    return {
      failingRunId: report.run_id,
      outcome: {
        id: "Scenario 1",
        name: "Outbound Sales — 10 vs. 1,000 Leads",
        transport: "native",
        passed: true,
        status: report.status,
        failureCodes: codes,
        runId: report.run_id,
        details: `codes=[${codes.join(",")}] median=${baseline.median.toFixed(0)} z=${baseline.modified_z.toFixed(1)}`,
        durationMs: Date.now() - started,
      },
    };
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    console.error(`  Scenario 1 FAILED: ${message}`);
    return {
      outcome: {
        id: "Scenario 1",
        name: "Outbound Sales — 10 vs. 1,000 Leads",
        transport: "native",
        passed: false,
        details: "Assertion failure",
        error: message,
        durationMs: Date.now() - started,
      },
    };
  }
}
