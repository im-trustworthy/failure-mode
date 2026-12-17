import { FailureModeClient, type FleetSummary } from "@failuremode/sdk";
import { runHubSyncVerification } from "./scenarios/hub-sync.js";
import { runScenario1 } from "./scenarios/scenario1-sales-leads.js";
import { runScenario2 } from "./scenarios/scenario2-crypto-treasury.js";
import { runScenario3 } from "./scenarios/scenario3-semantic-drift.js";
import { runScenario4 } from "./scenarios/scenario4-healthy-control.js";
import {
  checkCapturePaused,
  checkServerHealth,
  COLORS,
  parseArgs,
  printBanner,
  printSummaryTable,
  printUsage,
  style,
  type ScenarioOutcome,
} from "./utils.js";

async function main(): Promise<void> {
  let config;
  try {
    config = parseArgs(process.argv.slice(2));
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    console.error(style(`Error: ${message}`, COLORS.red));
    printUsage();
    process.exitCode = 1;
    return;
  }

  if (config.showHelp) {
    printUsage();
    return;
  }

  printBanner(
    "FailureMode — Multi-Agent 4-Scenario Silent-Failure Harness",
    config.hubUrl
      ? `Local Companion: ${config.localUrl}  |  Central Hub: ${config.hubUrl}`
      : `Local Companion: ${config.localUrl}  |  Central Hub: (disabled; pass --hub-url to enable)`,
  );

  // 1. Pre-flight /healthz checks.
  const localHealth = await checkServerHealth("Local", config.localUrl, config.localApiKey);
  console.log(
    `Local /healthz OK: mode=${localHealth.mode ?? "unknown"} version=${localHealth.version ?? "?"} critic=${localHealth.critic_provider ?? "?"} sync_enabled=${String(localHealth.sync_enabled ?? false)}`,
  );

  // A paused companion answers every run with success and records none of them, so every
  // scenario would fail for a reason that has nothing to do with the scenario.
  const capture = await checkCapturePaused(config.localUrl, config.localApiKey);
  if (capture.paused) {
    console.error(
      style(
        `\nFailureMode is paused at ${config.localUrl}, so the demo would record nothing: run \`failuremode resume\` and start the demo again.\n`,
        `${COLORS.bold}${COLORS.yellow}`,
      ),
    );
    process.exitCode = 1;
    return;
  }

  if (config.hubUrl) {
    const hubHealth = await checkServerHealth("Hub", config.hubUrl, config.hubApiKey);
    console.log(
      `Hub   /healthz OK: mode=${hubHealth.mode ?? "unknown"} version=${hubHealth.version ?? "?"} critic=${hubHealth.critic_provider ?? "?"} auth_required=${String(hubHealth.auth_required ?? false)}`,
    );
  }

  // 2. Execute all 4 concrete scenarios.
  const outcomes: ScenarioOutcome[] = [];

  const s1 = await runScenario1(config);
  outcomes.push(s1.outcome);

  const s2 = await runScenario2(config);
  outcomes.push(s2.outcome);

  const s3 = await runScenario3(config);
  outcomes.push(s3);

  const s4 = await runScenario4(config);
  outcomes.push(s4);

  // 3. Optional Local -> Hub sync verification.
  let hubFleet: FleetSummary | undefined;
  if (config.hubUrl) {
    const hubSync = await runHubSyncVerification(config, s2.treasuryRunId);
    outcomes.push(hubSync.outcome);
    hubFleet = hubSync.hubFleet;
  }

  // 4. Optional sample Engineering Markdown Incident Bundle printout.
  if (config.printEngineering && s1.failingRunId) {
    const reportClient = new FailureModeClient({
      agentId: "scenarios-harness",
      endpoint: config.localUrl,
      apiKey: config.localApiKey,
    });
    const markdown = await reportClient.getReport(s1.failingRunId, {
      audience: "engineering",
      format: "markdown",
    });
    const bar = "=".repeat(76);
    console.log(`\n${style(bar, COLORS.yellow)}`);
    console.log(
      style(
        `  SAMPLE ENGINEERING MARKDOWN INCIDENT BUNDLE (Scenario 1: ${s1.failingRunId})`,
        `${COLORS.bold}${COLORS.yellow}`,
      ),
    );
    console.log(style(bar, COLORS.yellow));
    console.log(typeof markdown === "string" ? markdown : JSON.stringify(markdown, null, 2));
  }

  // 5. Fetch Local fleet summary & print final summary table.
  let localFleet: FleetSummary | undefined;
  try {
    const summaryClient = new FailureModeClient({
      agentId: "scenarios-harness",
      endpoint: config.localUrl,
      apiKey: config.localApiKey,
    });
    localFleet = await summaryClient.getFleetSummary();
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    console.error(style(`Warning: failed to fetch Local fleet summary: ${message}`, COLORS.yellow));
  }

  printSummaryTable(outcomes, localFleet, hubFleet);

  const allPassed = outcomes.every((o) => o.passed);
  if (!allPassed) {
    process.exitCode = 1;
  }
}

main().catch((err) => {
  const message = err instanceof Error ? err.message : String(err);
  console.error(`\n${style("Fatal error:", `${COLORS.bold}${COLORS.red}`)} ${message}\n`);
  process.exitCode = 1;
});
