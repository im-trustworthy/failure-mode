# FailureMode Architecture & Design Rationale

## 1. What Makes FailureMode Stand on Its Own

Most AI observability tools solve either **developer debugging** (raw trace waterfalls, prompt playgrounds) or **pre-deploy offline evals**. Neither solves the day-to-day operational reality when sales, ops, finance, treasury, and engineering teams run autonomous agents in production:

1. **Purpose-built for *silent* failures, not crashes.** Agents rarely crash with HTTP 500s. They swallow a rate limit on page 2 of a CRM query, return 10 clean records instead of 950, and reply *"Done!"* FailureMode pairs deterministic Tier-1 execution checks (swallowed tool errors, truncated pagination cursors, rolling median/MAD baseline drops, mission contract invariants) with a Tier-2 critic that checks the answer against the stated mission: an offline rule checker by default, or a separate model when you opt in.
2. **Dual-audience reporting as a first-class primitive.** Every non-healthy run compiles into two distinct reports from the same verified evidence:
   - **Operator Report (Plain English):** Status badge, 1–2 sentences on what happened, business impact, and next step (in dashboard & Slack Operator cards).
   - **Engineering Report (Diagnostic):** Deterministic issue fingerprint (`FM-XXXXXXXX`), occurrence count, affected users/hosts, failure taxonomy, baseline z-score, offending span IDs, and redaction metadata.
3. **Compile-time privacy boundary (`UnredactedRun` → `RedactedRun`).** Rust's type system makes it a compile-time error for storage, sync, critics, MCP tools, or report exporters to accept an unredacted run. Non-destructive redaction scrubs recognised private key blocks, labelled wallet keys, seed phrases, prefixed vendor keys and tokens, JWTs, credentials in URLs, auth headers and secret-named fields, email addresses, US Social Security numbers and card numbers while preserving public wallet addresses and transaction hashes. The boundary makes sure every run passes through the redactor. The redactor is pattern matching, not a guarantee: a secret in a form it does not recognise is stored and synced as written. The [reference](REFERENCE.md#what-is-scrubbed) lists what is scrubbed, what is not, and what is kept on purpose.
4. **Local-first to fleet-scale with one binary.** An individual runs `failuremode local` on a laptop with zero external dependencies. When Engineering is ready for fleet visibility, the same binary runs as `failuremode server` (Central VPC Hub), receiving store-and-forward, double-scrubbed runs with tenant isolation and a SHA-256 hash-chained audit log.

---

## 2. Prior Art

| Project | Pattern borrowed | What FailureMode does with it |
| :--- | :--- | :--- |
| **OpenTelemetry (OTLP/HTTP)** | Standard `/v1/traces` JSON, Protobuf & gzip ingestion | Native agent silent-failure semantics (swallowed tool errors, pagination cursors, rolling volume baselines) instead of passive span storage. |
| **Sentry / Raindrop / Laminar** | Deterministic issue fingerprinting & lifecycle (`open` / `resolved` / `ignored` + regressions) | Designed for partial-success & semantic agent failures, paired with dual Operator + Engineering Slack cards. |
| **Helicone / LiteLLM Proxy** | One-env-var reverse proxy onboarding (`XAI_BASE_URL`, `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`) | Runs fail-open locally or as a VPC sidecar with edge redaction and opt-in transient 429/5xx self-healing. Nothing is sent to an observability vendor; model requests still go to the provider they were addressed to. |
| **Braintrust** | Production failures → deterministic CI regression suites | Because runs are already compile-time scrubbed (`RedactedRun`), confirmed failures export safely into `failuremode replay` CI fixtures and tightened `MissionContract` proposals. |

---

## 3. Why Rust

1. **Single self-contained executable** with the React dashboard embedded (`rust-embed`) — zero Python venv, Node runtime, or runtime service sprawl on employee laptops or sidecar containers.
2. **Type-enforced security boundaries** (`UnredactedRun` → `RedactedRun`) verified at compile time.
3. **GC-free runtime with sub-millisecond hot paths** (measured in section 5) for always-on local daemons, stdio MCP wrappers (`failuremode wrap`), Claude hooks that start and exit on every tool call (`failuremode hook`), and streaming SSE reverse proxies (`failuremode proxy`).

---

## 4. Hardening Summary

- **No overwrite through the API & cross-tenant protection:** `409 Conflict` on duplicate/cross-tenant `run_id` reuse; idempotent same-tenant Hub sync (`save_synced_run`), which answers `200` to a duplicate and leaves the stored run unchanged. This is an API rule, not protection against someone who can write to the database file.
- **Hub sync re-checks:** Hub re-scrubs every persisted field and re-runs Tier-1 detection on the trace it receives, so a run sent as `Healthy` with a failing span still in its trace is corrected. A sender that removes the failing span first is not caught, the critic is not re-run on sync, and the re-scrub covers recognised secret shapes.
- **Fail-closed critic & VPC guardrails:** Critic errors degrade to `Caveat`, shown as Needs review (never `Verified`); `--critic-vpc-local` requires an explicit private `--critic-url` and refuses public LLM hosts.
- **Bounded resources & fail-open ingestion:** Drop-oldest `IngestQueue` (`?async=true`, `--otlp-async`), SQLite WAL age/size retention sweeper that leaves the `audit_events` hash chain in place (the chain detects one row edited or a row removed from the middle, not deletion of the newest rows, a full re-hash, or an edit to a run row), sliding-window auth-failure rate limiter (`429`), and HMAC-SHA256 verified Slack interactive callbacks.
- **Separation of privilege for agent remediation:** Built-in `failuremode mcp` has no tool that writes to GitHub or production. The contract proposal it returns is checked with `validate_contract_not_loosened` and is not saved. Its `save_contract` tool saves a contract in two calls, a preview and then the change with a one-time token, and is held to the same check; the HTTP API called directly has no such check. The check refuses what takes something away and an added rule that it recognises as cancelling an existing one. It compares words and cannot judge meaning, so the preview is for a person to read. `connect_agent` writes only `~/.claude/settings.json` on the tool server's own computer and a backup beside it, and `prove_it_works` only sample runs. A triage note records at most one pull request link per fingerprint. FailureMode never opens pull requests itself.

---

## 5. Measured Release Benchmarks (`cargo test -p fm-capture --test benchmark_tests --release`)

Measured on Apple Silicon (`release` profile, `--nocapture`):

| Hot Path | Sample Size | p50 Latency | p95 Latency | p99 Latency |
| :--- | ---: | ---: | ---: | ---: |
| **Edge Redaction + Tier-1 Detection** | 200 | **0.019 ms** | **0.043 ms** | **0.046 ms** |
| **MCP JSON-RPC Stdio Tap (`failuremode wrap`)** | 200 | **0.005 ms** | — | **0.021 ms** |
| **Streaming Fail-Open LLM Proxy RTT (`failuremode proxy`)** | 40 | **0.26 ms** | — | **0.54 ms** |

These are single-machine numbers from the benchmark test above, not a guarantee. Run the same command to measure your own hardware.
