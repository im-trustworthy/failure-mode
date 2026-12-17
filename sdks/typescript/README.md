# `@failuremode/sdk`

TypeScript SDK for [FailureMode](https://github.com/im-trustworthy/failure-mode): silent-failure detection and edge secret redaction for AI agents. No runtime dependencies. Node.js 20 or later.

The SDK sends runs to a FailureMode companion (`failuremode local`, default `http://127.0.0.1:4318`) or a hub. Start one first. For a companion on another address, pass `endpoint: "http://127.0.0.1:4400"` to `FailureModeClient`, or set `FAILUREMODE_LOCAL_URL` or `FAILUREMODE_URL`. Both SDKs read both variables. When both are set, `FAILUREMODE_LOCAL_URL` wins.

## Install

```bash
npm install @failuremode/sdk
```

To work on the SDK itself, install it from a checkout of this repo. Build it once first: the
checkout holds only the source, so without the build the import fails with `ERR_MODULE_NOT_FOUND`.

```bash
(cd sdks/typescript && npm ci && npm run build)
npm install ./sdks/typescript
```

## Wrap an agent

```ts
import { FailureModeClient } from "@failuremode/sdk";

const fm = new FailureModeClient({
  agentId: "outbound-sales-agent",
  departmentId: "sales",
  model: "claude-sonnet-4-5",
  transport: "native", // or "otlp" for OTLP/HTTP /v1/traces
  edgeRedact: true,
  printOperatorCaveat: true,
});

const trackedAgent = fm.wrapAgent(async (query: string, tracker) => {
  const leads = await tracker.traceTool("crm.search_leads", { query }, async () => {
    return fetchLeadsFromCrm(query);
  });
  tracker.setOutputItemCount(leads.length);
  return { leads };
});

const { output, analysis, recorded, paused } = await trackedAgent("Q4 ICP leads");
if (analysis === null) {
  // The agent finished, but FailureMode has no report for this run.
  // `paused` is true when FailureMode is paused; otherwise the run could not be reported.
}
```

`wrapAgent` fails open by default. If FailureMode is unreachable after the agent succeeds, the call returns the agent's `output` with `analysis: null` and `recorded: false`. Pass `failOpen: false` on the client or on one `wrapAgent` call to make a reporting failure throw. An error thrown by the agent itself is always rethrown. `submitRun` and `tracker.finish` always throw on a reporting failure.

### When a run is not recorded

A paused FailureMode (`failuremode pause`) is a normal answer, not an error. Nothing throws and nothing is sent again. `wrapAgent` returns `recorded: false, paused: true`; `submitRun` and `tracker.finish` resolve with `recorded: false`, `paused: true`, `status: "paused"` and `report: null`, so check `result.recorded` before reading `result.report`.

The SDK says so in one line through `caveatWriter` (standard error by default): "FailureMode is paused on this computer, so this run was not recorded. Run `failuremode resume` to record again." It does the same, once, when a run could not be reported because FailureMode was unreachable, refused the run, had an error, or sent an answer the SDK could not read. The line is written once while the problem lasts, not for every run.

`edgeRedact` scrubs private keys, seed phrases, tokens, and common PII before the run leaves the process. The server scrubs again on ingest.

## Claude Agent SDK

```ts
const tracker = fm.startRun();
const hooks = fm.createClaudeAgentHooks(tracker); // PreToolUse, PostToolUse, PostToolUseFailure
const output = await yourAgent(prompt, hooks);
const result = await tracker.finish(output);
if (result.recorded) {
  console.log(result.report.status); // "healthy", "caveat" or "silent_failure"
}
```

## Develop

```bash
npm ci
npm test
```

## License

MIT OR Apache-2.0
