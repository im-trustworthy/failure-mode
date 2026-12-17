# Admin

For the person rolling FailureMode out to a team or a company.

**When you finish:** a hub is running inside your network, your people have what they need to
connect, and Engineering has one Inbox for every agent.

**Time:** fifteen minutes to rehearse on one machine. Putting it on a server after that depends on
how your company deploys things.

**In a hurry?** Skip to [Hand this to your agent](#hand-this-to-your-agent). It runs the rehearsal
for you and stops before anything real.

## How the pieces fit

- Each person runs a **companion** on their own computer. It checks their agents and scrubs the
  secrets it recognises out of what it saw.
- One **hub** runs inside your network. Companions send it scrubbed runs, whole: every tool call
  with its inputs and outputs, the final answer, and the sender's login name and host name. The hub
  scrubs them again and runs the always-on checks again on the trace it received, so a run that
  arrives marked healthy with a failing tool call still in its trace is corrected. It does not run
  the critic again, and a sender who removes the failing call before sending is not caught.
- People open the hub in a browser with an **API key**. The key decides what they see.

It is the same program in both places: `failuremode local` on a laptop, `failuremode server` on the
hub.

## 1. Rehearse on one machine

Do this first. It takes a few minutes, uses throwaway keys, and shows you every moving part before
you touch a server.

Install FailureMode on your own computer if you have not yet:

```bash
curl -fsSL https://github.com/im-trustworthy/failure-mode/releases/latest/download/install.sh | sh
```

[Just me](solo.md#1-install-it) explains what the installer does, and how to build from source if
there is no release for your computer.

Make two keys and keep them in a file only you can read:

```bash
mkdir -p ~/failuremode-rehearsal && cd ~/failuremode-rehearsal
(umask 077; printf 'export FAILUREMODE_ADMIN_KEY=%s\nexport FAILUREMODE_SYNC_API_KEY=%s\n' \
  "$(openssl rand -hex 24)" "$(openssl rand -hex 24)" > keys.env)
```

Terminal 1, the hub:

```bash
cd ~/failuremode-rehearsal && source keys.env
failuremode server --host 127.0.0.1 --port 4419 --db ./hub.db
```

Terminal 2, a companion that reports to it:

```bash
cd ~/failuremode-rehearsal && source keys.env
failuremode local --port 4418 --db ./local.db --department demo --sync-to http://127.0.0.1:4419
```

Open [http://127.0.0.1:4419](http://127.0.0.1:4419), click **API Key**, and paste the admin key
from `keys.env`. The hub is empty until a companion sends it something.

Terminal 3, some runs to look at. The demo runs from the source code, so clone the repository if
you installed with the installer. Build the demo once as described under
[See it catch four failures](../../README.md#see-it-catch-four-failures), then:

```bash
source ~/failuremode-rehearsal/keys.env
cd examples/scenarios
FAILUREMODE_HUB_API_KEY="$FAILUREMODE_ADMIN_KEY" npm run demo -- \
  --local-url http://127.0.0.1:4418 --hub-url http://127.0.0.1:4419
```

It ends with `ALL 5/5 SCENARIOS PASSED`. The runs appear on the companion at
[http://127.0.0.1:4418](http://127.0.0.1:4418) and, a few seconds later, on the hub, marked
**Synced from local**. One of the scenarios presses **Send to Engineering**, so the hub's
**Engineering → Inbox** already has a row with a note on it, marked as waiting.

When you have seen enough, stop both terminals and delete the `~/failuremode-rehearsal` folder.

## 2. Put the hub on a server

Pick one. [Deploy FailureMode in your organization](organization.md) has every step, with
screenshots.

| Your setup | Use | Where |
| --- | --- | --- |
| A single server or VM | The `failuremode server` command behind your own TLS | [Start the hub](organization.md#2-start-the-hub) |
| Docker | The Compose file in `deploy/`, with Caddy for TLS and Prometheus | [Docker Compose](organization.md#4-docker-compose) |
| Kubernetes | The manifest in `deploy/kubernetes/`, with companions as sidecars | [Kubernetes](organization.md#5-kubernetes) |

Docker and Kubernetes use one container image, `ghcr.io/im-trustworthy/failure-mode`. Each release
publishes it for amd64 and arm64 under three tags: the version, such as `0.1.0`, the minor line,
such as `0.1`, and `latest`. Pin the version on a real hub, so an upgrade happens when you choose.
[The container image](organization.md#the-container-image) has the detail.

Three rules, whichever you choose:

- Generate fresh keys of at least 20 random characters. Keep them in your secrets manager.
- Pass keys as environment variables, never as command-line flags. A flag shows up in the process
  list.
- Put TLS in front of the hub before anyone outside the server can reach the port.

Six things to know about what a hub holds:

- **Who ran each run.** Every run carries the sender's login name and host name. A person can set
  `FAILUREMODE_USER` and `FAILUREMODE_HOST_ID` in the environment their agent starts from to send
  something else.
- **Alert settings are stored in clear text.** The Slack webhook addresses, the Slack signing
  secret and the Linear API key you save in Settings sit in the hub's database as typed. The
  dashboard does not show them again. Protect the database file and its backups.
- **`/healthz` answers without a key.** Without a valid key it says only that the hub is up and
  that it is a hub. With one it also returns the version, whether sync is on, the critic
  provider's name, queue figures and the hub's own problem list without the technical detail.
- **Scrubbing is pattern matching, not a guarantee.** A secret in a form the scrubber does not
  recognise arrives at the hub as written. [The reference](../REFERENCE.md#what-is-scrubbed)
  lists what is scrubbed, what is not, and what is kept on purpose.
- **The database files are private to the account that runs the hub.** The hub sets them to
  owner-only each time it opens them. It does not change the folder you put them in.
- **Runs are kept for 90 days, with no size limit.** `--retention-days` and `--max-db-mb` change
  that. Both remove runs only: Inbox rows, notes and audit entries are kept.

## 3. Give people access

Open the hub, enter the admin key, switch to **Engineering**, and choose **Access**. Create one key
per person. The key is shown once, when you create it.

| Person | Grant | Department | What they can do |
| --- | --- | --- | --- |
| Someone who reads results on the hub | Operator | Theirs | See the plain-language card for runs in their department, send a run to Engineering, and mark a flag as right or wrong. Their **This Was Expected** saves a note and quiets nothing |
| Someone who fixes agents | Engineering | Theirs, or blank for all | The Inbox, traces, fleet and audit. Their **This Was Expected** also quiets that type of failure on that agent and tool for the department |
| Another admin | Admin | Blank | Everything, including this screen |
| A laptop or a pod sending runs | Sync | Its department | Upload only. No dashboard |

![The Access screen on a hub: a form with a name, a department and the five grants, above the list of existing keys.](images/hub-access.png)

A key with a department reads only that department's runs, issues, contracts and audit entries.
Leave the department blank only for someone who should see everything. [Dashboard workspaces and access](../ACCESS.md) has the detail.

## 4. Send everyone their handout

Most people never open the hub. They install the companion and use the page on their own computer.
Send each of them this:

> **Set up FailureMode (10 minutes)**
>
> 1. Follow this guide: [Join your team](team-member.md)
> 2. Hub address: `https://your-hub-address`
> 3. Your department: `your-department`
> 4. Your sync key: sent to you separately, through the password manager
>
> The guide has a section you can paste into your coding agent, and it does the setup for you.

Send your engineers the [Engineer](engineer.md) guide, with the hub address and their Engineering
key.

## 5. Connect the tools your team already uses

All of these are under **Engineering → Settings** on the hub, and all are optional.

- **Slack.** Paste an incoming webhook for the people who use agents, and another for Engineering.
  FailureMode posts once for each new problem, not for every repeat. It also posts to the
  Engineering channel the first time a person presses **Send to Engineering** on a run.
- **Linear.** Paste an API key and choose a team. Engineers can then turn an Inbox row into a
  ticket with one button. With automatic tickets switched on, a run sent to Engineering gets a
  ticket too, unless its issue already has one.
- **Redaction.** Under **Engineering → Redaction**, teach FailureMode the shape of your own
  secrets, such as an internal token format. Paste a fake example of a key. FailureMode keeps its
  shape, which is the prefix and the length that follows, and discards the example. A field name or
  an exact phrase is kept as typed. Never paste a real secret: an example that reads as a key but has no
  recognisable prefix is refused, and one made of ordinary words would be taken for a field name
  and shown as typed. Do this before people rely on the hub: the built-in scrubber
  removes the secret shapes it recognises, and anything else is stored as written.

**Press Send Test Alert once.** After you save a webhook, press **Send Test Alert** under the Slack
settings. It sends a short test message to every saved alert channel and shows what each one
answered, for example `Slack engineering channel: delivered (HTTP 200)`. Do this before you tell
people the hub is ready. Without it, the first you hear of a mistyped webhook is a person whose
escalation reached nobody.

If no alert channel is set up at all, **Send to Engineering** still saves the note to the Inbox,
and tells the person who pressed it: "Saved to the Inbox. No alert channel is set up, so nobody was
notified."

## 6. Check it

- On a laptop, `failuremode doctor` shows `[PASS]` next to `config_and_hub_sync`.
- On the hub, **Engineering → Fleet** lists each agent and the computers that have synced.
- On the hub, **Engineering → Audit** reports a valid chain. That check finds an audit entry that
  was edited or removed from the middle. It is not protection against someone who can write to the
  database.
- Press **Send to Engineering** on a card on a laptop. A few seconds later the note is on a row in
  the hub's **Inbox**, marked as waiting. Under the note, the row says whether the alert was
  delivered, and the alert is in your Engineering Slack channel.
- On the hub, **Engineering → Settings → System status** says "FailureMode reports no problems of
  its own."

## When the hub itself has a problem

A hub that cannot do its job says so. It does not fail quietly.

- **A notice on every page**, for everyone who opens the hub: "FailureMode has a problem", with
  the first problem named. Engineers get a **See system status** button. Operators are told to ask
  Engineering.
- **Settings → System status** lists each problem: what is failing, how many times, since when,
  the last error, and what to do. It covers alerts that did not arrive, Linear tickets that were
  not created, runs that could not be saved or were dropped because too many arrived at once, the
  audit log, the database, and a second-opinion critic that is failing.
- A problem clears by itself the next time the same thing works, and stays under **Resolved in
  the last 24 hours**. The list is kept in memory, so it starts empty after a restart.
- `GET /healthz` carries the same list, in `system_problems`, for your own monitoring.

![A hub with a problem: the notice across the top, and System status in Settings listing the Slack alerts that are failing, with the count, the last error (HTTP 404) and what to do.](images/system-status-problem.png)

On a laptop, `failuremode doctor` reports the same problems for that computer.
[The README](../../README.md#failuremode-itself-has-a-problem) explains each check.

## Pause, stop or remove

Pausing is for laptops. A hub has no pause: stop the service or the container instead. On a
person's computer, `failuremode pause`, `failuremode stop` and `failuremode remove` are covered in
[Pause, stop or remove](pause-stop-remove.md). Send people that page along with the handout, so
nobody has to ask how to switch it off.

## Hand this to your agent

This prompt has your agent run the rehearsal from step 1 on your own computer. It does not deploy
anything to a server.

```text
Please run a FailureMode rehearsal on this computer so I can see how a hub and a companion work
together before I deploy it for my team. FailureMode watches the tool calls agents make and flags
answers that hide a failed or cut-off tool call. Everything in this rehearsal stays on this
computer and uses throwaway keys.

Do these steps in order, telling me what you are doing as you go.

1. Run `failuremode --version`. If it prints a version, go to the next step. If the command is
   missing, install it. Say which way you are about to use and wait for my yes first.
   First choice, the installer. It downloads the latest release, checks its checksum, and puts
   one file at ~/.local/bin/failuremode. It does not use sudo and does not edit my shell
   profile:
     curl -fsSL https://github.com/im-trustworthy/failure-mode/releases/latest/download/install.sh | sh
   Then run `~/.local/bin/failuremode --version`. If that prints a version, the install worked.
   Second choice, only if the installer did not work: build from source. This needs git, Rust
   1.94 or newer (cargo) and Node.js 20 or newer (npm). If one is missing, stop and ask me
   before installing it. Clone https://github.com/im-trustworthy/failure-mode.git into a folder
   I can find again, then from that folder run:
     (cd web && npm ci && npm run build)
     cargo install --path crates/fm-server --locked
   If `failuremode` is still not found by its short name, use the full path
   (~/.local/bin/failuremode or ~/.cargo/bin/failuremode) and tell me the line to add to my
   shell profile. Do not edit the profile yourself.
2. Check that ports 4418 and 4419 are free. If either is in use, stop and tell me.
3. Create ~/failuremode-rehearsal and write two random keys into keys.env there, readable only by
   me, without printing them:
     (umask 077; printf 'export FAILUREMODE_ADMIN_KEY=%s\nexport FAILUREMODE_SYNC_API_KEY=%s\n' \
       "$(openssl rand -hex 24)" "$(openssl rand -hex 24)" > keys.env)
4. Start the hub in the background from that folder, with the keys loaded from keys.env:
     failuremode server --host 127.0.0.1 --port 4419 --db ./hub.db
5. Start a companion in the background from the same folder, with the keys loaded the same way:
     failuremode local --port 4418 --db ./local.db --department demo --sync-to http://127.0.0.1:4419
6. Fetch http://127.0.0.1:4418/healthz and http://127.0.0.1:4419/healthz. Both must answer, and
   the first must contain "sync_enabled":true. If not, show me the last lines of the process
   output and stop.
7. Run the demo against the rehearsal. It needs the source code and Node.js 20 or newer. If you
   installed with the installer, ask me before you clone
   https://github.com/im-trustworthy/failure-mode.git. From the cloned folder, with
   FAILUREMODE_HUB_API_KEY set to the admin key from keys.env in the command's environment only:
     (cd sdks/typescript && npm ci && npm run build)
     cd examples/scenarios && npm ci
     npm run demo -- --local-url http://127.0.0.1:4418 --hub-url http://127.0.0.1:4419
   It should end with "ALL 5/5 SCENARIOS PASSED".

Rules:
- Bind only to 127.0.0.1. Do not expose either port to the network.
- Never print a key, and never pass one as a command-line flag.
- Do not touch a FailureMode already running on port 4318 or its files in ~/.failuremode.
- Do not deploy anything to a server, a container registry or a cluster.

When you are done, tell me: the two pages to open (http://127.0.0.1:4419 for the hub and
http://127.0.0.1:4418 for the companion), that the admin key for the hub's "API Key" button is in
~/failuremode-rehearsal/keys.env, and how to stop both processes and delete the folder when I have
finished looking.
```
