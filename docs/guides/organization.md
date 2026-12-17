# Deploy FailureMode in your organization

Each laptop or agent pod runs `failuremode local`. It scrubs secrets, then forwards the redacted run to one `failuremode server` inside your network. The hub scrubs again and re-runs the always-on checks on the trace it receives, so a run sent as healthy with a failing tool call still in its trace is corrected, and a recognised secret the sender left in is removed. A sender that removes the failing call before sending is not caught, the critic is not run again on the hub, and a secret in a form the scrubber does not recognise is stored as written.

This page is the deployment detail. If you are starting out, read [Admin](admin.md) first: it
walks through a rehearsal on one machine, who gets which key, and what to send your team.

Keep API keys in environment variables. A key passed as a command-line flag shows up in `ps`.

## 1. Create two keys

Use at least 20 random characters. One key is the hub admin key. The other is the sync key that local nodes present when they upload.

```bash
export FAILUREMODE_ADMIN_KEY="$(openssl rand -hex 24)"
export FAILUREMODE_SYNC_API_KEY="$(openssl rand -hex 24)"
```

Store both in your secrets manager. The admin key is what operators paste into the dashboard. The sync key is what each companion uses. They are different keys on purpose.

## 2. Start the hub

```bash
failuremode server \
  --host 127.0.0.1 \
  --port 4319 \
  --db /var/lib/failuremode/hub.db
```

`FAILUREMODE_ADMIN_KEY` and `FAILUREMODE_SYNC_API_KEY` are read from the environment. The hub registers the sync key on startup, so a companion that presents the same value can upload. Bind `127.0.0.1` for a local trial. In a VPC, bind `0.0.0.0` and terminate TLS at your load balancer or at the Caddy proxy in `deploy/`.

Open [http://127.0.0.1:4319](http://127.0.0.1:4319). The hub asks for the admin key before it will show runs. The field placeholder is a hint. The key stays in `sessionStorage` for that browser tab.

![The hub asking for an API key before it shows any runs](images/hub-api-key.png)

## 3. Point a companion at the hub

```bash
failuremode local \
  --host 127.0.0.1 \
  --port 4318 \
  --department sales \
  --sync-to http://127.0.0.1:4319
```

`FAILUREMODE_SYNC_API_KEY` must be set in that process. Runs queue in SQLite if the hub is unreachable, then drain when it comes back. Sync is every few seconds.

A laptop that runs the companion in the background reads the same three values from
`~/.config/failuremode/config.toml` instead of flags: `hub_url`, `department_id` and
`enroll_token`, which is the sync key. [Join your team](team-member.md) is the guide to send
people.

After the first sync, Operator cards on the hub say **Synced from local**.

![The hub's Operator view after companions sync: the 14-day chart of flagged runs for each agent, above a card marked Synced from local](images/hub-operator.png)

Engineering → Fleet groups agents by department, shows which hosts synced, and counts scrubbed secrets. The crypto row below scrubbed 7 values and still kept the public failure.

![The hub's Fleet screen: one row per agent with its department, host and health](images/hub-fleet.png)

The screenshots show a hub and a companion on one machine with demo keys. Generate your own keys before anyone else can reach the port.

Company-specific secret shapes go under Engineering → Redaction. Paste a fake example of a key. FailureMode keeps its shape, which is the prefix and the length that follows, and discards the example. A field name or an exact phrase is kept as typed. Never paste a real secret: an example that reads as a key but has no recognisable prefix is refused, and one made of ordinary words would be taken for a field name and shown as typed.

![The Redaction screen: a form that takes a name and a fake example, above the list of active rules](images/engineering-redaction.png)

## The container image

Docker Compose and Kubernetes both run one image:

```text
ghcr.io/im-trustworthy/failure-mode
```

Each release publishes it for `linux/amd64` and `linux/arm64`, under three tags.

| Tag | What it points at |
| --- | --- |
| `0.1.0` | That exact release. It never moves |
| `0.1` | The newest release in the 0.1 line |
| `latest` | The newest full release |

Pin the exact version on a real hub, so an upgrade happens when you choose.

The image runs as a non-root user, keeps its database in `/data`, and starts the hub on port 4319
unless you give it another command. The same image runs `failuremode local` and
`failuremode proxy` as sidecars.

The image is published when a release is. To run your own checkout instead, build it from the
`Dockerfile` at the top of the repository. Docker Compose does that for you with `--build`.

## 4. Docker Compose

`deploy/docker-compose.yml` runs the hub, Caddy for internal TLS, and Prometheus. From `deploy/`:

```bash
export FAILUREMODE_ADMIN_KEY="$(openssl rand -hex 24)"
export FAILUREMODE_DASHBOARD_URL=https://failuremode.internal:8443
export FAILUREMODE_IMAGE_TAG=0.1.0
docker compose up -d
```

That pulls `ghcr.io/im-trustworthy/failure-mode:0.1.0`. Leave `FAILUREMODE_IMAGE_TAG` unset and it
pulls `latest`. To build the image from your checkout instead of pulling it:

```bash
docker compose up -d --build
```

Caddy (`deploy/Caddyfile`) terminates TLS for `failuremode.internal` and proxies to the hub on port 4319. The compose file publishes Caddy on host port 8443. Set `FAILUREMODE_DASHBOARD_URL` to the address people type into the browser, port included, so the links in Slack alerts open the right page. Prometheus scrapes `/metrics` on the internal network; Caddy does not expose that path.

Export `FAILUREMODE_SYNC_API_KEY` as well before `docker compose up` and the hub registers it as the sync key. The compose file passes both keys through from your shell and stores neither. If you leave the sync key unset, create a sync-scoped key on the Access screen before pointing companions at the hub.

## 5. Kubernetes

`deploy/kubernetes/hub-and-sidecar.yaml` is the same layout as a pod. The hub and both sidecars
use `ghcr.io/im-trustworthy/failure-mode:latest` in the file as it ships. Change `latest` to a
version, such as `0.1.0`, in all three places before you apply it to a real cluster.

- A single-replica hub with a persistent disk, namespace `failuremode`, secrets from `failuremode-hub-secrets`. Create that secret with `FAILUREMODE_ADMIN_KEY` and `FAILUREMODE_SYNC_API_KEY` before you apply the manifest, along with the two namespaces.
- An agent pod with a `failuremode local` sidecar and a `failuremode proxy` sidecar.
- The agent container sets `OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318` and `XAI_BASE_URL=http://127.0.0.1:4320`.
- The local sidecar syncs to `http://failuremode-hub.failuremode.svc.cluster.local:4319` with `FAILUREMODE_SYNC_API_KEY` from the secret `failuremode-sync-key` (key `sync_key`) in the agents' namespace. It must hold the same value as the hub's.

Give each department its own `--department` value. A key with a department reads only that department's runs, issues, contracts and audit entries: a sales key does not read treasury runs.

Apply it with your cluster's secret objects filled in:

```bash
kubectl apply -f deploy/kubernetes/hub-and-sidecar.yaml
```

## 6. What good looks like

`failuremode doctor` on a laptop should end with `Overall status: HEALTHY`, with `[PASS]` next to `config_and_hub_sync`. That check also tries the laptop's sync key against the hub, and says so plainly when the hub turns it down. On the hub, Fleet should show `hub_synced` for nodes that have uploaded, and the audit page should report a valid hash chain. A sender that tries to upload an unredacted private key will show `[REDACTED:...]` on the hub, because the hub scrubs again at ingress.

Know what those checks cover. The audit chain detects one entry that was edited, or an entry removed from the middle. It does not detect deletion of the newest entries, a change by someone who recomputes the hashes, or an edit to a run, so it is not protection against someone with write access to the database. The hub stores the sender's login name and host name with every run, keeps Slack webhook addresses, the Slack signing secret and the Linear API key in clear text in its database, answers `GET /healthz` without a key (with only the status and the mode for a caller who has no valid key), and by default keeps runs for 90 days with no size limit. A run that a companion sends twice is answered `200` and stored once. [SECURITY.md](../../SECURITY.md) lists each of these with what to do about it.

Check the alerts before people rely on them. After you save a Slack webhook under Engineering → Settings, press **Send Test Alert**. It sends a short test message to every saved alert channel and shows what each one answered. From then on, the first **Send to Engineering** on a run alerts the engineering Slack channel, the combined Slack webhook and the generic webhook, whichever are set up, and the person who pressed the button is told whether it arrived.

If the hub cannot do part of its job, it says so: a notice on every page, the list under **Settings → System status**, and the `system_problems` field of `GET /healthz`. [Admin](admin.md#when-the-hub-itself-has-a-problem) describes what is covered.

## 7. Rehearse it on one machine

Before you deploy anything, you can run a hub, a companion and the demo scenarios side by side and watch scrubbed runs arrive at the hub. Build the demo first, as described under "See it catch four failures" in the [README](../../README.md#see-it-catch-four-failures). The keys below are throwaway values for this rehearsal. Never use them on a hub anyone else can reach.

Terminal 1, the hub:

```bash
FAILUREMODE_ADMIN_KEY=fm_live_demo_admin_key_123456 \
FAILUREMODE_SYNC_API_KEY=fm_live_demo_sync_key_123456 \
failuremode server --host 127.0.0.1 --port 4419 --db /tmp/failuremode-demo-hub.db
```

Terminal 2, a companion that syncs to it:

```bash
FAILUREMODE_SYNC_API_KEY=fm_live_demo_sync_key_123456 \
failuremode local --port 4418 --db /tmp/failuremode-demo-local.db --sync-to http://127.0.0.1:4419
```

Terminal 3, the scenarios, from `examples/scenarios`:

```bash
npm run demo -- \
  --local-url http://127.0.0.1:4418 \
  --hub-url http://127.0.0.1:4419 \
  --hub-api-key fm_live_demo_admin_key_123456
```

With `--hub-url`, the demo adds a fifth check after the four scenarios. It confirms that the runs reached the hub, that the made-up secrets from the treasury scenario are absent on both nodes, and that the hub's audit chain is valid. It ends with `ALL 5/5 SCENARIOS PASSED`.

Open [http://127.0.0.1:4419](http://127.0.0.1:4419), click **API Key**, and enter the admin key from terminal 1. Each synced run lists where it was scrubbed: `edge`, `local_ingress`, then `hub_ingress`.

When you are done, stop both processes and delete the two files in `/tmp`.
