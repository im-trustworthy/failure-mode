# Contributing to FailureMode

Thank you for contributing to **FailureMode**!

## Development Prerequisites

- **Rust** (stable 1.94+ via [rustup](https://rustup.rs))
- **Node.js** (20+) & `npm` (for `web/`, `sdks/typescript/`, and `examples/scenarios/`)
- **Python** (3.9+) for `sdks/python/`

## Repository Layout

```text
crates/
  fm-core/       Domain models, UnredactedRun -> RedactedRun boundary, OTLP JSON & Protobuf/gzip
  fm-redact/     Crypto key, seed phrase, token, URL-credential, email, SSN & card-number redaction
  fm-detect/     Tier-1 deterministic/statistical detection, replay fixtures & contract proposals
  fm-critic/     Tier-2 critic: offline rule checker by default (DeterministicReplay); opt-in Gemini or OpenAI-compatible/VPC model
  fm-report/     Dual-audience Operator + Engineering report & Slack Block Kit exporters
  fm-store/      SQLite WAL persistence (Store trait), tenant isolation, outbox, audit chain
  fm-capture/    Zero-code capture: MCP stdio wrapper, Claude hooks, streaming LLM proxy
  fm-server/     Single failuremode binary (Axum API, MCP server, issue triage, daemon, doctor)
sdks/typescript/ Zero-dependency @failuremode/sdk
sdks/python/     Standard-library-only failuremode package
web/             Embedded React + Vite Operator & Engineering dashboard
deploy/          Production Docker Compose, Caddy TLS, Prometheus, and Kubernetes manifests
```

## Running the Full Test & Quality Suite

Before opening a pull request, make sure every check passes locally:

```bash
# 1. Rust workspace unit & integration tests (all 8 crates)
cargo test --workspace

# 2. Strict Clippy (warnings denied) and formatting check
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check

# 3. TypeScript SDK tests
(cd sdks/typescript && npm ci && npm test)

# 4. Dashboard typecheck & production bundle (embedded into failuremode binary)
(cd web && npm ci && npm run typecheck && npm run build)

# 5. Python SDK tests (standard library only)
PYTHONPATH=sdks/python/src python3 -m unittest discover -s sdks/python/tests -v

# 6. Nothing internal in tracked files (to-do markers, personal paths, credentials)
bash scripts/check-public.sh

# 7. The installer, against pretend releases served from this computer
sh scripts/test-install.sh

# 8. The whole user journey, from install to removal (needs web/ built, see step 4)
bash scripts/e2e.sh
```

`scripts/e2e.sh` is the list of promises FailureMode makes to a person, written as one test: install, first run, connect, alerts, pause, companion down, team hub, plugin, removal.
It uses a scratch home folder and its own ports, talks only to `127.0.0.1`, and stops what it started, so it is safe on a computer where FailureMode is in use.
With no argument it builds the debug program first; pass a path to test a program you already built.
A change to something a person sees or relies on (a command's words, an exit code, what is kept, counted or shown) should add or update a check there.

`cargo build` works without the dashboard: if `web/dist` is missing, the binary serves a placeholder page. Build `web/` first when you want the real dashboard embedded.

To run check 6 on every commit and push:

```bash
git config core.hooksPath .githooks
```

It uses [gitleaks](https://github.com/gitleaks/gitleaks) for credentials when it is installed. Test fixtures that look like credentials are allowlisted in `.gitleaks.toml`, and every one of them must be synthetic.

## Non-Negotiable Architecture Rules

1. **Preserve the Redaction Boundary:** Storage, critics, sync, MCP tools, and exporters must *only* accept `RedactedRun` (or scrubbed text). Never persist or log raw `UnredactedRun` payloads.
2. **Keep Capture Fail-Open:** After any change to `fm-capture` (`wrap`, `hook`, `proxy`) or `@failuremode/sdk`, an unreachable companion must not block or crash the watched agent. Add or update a test that shows it.
3. **Preserve Audit Chain Integrity:** Never mutate or delete rows in `audit_events`.
4. **Add Regression Tests:** Every bug fix or new detection rule should include a deterministic unit or integration test.

## Cutting a release

For maintainers. A release is made by pushing a tag. `.github/workflows/release.yml` does the rest.

**Before you tag.** Set `version` in the top-level `Cargo.toml` to the version you are releasing,
merge that, and make sure CI is green on that commit.

**Push the tag.**

```bash
git tag v0.1.0
git push origin v0.1.0
```

The tag must look like `v1.2.3`, or `v1.2.3-rc.1` for a pre-release, and the number must match the
version in `Cargo.toml`. If it does not, the first job fails and nothing is built.

**What the workflow does.** It checks the tag, then builds and smoke tests everything: four
binaries (macOS on Apple silicon and Intel, Linux on x86_64 and arm64), the container image for
amd64 and arm64, and the Python SDK. Each binary is started on the kind of machine it was built
for, and the installer is run against the finished files the way a user would run it. Only when
all of that has passed do the publish jobs run, so a failed build publishes nothing.

**What gets published, and where.**

| What | Where | A release (`v0.1.0`) | A pre-release (`v0.1.0-rc.1`) |
| --- | --- | --- | --- |
| Four `failuremode-<target>.tar.gz` archives, `SHA256SUMS` and `install.sh` | The GitHub release for the tag | Yes | Yes, marked as a pre-release |
| The container image | `ghcr.io/im-trustworthy/failure-mode` | Tags `0.1.0`, `0.1` and `latest` | Tag `0.1.0-rc.1` only |
| The Python SDK | PyPI | Only when the `PYPI_API_TOKEN` secret is set. A version already on PyPI is left as it is | No |

**A tag with a hyphen is a pre-release.** `latest` and the minor tag never point at one, and the
one-line installer does not pick it up, because it installs the latest full release. To install a
pre-release, name it:

```bash
curl -fsSL https://github.com/im-trustworthy/failure-mode/releases/download/v0.1.0-rc.1/install.sh \
  | FAILUREMODE_VERSION=v0.1.0-rc.1 sh
```

Cut a pre-release first when the workflow itself has changed.

**Check it.**

- The workflow run's summary lists the tag, the version, the oldest glibc each Linux binary runs
  on, and the container tags it published. It also says so when the Python SDK was not uploaded.
- `gh release view v0.1.0` shows the six files.
- Run the installer into a scratch folder and ask the result for its version:

  ```bash
  curl -fsSL https://github.com/im-trustworthy/failure-mode/releases/latest/download/install.sh \
    | FAILUREMODE_INSTALL_DIR=/tmp/failuremode-check sh
  /tmp/failuremode-check/failuremode --version
  ```

- `docker run --rm ghcr.io/im-trustworthy/failure-mode:0.1.0 --version` prints the same version.

**Undo a pre-release.**

```bash
gh release delete v0.1.0-rc.1 --cleanup-tag --yes
```

That deletes the GitHub pre-release and its tag. The container tag `0.1.0-rc.1` is separate: delete
that version on the package's page on GitHub. The workflow refuses to publish over a release that
already exists, so delete the old one before you push the same tag again.

The macOS binaries are not code signed or notarized yet, and no Homebrew tap or npm package is
published. [ROADMAP.md](ROADMAP.md) tracks both.

## Licensing

By contributing to FailureMode, you agree that your contributions will be dual-licensed under **MIT OR Apache-2.0**.
