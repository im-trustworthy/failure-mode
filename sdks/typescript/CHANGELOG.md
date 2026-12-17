# Changelog

All notable changes to `@failuremode/sdk` are recorded here.

## 0.1.0

First public version.

- `FailureModeClient` with `submitRun`, `startRun` / `RunTracker`, and `wrapAgent`.
- `wrapAgent` fails open by default: if the agent function succeeds but its run cannot be
  reported, the call resolves with the agent's `output` and `analysis: null`. Pass
  `failOpen: false` (on the client or per call) to make a reporting failure throw; with the
  literal `failOpen: false` in the call options the result type narrows to a non-null `analysis`.
- An error thrown by the agent function is always rethrown as is.
- `submitRun` and `RunTracker.finish` always throw on a reporting failure.
- A paused FailureMode is a normal answer, never an exception. `RunFinishResult` is
  `RecordedRunResult | NotRecordedRunResult`: check `recorded` before reading `report`. A
  paused answer has `recorded: false`, `paused: true`, `status: "paused"` and `report: null`.
  A server that queues runs answers with `queued: true` and `status: "queued"`.
- `wrapAgent` results carry `recorded`, `paused` and `queued`. In fail-open mode `analysis`
  is `null` whenever there is no report.
- One line through `caveatWriter` when a run was not recorded: paused, unreachable, refused,
  a server error, or an answer the SDK could not read. Written once while the problem lasts.
- A success status without a run report is a `FailureModeError` with `unreadable: true`,
  never a recording.
- Edge secret redaction before a run leaves the process, and OTLP GenAI export.
- Claude Agent SDK hooks through `createClaudeAgentHooks`.
