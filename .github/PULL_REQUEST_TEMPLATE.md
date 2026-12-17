## Summary

- What changed and why?

## Security & Architecture Checklist

- [ ] No raw `UnredactedRun` payloads are persisted, logged, synced, or exposed over MCP/HTTP.
- [ ] Capture adapters (`wrap`, `hook`, `proxy`, SDK) remain strictly fail-open.
- [ ] `audit_events` hash-chain integrity is preserved.
- [ ] `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` pass.
- [ ] If UI or SDK files changed: `web` build and `sdks/typescript` tests pass.
