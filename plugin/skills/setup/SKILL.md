---
name: setup
description: Set up FailureMode on this computer by talking it through, or finish a setup that was started. Use when the person says "set up FailureMode" or asks to install, connect or get started with FailureMode, when Claude Code reported that the failuremode program is missing, or when they want to join their team's hub, read the Inbox as an engineer, or rehearse a hub as an admin.
---

# Set up FailureMode

FailureMode watches the tool calls an agent makes and tells the person when an answer hides a
failed or cut-off tool call. It is one program, `failuremode`, that runs on the person's own
computer. This plugin already connects Claude Code to it. Your job is to get the program installed
and running, to do what is left of the setup, and to prove that it works.

## Start here: talk it through

If the FailureMode tools are loaded, the program is installed. Call `setup_status` first and tell
the person in two or three sentences where things stand. If the tools are not loaded, the program
is missing: go to "First, ask which seat".

Then work through `left_to_do` in order. Do only what is on that list, and ask one thing at a time.

- **A step with a tool.** `save_contract`, `connect_agent` and `prove_it_works` each take two
  calls. The first changes nothing and returns a preview. Show the person that preview as it is,
  any warning first, and call again with its `confirm_token` only after they say yes. The tool
  server checks the token. It cannot check that you showed the preview, so never skip it. If a
  call is refused, say why in its own words and do not try another way.
- **A step with no tool** is for the person: starting FailureMode, keeping it running, alerts. Use
  the section for their seat below, which asks before it runs anything.
- **Connecting.** This plugin already connects Claude Code, so `connect_agent` answers that there
  is nothing to do. For any other agent, call `find_agents` and say what to do by hand.
- **A contract.** Ask what the agent is for and what must never go wrong. Wait for the answer,
  and do not write rules the person did not give. Call `propose_contract_update` with their
  words as `description`. Show the draft, what it could not fill, and which rules the built-in
  checker can judge and which need a model-backed critic. Call `save_contract` only when they
  agree. Never loosen a saved contract, which includes removing or
  rewording an existing rule and adding one that cancels another: a person does that in the
  dashboard. These tools cannot delete a contract either; a person can, in the dashboard under
  Agents. The tool refuses the plain cases and cannot judge meaning, so show every preview in
  full. The `write-contract` skill has the detail.
- **Finish** with `prove_it_works`. It shows that FailureMode judges a hidden failure correctly,
  not that runs from the person's own agent are arriving. Then call `setup_status` again and say
  the last run it has seen from each agent. Give a short summary: what is now watched, what is
  not, how to undo each change, and where the dashboard is.

Say this about the limits, and do not promise more:

Verified means that none of the checks found a problem in what FailureMode could see. It does not
mean the answer is right. In an independent test of 157 synthetic agent sessions, FailureMode
flagged 40 of 63 runs that hid a problem (63%) and wrongly marked 3 of 62 honest runs as Silent
failure (5%). These are synthetic cases, not a measurement on your agents. On Claude Code, failed
commands from the shell, file reads and edits, and search are recorded and deliberately not
counted. A failing test followed by "all tests pass" is not caught. Rules written in words are
judged against a structured answer, or a list or table in a text answer. When the items cannot be
read, the rule is listed as not checked.

## Rules for every seat

- Ask before you install anything and before you create or edit a settings file. Say what you are
  about to do, then wait for a yes.
- Never ask for a key, never print one, and never read back a file that holds one. The person
  types keys into files themselves.
- Never pass a key as a command-line flag.
- Do not change the person's default model address or any API key.
- If a step fails twice, stop and show the error. Do not try something else.
- Finish with `failuremode doctor` and show the full output.
- Do not run `failuremode connect claude`. This plugin already provides the three hooks. Running
  that command adds a second copy to `~/.claude/settings.json`, and every run is then recorded
  twice. See "Reading doctor" below.
- Never stop a process yourself. If a copy of FailureMode is running in a terminal, ask the
  person to stop it.

## First, ask which seat

Ask this once and wait for the answer:

> Which of these describes you?
> 1. On my own computer. Just me, nothing shared.
> 2. Joining my team's hub. Someone else looks after it.
> 3. I am an engineer who works the Inbox and fixes agents.
> 4. I am the admin setting up the hub for a team.

Then follow the matching section.

## Install the program (seats 1, 2 and 4)

Run `failuremode --version`. If it prints a version, skip this section. If the command is
missing, install it. Say which way you are about to use and wait for a yes first. FailureMode
runs on macOS and Linux.

1. **First choice, the installer.** It downloads the latest release, checks its checksum, and
   puts one file at `~/.local/bin/failuremode`. It does not use `sudo` and does not edit the shell
   profile.

   ```bash
   curl -fsSL https://github.com/im-trustworthy/failure-mode/releases/latest/download/install.sh | sh
   ```

   Then run `~/.local/bin/failuremode --version`. If that prints a version, the install worked.
   An error from `curl`, or a message that ends "Nothing was installed or changed", means it did
   not.
2. **Second choice, only if the installer did not work: build from source.** This needs git, Rust
   1.94 or newer (`cargo`) and Node.js 20 or newer (`npm`). If one is missing, stop and ask before
   installing it. Ask where to keep the source folder. Then run:

   ```bash
   git clone https://github.com/im-trustworthy/failure-mode.git
   cd failure-mode
   (cd web && npm ci && npm run build)
   cargo install --path crates/fm-server --locked
   ```

   The first build takes a few minutes. It puts `failuremode` in `~/.cargo/bin`.

If `failuremode` is still not found by its short name, use the full path
(`~/.local/bin/failuremode` or `~/.cargo/bin/failuremode`) and tell the person the line to add to
their shell profile. Do not edit the profile yourself. This plugin looks in both folders, so its
hooks work either way.

## Seat 1: on my own computer

1. Install the program as above.
2. Run `failuremode install` so it runs in the background and starts by itself. Wait a few seconds.
3. Run `failuremode doctor`. The lines `daemon_liveness`, `redaction_self_test` and
   `sqlite_and_audit_chain` must say `[PASS]`. If one does not, show the line and stop.
4. Run `failuremode status` and read the **Claude Code** line. This plugin is the connection, so
   do not add another. If the line says "connected twice", show it and offer to run
   `failuremode disconnect claude` after a yes.
5. Tell the person to restart Claude Code so the plugin's hooks and tools load.
6. Run `failuremode doctor` again and show the full output. The last line should say
   `Overall status: HEALTHY`. If it says `NEEDS ATTENTION` or `ISSUES DETECTED`, say which lines
   are marked `[WARN]` or `[FAIL]` and what they say to do.

Do not turn on a hub, Slack, Linear or a model-backed critic. Everything stays on this computer.

When done, tell the person: how you installed it and where the program is, the page to open
(http://127.0.0.1:4318, which the `open_dashboard` tool or `failuremode open` opens in their browser), and that `prove_it_works` or the **Add sample runs** button on that page
shows a caught failure. Also tell them that `failuremode status` shows what it is doing, and `failuremode pause`
stops recording for a while.

## Seat 2: joining my team's hub

Say first what joining means: each run goes to the team's hub whole, after scrubbing, with every
tool call, its inputs and outputs, the final answer, and the person's login name and host name.
The scrubber removes the secrets it recognises. A secret in a form it does not recognise is sent
as written.

Ask for two things and wait: the hub address and the department name. Do not ask for the sync key.

1. Install the program as above.
2. Create `~/.config/failuremode/config.toml` with permissions 600 and these three lines. Use the
   person's answers for the first two and leave the third exactly as written:

   ```toml
   hub_url = "<the hub address>"
   department_id = "<the department>"
   enroll_token = "PASTE-SYNC-KEY-HERE"
   ```

   If the file already exists, show its `hub_url` and `department_id` lines only, and ask before
   changing it.
3. Ask the person to open that file in their editor, replace `PASTE-SYNC-KEY-HERE` with the sync
   key from their admin, and save. Wait until they say it is done. Do not open or print the file
   after that.
4. If `failuremode local` is running in a terminal, ask the person to stop it. Then run
   `failuremode uninstall` followed by `failuremode install`, and wait a few seconds.
5. Run `failuremode doctor`. The `config_and_hub_sync` line should say `[PASS]`. If it says
   `[WARN]`, the hub could not be reached. Ask whether the person is on the company network or VPN.
   Runs wait on this computer and are sent when the hub can be reached again.
6. Ask the person to set this plugin's **Department** option to the same department name, so
   Claude Code's runs are filed under it. They type `/plugin` in Claude Code and choose
   FailureMode.
7. Run `failuremode status` and read the **Claude Code** line. This plugin is the connection, so
   do not add another. If the line says "connected twice", show it and offer to run
   `failuremode disconnect claude` after a yes.
8. Tell the person to restart Claude Code.

When done, tell the person the page to open (http://127.0.0.1:4318, which the `open_dashboard`
tool or `failuremode open` opens in their browser; `hub` set to true, or `failuremode open --hub`,
opens the team's hub), that `failuremode status`
shows what it is doing, and that `failuremode pause` stops recording for a while.

## Seat 3: engineer who works the Inbox

The program must already be installed and running. Do not install or start it from this seat.

1. Run `failuremode doctor`. If the command is missing or `daemon_liveness` does not say `[PASS]`,
   stop and tell the person. Seat 1 sets that up.
2. This plugin already adds the FailureMode tool server to Claude Code. Do not run
   `claude mcp add failuremode`. That would list every tool twice.
3. Call `list_open_issues` with `escalated_only` set to true, then again without it.
4. Give a short table: the ID, the agent, the failure, how many hits, how many notes, and which
   issues are grouped as the same failure on more than one agent.

Read only until the person picks an issue. Then use the `work-inbox` skill.

The tool server reads the FailureMode database on this computer, `~/.failuremode/state.db`. For
the team's issues it has to run on the machine that holds the hub's database. Tell the person to
ask their admin where that is. To read the hub in a browser instead, they need the hub address
and a key with the Engineering grant, which they paste into the hub's **API Key** box themselves.

## Seat 4: admin setting up the hub

Run a rehearsal on this computer first. It uses throwaway keys and deploys nothing.

1. Install the program as above.
2. Check that ports 4418 and 4419 are free. If either is in use, stop and say so.
3. Create `~/failuremode-rehearsal` and write two random keys into `keys.env` there, readable only
   by the person, without printing them:

   ```bash
   (umask 077; printf 'export FAILUREMODE_ADMIN_KEY=%s\nexport FAILUREMODE_SYNC_API_KEY=%s\n' \
     "$(openssl rand -hex 24)" "$(openssl rand -hex 24)" > keys.env)
   ```

4. From that folder, with the keys loaded from `keys.env`, start the hub in the background:
   `failuremode server --host 127.0.0.1 --port 4419 --db ./hub.db`
5. From the same folder, with the keys loaded the same way, start a companion in the background:
   `failuremode local --port 4418 --db ./local.db --department demo --sync-to http://127.0.0.1:4419`
6. Fetch `http://127.0.0.1:4418/healthz` and `http://127.0.0.1:4419/healthz`. Both must answer, and
   the first must contain `"sync_enabled":true`. If not, show the last lines of the process output
   and stop.
7. Offer to run the demo against the rehearsal. It needs the source code and Node.js 20 or
   newer. If you installed with the installer, ask before you clone
   https://github.com/im-trustworthy/failure-mode.git. From the cloned folder, with
   `FAILUREMODE_HUB_API_KEY` set to the admin key from `keys.env` in the command's environment
   only:

   ```bash
   (cd sdks/typescript && npm ci && npm run build)
   cd examples/scenarios && npm ci
   npm run demo -- --local-url http://127.0.0.1:4418 --hub-url http://127.0.0.1:4419
   ```

   It should end with `ALL 5/5 SCENARIOS PASSED`.
8. Finish with `failuremode doctor --server http://127.0.0.1:4418` and show the output.

Rules for the rehearsal: bind only to 127.0.0.1, never print a key, and do not touch a FailureMode
already running on port 4318 or its files in `~/.failuremode`. Do not deploy anything to a server,
a container registry or a cluster.

When done, tell the person: the two pages to open (http://127.0.0.1:4419 for the hub,
http://127.0.0.1:4418 for the companion), that the admin key for the hub's **API Key** box is in
`~/failuremode-rehearsal/keys.env`, and how to stop both processes and delete the folder.

Putting the hub on a real server is the person's decision. Point them to `docs/guides/admin.md`
and `docs/guides/organization.md` in the repository. Tell them that once Slack is set up on the
real hub, they should press **Send Test Alert** in Settings once, to prove the alerts arrive.

## Reading doctor

Each line is one check, marked `[PASS]`, `[INFO]`, `[WARN]` or `[FAIL]`. The last line is the
verdict: `Overall status: HEALTHY`, `NEEDS ATTENTION` or `ISSUES DETECTED`, with the names of the
checks to look at.

- `[PASS]` on `daemon_liveness`, `redaction_self_test` and `sqlite_and_audit_chain` means the
  program is running and healthy.
- `claude_hooks` says how Claude Code is connected.
  - `[PASS]` with "connected through the FailureMode plugin" is what you want.
  - `[INFO]` with "No FailureMode hooks or plugin found" can appear when the plugin is turned on
    only inside one project, because the check reads `~/.claude/settings.json`. Tell the person it
    is expected. Do not run `failuremode connect claude`.
  - `[WARN]` with "connected twice" means the person ran `failuremode connect claude` before
    installing this plugin. Both copies of the hooks are active and every run is recorded twice.
    Claude Code also says so at the start of a session. Tell them, and offer to run
    `failuremode disconnect claude` after they say yes. That removes the copy in the settings
    file and keeps the plugin's.
- `[WARN]` on `capture` means recording is paused. `failuremode resume` turns it back on. Ask
  first: the person may have paused it on purpose.
- `[WARN]` on `hook_delivery` means runs are waiting to be sent, usually because the program was
  not running. They are kept and sent again by themselves.
- `[WARN]` on `system_problems` means FailureMode reports a problem of its own. The line says
  what it is and the next step. Show it to the person.

## Check that a run arrives

After the restart, ask the person to give Claude Code any small task that uses a tool, then open
http://127.0.0.1:4318. You can open it for them with the `open_dashboard` tool, or with
`failuremode open` in a shell if the tool is not there. Either way it only opens a page.
If it says FailureMode is not running, show that sentence and ask before starting anything. In a
remote session it gives the address instead: pass that on. A card for the run appears by itself.
If nothing appears, run `failuremode status` and show the output.
