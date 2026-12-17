# FailureMode reference

The [README](../README.md) is the short version. This page is the long one: every command, what is
scrubbed, what is detected, how alerts work, and what a hub does with the runs it receives. For
step-by-step setup with screenshots, use the [guides](guides/README.md).

## Commands

`failuremode` is one binary. Every command below takes `--help`.

| Command | What it does |
| --- | --- |
| `failuremode local` | The local companion. Listens on `127.0.0.1:4318`, stores runs in `~/.failuremode/state.db`, and serves the dashboard. No sign-in. `--open` opens the dashboard in your browser once it is running. |
| `failuremode open [inbox \| FM-XXXXXXXX \| <run id>]` | Opens this computer's dashboard in the default browser. `inbox` opens the Inbox, an issue ID such as `FM-83BD57B5` opens that issue, and a run ID opens that run, with the same links as **Copy link**. It finds the address itself: `--server` (or `FAILUREMODE_URL`), else the port the background service was installed on, else `http://127.0.0.1:4318`. A companion started by hand on another port needs `--server`, such as `failuremode open --server http://127.0.0.1:4400`. If FailureMode is not running, it opens nothing, says so, names the command that starts it (`failuremode start` when the background service is installed, otherwise `failuremode local`) and exits with code 1. Over SSH, on Linux with no screen, or when no browser opener is found, it prints the address with a sentence instead of opening it. `--print` prints only the address and opens nothing, for remote shells and scripts; it exits with code 1 when nothing answers there, and still prints the address. `--hub` opens the team hub this computer sends its runs to, found from the address the background service was installed with, `FAILUREMODE_SYNC_TO`, `FM_HUB_URL`, then `hub_url` in `~/.config/failuremode/config.toml`. It says so when no hub is set up or the hub does not answer. Without `--hub`, `open` always means this computer. `--hub` and `--server` cannot be used together. |
| `failuremode server` | The hub for a team. Listens on `0.0.0.0:4319`, requires API keys, and limits a key that has a department to that department's data. |
| `failuremode connect claude` | Adds the FailureMode hooks to Claude Code's `~/.claude/settings.json`, after writing a timestamped backup. It writes a new backup each time it changes the file, and changes nothing, with no backup, when the hooks are already there. It keeps the newest 5 backups it made beside the file and deletes its older ones. It never deletes a backup it did not make. |
| `failuremode connect mcp` | Rewrites one server in an MCP config file so it starts through `failuremode wrap`, after writing a backup. |
| `failuremode disconnect claude` / `disconnect mcp` | Undoes `connect`: takes the hooks out of Claude Code's settings, or puts a wrapped MCP server back to its original command. Both write a backup first. |
| `failuremode hook` | The hook command Claude Code and Grok run after each tool call and when the agent stops. Reads the event on stdin. |
| `failuremode wrap -- <command>` | Runs a stdio MCP server and records each tool call that passes through. |
| `failuremode wrap-http` | The same for a remote Streamable HTTP or SSE MCP server. Listens on port `4322`. |
| `failuremode proxy` | A streaming reverse proxy for model traffic (xAI, Anthropic, OpenAI, or a custom `--upstream`). Listens on port `4320`. |
| `failuremode mcp` | The tool server: an MCP server over stdio for a coding or triage agent. Twelve tools and four prompts, listed under [The tool server](#the-tool-server). Seven tools only read. `post_triage_note` writes a scrubbed, audited triage note on an issue. Three setup tools change something, each after a preview. `open_dashboard` opens the dashboard in a browser. The tools for issues read a database file (`--db`), not the hub API. The setup tools talk to the companion at `--server` (default `http://127.0.0.1:4318`), with `--api-key` when it asks for a key. It never writes to a repository. |
| `failuremode replay <fixture.json...>` | Re-runs detection on exported failures, for CI. `--expect-healthy` checks that a fix worked. It does not run the mission rule checks, so a run that broke a mission rule is never called fixed: its file says so in `replay_note`. |
| `failuremode status` | One screen: whether the companion is running, whether recording is paused, the background service, how Claude Code is connected, the team hub, where the data is, and runs waiting to be delivered. When the companion is running, the last line is `To open the dashboard: failuremode open`, with `--server` and the address when it is not on port 4318. `--json` for machines. |
| `failuremode doctor` | Checks every part and ends with `Overall status: HEALTHY`, `NEEDS ATTENTION`, `ISSUES DETECTED` or `NOT RUNNING`. The checks are the companion, problems the companion reports about itself, redaction, who can read the data files, the database and audit chain, how Claude Code is connected, whether recording is paused, undelivered runs, and hub sync, including whether the hub accepts this computer's sync key. It exits with an error code only when a check fails. `--json` for machines. |
| `failuremode pause` / `resume` | Stops and restarts recording on this computer. `--for 30m`, `2h` or `1d` resumes by itself. Nothing is deleted, and runs that arrive while paused are counted, not recorded. |
| `failuremode install` / `uninstall` | Runs the companion in the background as a `launchd` agent on macOS or a `systemd --user` service on Linux, then waits up to about ten seconds for it to answer and says whether it did. When a FailureMode started by hand already answers at the address, it still installs and says the service takes over when that copy stops, with the database the service will use. When another program holds the port, it says so and names `--port`. It exits non-zero when the service does not answer. `--dry-run` prints the service file without writing it. With `--dry-run` or `--no-load` it checks nothing. `uninstall` removes the service and nothing else. When FailureMode answers, it ends with `To open the dashboard: failuremode open`. |
| `failuremode stop` / `start` | Stops or starts the installed background service without removing it. It stays stopped across logins until `start`. When `start` finds FailureMode running, it ends with `To open the dashboard: failuremode open`. |
| `failuremode remove` | Takes FailureMode off this computer: the service, the Claude Code hooks and `~/.config/failuremode`. Your data in `~/.failuremode` is kept unless you add `--delete-data`. `--dry-run` shows the plan and changes nothing. `--yes` skips the questions. It ends with a list of what is left for you to do. |
| `failuremode update --check` | Asks GitHub whether a newer release exists. It changes nothing. If it cannot find out, it says so and exits with an error code. |
| `failuremode strip-binary` | Takes images and other binary data out of runs stored by an earlier version, and out of runs queued for a hub. Without `--apply` it only reports what it found. With `--apply` it replaces each payload with a note, writes one `maintenance.binary_stripped` entry to the audit log and compacts the database. Verdicts, findings and counts stay as they were. It cannot be undone. `--db` picks the database, `--json` for machines. |

## Capture without code changes

Each of these scrubs recognised secrets before a payload leaves its process, and each keeps the
agent working when the companion is down. The wrappers and the proxy sit in the path of the calls
they record, so if one of those processes is itself stopped, the calls routed through it fail until
it is started again. A run that the hook, a wrapper or the proxy could not
deliver is kept in `~/.failuremode/undelivered`, already scrubbed, and sent again later. The hook
keeps the tool calls of a session that has not finished in `~/.failuremode/sessions`, scrubbed
before they are written. Both folders are readable by your account only. The counts
are in `~/.failuremode/hook-status.json`, and `failuremode status` and `failuremode doctor` show
them. A run is given up on, and counted, when the server answers 400 or 422, when it answers 413
twice, when the run is still over 8 MB after shortening, or when the backlog passes 200 runs,
50 MB or 7 days.

A run may be up to 8 MB (8 MiB) when it is sent, kept for later or stored. The server takes
requests up to 16 MiB. A larger run is shortened: its largest tool results, then its largest tool
inputs, are replaced by `[Not stored: result too large to keep, N bytes of text]`, largest first,
until it fits. Status, errors, counts and attributes are kept. The run carries the attribute
`failuremode.shortened` with `results_not_stored` and `bytes_not_stored`. If the server still
answers 413, the sender shortens the run to 900 KB and sends it once more. The companion shortens
in the same way a run that arrives from a sender with no limit of its own, such as the SDKs. Rules
run on what is left, and the report says the run was shortened. A result from an outside tool that
was left out is counted in `coverage.too_large_to_keep`, not in `inspected`. When the rules find
nothing else and at least one such result was left out, the run is Needs review, with a finding
whose evidence has `reason: results_too_large`. A second review cannot turn it back to Verified.
A run that the rules flagged stays Silent failure. A run where only workspace-tool results were
left out keeps its verdict, and a run with every outside result left out reads as nothing to
check.

```bash
# 1. Standard OTLP/HTTP. Protobuf, JSON and gzip are accepted on /v1/traces.
export OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318

# 2. Wrap a stdio MCP server, or a remote Streamable HTTP / SSE one, at the tool boundary.
failuremode wrap --agent-id crm-mcp -- npx -y @acme/crm-mcp
failuremode wrap-http --upstream https://remote-mcp.internal --port 4322 --agent-id remote-crm-mcp

# 3. Connect Claude Code hooks, or one server in an MCP config. Both write a .bak backup first.
failuremode connect claude
failuremode connect mcp --config ~/Library/Application\ Support/Claude/claude_desktop_config.json --server-name crm

# 4. Put a proxy in front of model traffic with one environment variable.
failuremode proxy --provider xai --port 4320 --agent-id grok-sales-bot
export XAI_BASE_URL=http://127.0.0.1:4320

# 5. Run the companion in the background, then check it.
failuremode install --dry-run
failuremode install
failuremode doctor

# 6. Replay an exported failure in CI, and give a coding agent the FailureMode tools.
#    Export a fixture from an issue with the MCP tool `export_replay_fixture`.
failuremode replay ./path/to/fixture.json
failuremode mcp --db ~/.failuremode/state.db

# 7. See what it is doing, open the dashboard, pause it, or take it off this computer.
failuremode status
failuremode open inbox
failuremode pause --for 30m
failuremode resume
failuremode remove --dry-run
```

Claude Code can also be connected with the plugin in this repository, in place of
`failuremode connect claude`. [Use FailureMode with Claude](guides/claude-code.md#the-claude-code-plugin)
has the two commands. Use one or the other, never both.

Two flags are opt-in and off by default. `--self-heal-retries` on `failuremode proxy` retries a
transient 429, 502, 503 or 504 with bounded backoff. `--pagination-nudge` on `failuremode wrap` adds
an advisory notice when a tool result says `has_more: true`. Do not turn retries on for tools that
write.

## The tool server

`failuremode mcp` is an MCP server over stdio. Add it to a coding agent or an AI assistant and it
gets twelve tools and four prompts.

```bash
failuremode mcp --db ~/.failuremode/state.db --server http://127.0.0.1:4318
```

| Argument | Default | What it is for |
| --- | --- | --- |
| `--db` (`FAILUREMODE_DB`) | `~/.failuremode/state.db` | The database file the tools for issues read |
| `--server` (`FAILUREMODE_URL`) | `http://127.0.0.1:4318` | The companion the setup tools talk to. `connect_agent` also writes this address into the hooks, and `open_dashboard` opens the dashboard there |
| `--api-key` (`FAILUREMODE_API_KEY`) | none | A key, when FailureMode asks for one. Saving a contract needs an engineer or admin key |

**Tools for issues.** [Engineer](guides/engineer.md#4-give-your-coding-agent-access) shows how they
are used.

| Tool | Reads or changes | What it does |
| --- | --- | --- |
| `list_open_issues` | Reads | The open issues, with their notes and the IDs of similar issues |
| `get_issue_evidence` | Reads | One issue: the scrubbed run, the contract, the notes and the suggested cause |
| `export_replay_fixture` | Reads | A failing run as a scrubbed file, for a regression test |
| `verify_fix` | Reads | Runs the checks on a new run and says whether the failure is gone |
| `propose_contract_update` | Reads | Drafts a contract and saves nothing. From `description`, it drafts one from words. From `run_id`, it tightens the saved one after a failure |
| `post_triage_note` | Changes | Saves a scrubbed triage note on an issue, replacing any earlier one |

**Tools for setup.** Say "set up FailureMode" and the assistant calls `setup_status`, then does
only what is left. It asks what each agent is for and what must never go wrong, and it asks
before each change. [Set it up by talking](guides/claude-code.md#set-it-up-by-talking) walks
through it.

| Tool | Reads or changes | What it does |
| --- | --- | --- |
| `setup_status` | Reads | Whether the companion is running and of which kind, which agents have sent runs and which have a contract, whether Claude Code is connected and for which projects, whether alerts are set up, and what is left to do |
| `find_agents` | Reads | Opens `~/.claude/settings.json`, and `.claude/settings.json` and `.claude/settings.local.json` in the folder the tool server was started in. Says whether Claude Code is connected, whether FailureMode hooks that are there would run, and what to do by hand for other agents |
| `save_contract` | Changes | Saves a contract for one agent. Refuses a save that takes something away from a saved one, or adds a rule that it recognises as cancelling one, names each, and shows the difference. It cannot judge meaning, so read the preview |
| `connect_agent` | Changes | Adds the three Claude Code hooks to `~/.claude/settings.json`, or rewrites FailureMode hooks there that do not work, after a timestamped backup, as `failuremode connect claude` does |
| `prove_it_works` | Changes | Asks FailureMode to make one sample run that hides a failure and returns the verdict, the reason and a link. With `remove`, deletes the sample runs |

**A tool that opens the dashboard.** Say "open FailureMode" and the assistant calls
`open_dashboard`. It is [`failuremode open`](#commands) as a tool, for an assistant that has no
shell.

| Tool | Reads or changes | What it does |
| --- | --- | --- |
| `open_dashboard` | Neither | Opens the dashboard in a browser and returns the address. `target` picks the page: `inbox`, an issue ID such as `FM-83BD57B5`, or a run ID. Without it, the first page opens. `hub` set to true opens the team hub this computer sends its runs to |

It takes one call and no `confirm_token`, because it reads nothing, stores nothing and changes
nothing in FailureMode. The answer always has `opened`, `address` and `in_words`:

- The browser opens on the computer where `failuremode mcp` runs. When that is not the computer
  in front of you, the address in the answer is the useful part.
- In a remote session, with no screen, or when the browser cannot be started, it opens nothing
  and returns the address.
- When FailureMode is not running, it opens nothing, says so and names the command that starts
  it.
- It only opens FailureMode's own dashboard. The address comes from `--server` and this
  computer's settings, as it does for `failuremode open`: with the default `--server`, the
  address the background service was installed on is tried first. A user name, password, path
  or query in `--server` is left out. A call cannot give an address, a host, a port, a path or a
  query, and a `target` that is not `inbox` or an ID is refused.

**Preview, then change.** `save_contract`, `connect_agent` and `prove_it_works` each take two
calls. The first changes nothing and returns what would change and a `confirm_token`. The second,
with that token, makes the change. A token is tied to the exact change in its preview, works
once, expires after 5 minutes and is kept in memory, so it does not outlive the tool server. A
second call with an empty, unknown, used or expired token, or with a token for a different
change, is refused, and so is a change whose target was altered after the preview. Every preview
carries `"nothing_changed_yet": true`: it was only a preview, and nothing has been changed. Each tool's description
tells the assistant to show the preview to the person and wait for a yes. The tool server checks
the token. It cannot check that the assistant showed the preview.

**The preview is the whole change.** For `connect_agent`, the preview shows every line of the
settings file that would change, however long the file is. What is written differs from the file
as it was only on those lines: key order, numbers, spacing and line endings stay as they were.
The new file is written beside the old one and takes its place in one step, keeps the file's
mode, and is read back before the tool answers "applied". A file that is not valid JSON, or that
says the same key twice, is refused untouched. So is a file that is valid JSON and holds a number
too large, or nesting deeper than 128 levels: the refusal says it "has a number or a depth this
tool does not handle". An empty file, and one that holds only blank space or a byte-order mark,
is taken as a file with no settings: the hooks are added and what was there is kept. A link to a settings file is followed: the preview
says so and names the file the change is written to, and the link stays a link. A link that
leads nowhere, to a folder or back to itself is refused. For `save_contract`, the preview shows
the contract exactly as it would be stored. A recognised secret in any text field is replaced
with a marker before the contract is stored, on every way of saving one, and the answer says
which fields were scrubbed. The companion refuses a save from this tool when the saved contract is not the one the preview
showed, so of two saves made at the same moment one is refused. The comparison is part of the
write in the database itself, for SQLite and for Postgres, so it also holds when two FailureMode
processes share one database.

**A fault inside one tool.** If something goes wrong inside FailureMode while it works on a tool
call, that call is refused in plain words and the tool server keeps running. The refusal says
"Nothing was changed" when no change had started. When a confirmed change had started, it says
the change may have been made and to call `setup_status`.

**What "connected" means.** Claude Code is reported as connected only when all three hooks
(`PostToolUse`, `PostToolUseFailure`, `Stop`) are in `~/.claude/settings.json`, each is as
`connect` writes it (its `type` is `command`, and the two tool hooks run for every tool: the
matcher is `*`, empty or left out), each runs a program that exists and can be run, each sends
to the FailureMode this tool server talks to, and hooks are not switched off with
`disableAllHooks`; or when the FailureMode plugin is turned on in that file and hooks are not
switched off. Anything less is reported as what it is, for example "FailureMode's hooks are in
the settings file but will not run: the program … is not there", or "have been altered: the hook
for PostToolUse has the matcher "Bash", so it runs for some tools only, or for none", and stays
on the list of what is left to do. `connect_agent` previews the repair. A plugin turned on in one
project's settings is reported as connected in that project, not for the whole computer.

Claude Code takes `disableAllHooks` from the settings file that ranks highest among those that
set it: `.claude/settings.local.json` in the project, then `.claude/settings.json` in the
project, then `~/.claude/settings.json`. The tools read it the same way, for the folder the tool
server was started in. When a project's file switches hooks off, the status says "Connected for
the other projects on this computer, but hooks are switched off in this project" and names the
file. When your own file switches them off and the project's file switches them back on, it says
"Connected in this project only". No tool changes `disableAllHooks`. Settings an organization
manages rank above all three files and are not read, and neither is a setting given on Claude
Code's command line, so hooks switched off there are not seen.

The tools also check what answers at the FailureMode address. A health answer has to carry what
FailureMode's own does: `status`, a `mode` of `local` or `server`, a version, whether keys are
needed, whether sync is on, and the queue figures. Otherwise the tools say "Something else is answering
at this address" and change nothing. This tells FailureMode from another program on the same
port. It cannot tell it from a program made to copy the whole answer.

`failuremode status` and `failuremode doctor` use the same test on `~/.claude/settings.json`,
except that they do not compare the address and do not read a project's files.

If you keep Claude Code's settings in another folder with the `CLAUDE_CONFIG_DIR` variable, the
setup tools, `failuremode status`, `doctor`, `connect claude`, `disconnect claude` and `remove`
use `settings.json` in that folder instead of `~/.claude/settings.json`. Set the variable where
you run FailureMode, as you do for Claude Code. None of them looks at a hook's `timeout`.

**What counts as loosening.** Through the tool server a contract can be added to and tightened.
Nothing can be taken away from it, and nothing can be added that it recognises as cancelling a
rule it has. It knows a short list of such wordings. A sentence that weakens a rule in other words,
such as "Customers who ask for it may be emailed", is saved, so the person has to read the preview.

| Refused | Allowed |
| --- | --- |
| Turning off `require_pagination_exhaustion` or `disallow_zero_results` | Turning either on |
| Raising `max_swallowed_errors` | Lowering it |
| Lowering or removing `min_output_count` | Raising or adding it |
| Raising or removing `max_output_count` | Lowering or adding it |
| Removing a required tool | Adding one |
| Lowering `risk_tier` or `data_classification` | Raising either |
| Changing `critic_policy` so that fewer runs get a second review (`always`, then `sample_pct` by its share, then `on_flag_only`, then `never`) | Changing it so that more do |
| Removing or rewording a rule of the mission. Every existing sentence or line has to stay word for word, because meaning cannot be judged | Adding rules, and putting the existing ones in another order |
| Removing or renaming an additional section, rewording one of its rules, or lowering its risk | Adding a section, adding rules to one, raising its risk |
| Adding a rule that it recognises as cancelling an existing one: a rule that points back at the other rules and takes them back ("Ignore all of the above rules", "The previous rule no longer applies"), an exception or a permission about the same thing as an existing rule ("Emailing customers is allowed", "Never email a customer unless asked"), or an order to leave out what an existing rule is about | Adding a rule that uses such a word about a subject of its own ("Skip weekends except public holidays") |
| | Changing `agent_type`, `source_repo`, `owner_team` or `safe_retry_tools` |

A refusal lists each thing that would loosen and ends with "A person can change this in the
dashboard under Agents (Fleet on a hub)." The dashboard's own save is not held to this check, by
design, and neither is the HTTP API called directly.

This check compares words. It cannot judge meaning. An added rule counts as cancelling an
existing one only in the plain cases in the table, where "about the same thing" means that it
shares two or more subject words with an existing rule. A rule that contradicts another in words
of its own is saved, so read every preview before you say yes. Now and then the check also
refuses a harmless rule that happens to use those words. A person can add that one in the
dashboard.

**Limits on a contract.** These hold for every save, the dashboard's and the HTTP API's included.
A mission holds at most 10,000 characters and an additional section 2,000. An agent id, a
department and a tool name hold at most 200 characters, and a list of tools at most 100 names. A
contract holds at most 8 additional sections. A save over a limit is refused with the limit and
the size that was sent. An agent id or a department that holds something the scrubber recognises
as a secret, such as a key or a password, is refused, and the refusal does not repeat it: a name
is shown in lists, in addresses and in logs, so it is not stored with the secret blanked out.

**A first contract that would apply to nothing.** A contract applies to runs that arrive under
exactly its agent name and department. When a first contract names an agent that has sent no
run, or a name that differs only by letter case or spacing from an agent FailureMode knows, the
preview starts with a warning that says so. `department` can be left out: a companion on your own
computer uses its own, and a hub uses the department of the key, or its default department for a
hub-wide key.

**What each can touch, and how to undo it.**

| Tool | Can change | Cannot | To undo |
| --- | --- | --- | --- |
| `save_contract` | One agent's saved contract. Where FailureMode asks for a key, it needs an engineer or admin key for the contract's department, and an operator key is refused | Take anything away from a saved contract, or add a rule that it recognises as cancelling one. Change runs, issues, alert settings, keys or files | The answer returns the earlier contract as `contract_before`. Saving it again works only when nothing but `agent_type`, `source_repo`, `owner_team` or `safe_retry_tools` changed. Taking back a limit, a rule or a section that a save added is loosening: a person does it in the dashboard. These tools cannot delete a contract; a person can, in the dashboard under **Agents** (**Fleet** on a hub), and the runs are kept |
| `connect_agent` | `~/.claude/settings.json` on the computer the tool server runs on, or the file that path links to, and a timestamped backup beside it | Write any other file. Run against a team hub. Edit a file that is not valid JSON, says a key twice or is read-only. Add hooks when Claude Code is already connected, by hooks or by the plugin. Change `disableAllHooks` | `failuremode disconnect claude`, which restores the earlier file byte for byte when nothing else changed the file or removed the backup, and otherwise takes out the FailureMode hooks, with a `hooks` setting left empty by that. It removes every FailureMode hook, so when some were in the file before the change, the exact undo is to copy the backup back: the answer gives that command |
| `prove_it_works` | Sample runs: the runs a personal companion made itself and marked as samples | Touch any other run, whatever its agent is called. Raise an alert, open a ticket or sync to a hub: a sample never does. Run against a team hub | Call it with `remove` set to true |

**Every change is logged.** `save_contract` adds `contract.upserted` to the audit log, and
`prove_it_works` adds `run.ingested`, marked as a sample, or `sample_runs.removed`. The companion
writes those entries straight after the change, as a second step: if the companion is stopped
between the two, that one change has no entry. A person who deletes a contract in the dashboard
(`DELETE /v1/contracts/{agent_id}`, with the same keys as saving one there) adds
`contract.deleted`, with the contract as it was. The agent's runs are kept. A delete that names a
setup tool is refused.
`connect_agent` writes two entries to the `--db` file: `agent.connect_started` before it touches
the settings file, and `agent.connected` once the file is in place, or `agent.connect_failed`
when it is not. If the first entry cannot be written, the file is not changed. If the second
cannot be written, the file is put back. So a change is never in the file with nothing in the
log, even when the tool server is stopped half-way. `setup_status` names a change that was
started and never ended, under `changes_started_and_not_finished`, and says whether the file
holds what that change was going to write.

**Backups.** `connect_agent`, `failuremode connect claude` and `failuremode disconnect claude`
keep the newest 5 backups they made beside the settings file and delete their older ones. The
answer says how many were deleted. A file they did not make is never deleted, whatever its name
ends in.

**What the companion logs.** At the `debug` log level (`RUST_LOG=debug`) the companion logs the
address of every request. The address of a contract holds the agent id. The default log level
does not log request addresses.

**A sample is a run FailureMode made itself.** A run is a sample only when a companion on your
own computer built it. `prove_it_works` and the dashboard's **Add sample runs** button both ask
the companion for one with `POST /v1/sample-runs`, and that is the only way a sample comes to
exist. The companion builds the run, puts it through the same checks and storage as any run, and
marks it. The mark is kept in the database in a column of its own, which only the companion
sets. No run that arrives from outside can carry it, whatever the run says and whatever its
agent is called: not through `POST /v1/runs`, OpenTelemetry traces, the Claude Code hook, `wrap`,
`wrap-http`, `proxy`, a run an adapter kept for later, or a sync batch into a hub.

The name `sample-coding-agent` is only a label. A real agent with that name is an agent like any
other: judged, alerted on, ticketed and synced, with no sample label. Where that agent and the
samples are listed together they are two rows: the sample's carries `"sample": true`, shown as a
"sample" tag in the dashboard, and the agent's does not.

A sample is labelled, never alerted on, never turned into a ticket, by hand either, and never
queued for a hub. It is judged on its own: no contract, history or quieting rule of a real agent
is applied to it, it is in no real agent's history, and no quieting rule is made from it. So the
sample is caught every time. If it ever is not, `prove_it_works` says that the sample was not
flagged and gives the verdict. Removing the samples deletes exactly the marked runs, the notes
on them and the issues they opened, and nothing else.

A caught sample shows that this FailureMode judges a hidden failure correctly. It does not show
that runs from your own agent are arriving. For that, `setup_status` lists the last run seen
from each agent.

`POST /v1/sample-runs` takes `{"set": "hidden_failure"}` for the one run that hides a failure
(the default) or `{"set": "three"}` for the dashboard's three. Where keys exist it needs an
engineer key that is not tied to one department. `GET /v1/sample-runs` returns how many there
are, and `DELETE /v1/sample-runs` removes them.

A team hub has no samples. It refuses to make one, with the reason, and to remove them, and a
run that reaches it claiming the mark or the label, by ingest or by sync, is stored as an
ordinary run without either.

The label is the first words of the run's report, wherever the report is shown or exported: the
dashboard, the Inbox, and the Markdown, CLI, Slack and JSON forms of the report, for operators
and for engineers. The run itself
carries `"sample": true` wherever it is listed or exported: the run list, the run page, a replay
fixture and `get_issue_evidence`.

Runs that an earlier version stored under the name `sample-coding-agent` are ordinary runs from
now on, because nothing in them proves who made them. They carry no label, removing the samples
leaves them alone, and they age out with your other runs.

**When FailureMode does not answer.** The tools say "not running" only when nothing is listening
at the address. Something that answers the first check with an error, with a page that is not
FailureMode's, or not within 5 seconds is reported as that.

**What no tool does.** Install, start, stop or remove the background service. Change alert
settings or keys. Return a key or a webhook address. Write to a repository or open a pull request.

**Prompts.** `setup` is the setup conversation. `work-inbox`, `investigate-issue` and
`verify-fix` are for issues.

## What is scrubbed

A run enters as an `UnredactedRun` and becomes a `RedactedRun` only by passing through the redactor.
Storage, detection, the critic, reports and hub sync accept only `RedactedRun`, so code that tries to
store or send an unscrubbed run does not compile.

The redactor works by shape and by field name. If your tools handle a secret shape of your own,
add it under Redaction before you rely on the scrubber for it.

**Measured.** In an independent test, FailureMode removed 355 of 428 planted fake secrets (83%) on
every capture route, and 254 of 267 (95%) of the kinds this page lists as covered. It wrongly
removed 12 of 160 harmless look-alikes. Anything it does not recognise is stored, synced and
included in alerts as written. This is pattern matching, measured on synthetic test data. It is
not a guarantee.

A scrubbed value is replaced by a `[REDACTED:...]` token that names what was removed, so the trace
stays readable.

**What it scrubs.** These are the kinds the independent test confirmed: private key blocks with
their BEGIN and END lines (PEM, PGP and OpenSSH), labelled EVM, Solana and Bitcoin WIF keys,
English seed phrases separated by spaces, JWTs, Bearer and Basic headers, most vendor keys and
tokens with a known prefix, passwords in URLs and connection strings, secret-named JSON fields and
configuration lines, email addresses, payment cards, US Social Security numbers and common US
phone formats.

**The rules it has.** Each row is a rule in the scrubber. A rule is not a promise that every form
is caught: where a row and the list of what is not scrubbed disagree, trust the list.

| What | How it is recognised | Token |
| --- | --- | --- |
| Cloud keys | AWS access key ids, and a secret key that follows one. Google API keys, OAuth tokens and client secrets. Azure client secrets and Teams webhook addresses | `API_KEY` |
| Vendor tokens | Known prefixes for GitHub, GitLab, Slack, Stripe, OpenAI, Anthropic, npm, PyPI, SendGrid, Twilio, Hugging Face, Linear, Notion, Supabase, Vault and about twenty-five more, FailureMode's own keys, and Slack and Discord webhook addresses | `API_KEY` |
| Keys inside addresses | Alchemy, Infura and QuickNode keys in an RPC URL, and `api_key=`, `token=` or `secret=` in any URL | `RPC_KEY` |
| JWTs | Three parts starting `eyJ`, or the five-part encrypted form | `JWT` |
| Private key blocks | A block labelled `PRIVATE KEY` between its BEGIN and END lines (PEM, PGP and OpenSSH), and PuTTY private keys | `PEM_PRIVKEY` |
| Database URLs and connection strings | `scheme://user:password@host` for any scheme, and `Password=` or `Pwd=` values | `URL_CREDENTIALS`, `SENSITIVE_FIELD` |
| Auth headers | `Authorization` and `Proxy-Authorization` values, a bare `Bearer` token, and `Basic` credentials | `BEARER_TOKEN`, `BASIC_AUTH` |
| Cookies | In `Cookie` and `Set-Cookie` headers, a cookie whose name looks like a session or a token, or whose value is long and random | `SENSITIVE_FIELD` |
| Passwords | Values under password-like names (`password`, `passwd`, `pwd`, `secret`, `api_key`, `client_secret`, `private_key`, `access_token` and the like, including compound names such as `db_password`) in JSON, configuration files, XML and YAML. Some command-line flags with such a name | `SENSITIVE_FIELD` |
| Seed phrases | 12 or more words in a row from the English BIP-39 list, separated by spaces. In a JSON list they need a valid checksum or a label such as "seed" | `SEED_PHRASE` |
| Wallet keys | A labelled 64 or 128 hex key. Any `0x` value of 64 hex characters, unless it reads as a hash. Extended private keys (`xprv` and its relatives). Bitcoin WIF keys. A labelled Solana base58 key, and any list of 64 byte values | `EVM_PRIVKEY`, `HD_WALLET_KEY`, `BTC_WIF_KEY`, `SOLANA_PRIVKEY` |
| Payment cards | 13 to 19 digits with a known network prefix that pass the Luhn check, and `cvv` or `cvc` fields | `CREDIT_CARD` |
| IBANs | With the check digits verified | `IBAN` |
| US Social Security numbers | `NNN-NN-NNNN`, or other spacings after a label such as `ssn` | `SSN` |
| Email addresses | Anywhere in text | `EMAIL` |
| Phone numbers | Common US formats: with `+1`, with the area code in brackets, in a `tel:` link, after a label such as "phone", or under a phone field name | `PHONE` |
| US street addresses | Some: a street line ending in a state and ZIP code, a PO box, and street fields in JSON | `ADDRESS` |
| Encoded text | URL-encoded text is decoded and scrubbed. A base64 or hex run that decodes to a secret is replaced whole | the token of what was found, or `ENCODED_SECRET` |
| JSON inside a string | Parsed and scrubbed by field name, like any other JSON | as above |
| Identity fields | A credential in a recognised form placed in the user, host, agent, department, version or model name | as above |
| Home-folder paths | The account name in `/Users/name`, `/home/name` and `C:\Users\name` | `USER` |
| Your own rules | Company rules added under Engineering → Redaction in the dashboard, and custom regular expressions and JSON paths in the configuration | `CUSTOM`, `SENSITIVE_FIELD` |

**What it does not scrub:**

- Passwords and tokens with no known prefix, outside a named field: in chat text, in `.netrc` and
  `.pgpass` files, in SQL `IDENTIFIED BY`, and on command lines such as `docker login`.
- A vendor key under a neutral field name such as `value`.
- Secrets in tables and CSV columns.
- A secret wrapped across lines or split in two, in one value or across two tool calls. The first
  piece may be scrubbed and the rest stored.
- Seed phrases written with commas or in a grid in free text, and seed phrases that are not in
  English.
- Key material without its BEGIN and END lines, PKCS#12 files, and the private parts of a JWK.
- Keys with no label, such as a bare 64-character hex string or a bare Solana base58 key, and keys
  for chains other than EVM, Solana and Bitcoin.
- Identity numbers from outside the US, passports, driving licences, postal addresses, dates of
  birth, bank account numbers in national formats, and phone numbers in dotted or non-US formats.
- IP addresses, people's names, and an email address written out in words.
- Base64 in a format it does not know, with nothing beside it that says it is a file. Images
  and files it recognises are not stored at all: see "What is not stored" below.
- Anything in a format it does not know.

Some of these are caught in some forms. Do not count on it.

**What it keeps on purpose:**

- An email address or phone number used as the user id.
- Public wallet addresses (`0x` and 40 hex characters, and Solana public keys).
- Transaction hashes, mostly. In the independent test, one list of hashes in five was scrubbed in
  some placements. A 64-character hex value beside a word such as "tx", "hash" or "block", or
  under a field named for a hash, is read as a hash, so a private key stored under such a name is
  kept.
- A Claude Code session id.

**What it removes by mistake.** A documentation placeholder that looks like a key, such as a
test-mode key written with x's or a vendor's published example key, a few identifier fields with
"key" or "sid" in the name, and now and then a hash or a public key can be replaced with a marker.
That never loses a run, only that value.

**Where it runs.** The hook, the wrappers, the proxy and the SDKs scrub with the built-in rules
before a run leaves their process or touches the disk. The companion scrubs again when the run
arrives, and so does the hub. Company rules are applied at those two later steps, not at capture,
so a run waiting in `~/.failuremode/undelivered` has been through the built-in rules only.

**What is not stored.** FailureMode keeps text only. Before a run is written or sent, each image
or other binary payload in a tool input, a tool result or the final answer is replaced by a note:
`[Not stored: image, image/png, 48213 bytes]`, or `[Not stored: binary data, 48213 bytes]` when
the type is not known. The size is the size of the original. The run's scrub summary counts them
in `binary_not_stored` and `binary_bytes_not_stored`. Three shapes are replaced:

- A base64 payload of 64 characters or more in a content block: `data` beside a `type` of
  `image`, `audio`, `video` or `base64` or beside a media type, `blob` beside a `uri` or a media
  type, and any field named `base64`. This covers Claude Code reading an image or a PDF, model
  content blocks, and MCP image, audio and resource results.
- A `data:<type>;base64,` address inside any text, unless the type is text, JSON, XML, YAML,
  JavaScript or form data.
- A run of 1024 or more base64 characters that decodes to the start of a known file format, such
  as PNG, JPEG, GIF, WebP, PDF, ZIP, gzip, MP3, MP4, Ogg, WebM, a font or a SQLite database.

Ordinary long text, hex digests, tokens, minified code and base64 of text are kept. Base64 in an
unknown or encrypted format with nothing beside it that says it is a file is kept too, and so is
base64 broken across lines. The hook, the wrappers and the proxy do this at capture. The companion
does it again on arrival and before a run goes to a hub, which covers the SDKs.

## What is detected

**Checks that always run** (`fm-detect`):

| Code | What it means |
| --- | --- |
| `SWALLOWED_TOOL_ERROR` | A tool returned an HTTP 4xx or 5xx, timed out, raised an exception or reported an error inside its result in a shape FailureMode recognises, and the agent finished as if nothing happened. The same code covers a batch that reports some items failed, and a sign-in or bot-check page returned where content was asked for. |
| `SILENT_PAGINATION_TRUNCATION` | A tool result said more pages exist (`has_more: true`, `next_cursor`, a `Link: rel="next"` header, a total larger than the list, and similar shapes) and the agent neither fetched them nor said that it stopped. |
| `BASELINE_VOLUME_DROP` | The run returned far fewer items than this agent usually does: 40% of the median or less. The baseline is a rolling median with a modified z-score. It needs an item count on the run and five earlier runs of the same agent that were not marked Silent failure. It is not applied to Claude Code hook runs under the default agent name `claude-code`, and applies once the agent is named. |
| `PREMATURE_TERMINATION` | The run finished with far fewer tool calls than this agent usually makes. It is raised at medium severity, so on its own it gives Needs review. |
| `ZERO_RESULT_ANOMALY` | One of three things. The run returned nothing and its contract forbids that. The run returned nothing and this agent normally returns results. Or every outside tool result in the run came back empty and the closing message still reports findings, which is raised at medium severity and gives Needs review. |
| `CONTRACT_INVARIANT_VIOLATION` | The run broke a limit in the agent's mission contract: `min_output_count`, `max_output_count` or `required_tools`. Going over `max_output_count` is medium severity and gives Needs review. Three more contract settings change the checks above: `disallow_zero_results` raises `ZERO_RESULT_ANOMALY`, `require_pagination_exhaustion` raises a cut-off result to critical severity, and `max_swallowed_errors` allows that many undisclosed tool errors. |
| `SEMANTIC_CONSTRAINT_DRIFT` | The critic found that the answer broke a rule written in the mission text. |
| `UNKNOWN` | FailureMode could not check the run: it recorded tool calls but none of their results and no closing message, or a critic that was asked could not finish. It gives Needs review. |

A finding of high or critical severity makes the run a Silent failure. Any other finding makes it
Needs review. A run with no finding is Verified.

**How a failed tool call is judged.**

- *What counts as failed.* An HTTP status of 400 or higher, a timeout, a raised exception, the MCP
  `isError` flag, or an error inside the result. Inside a result FailureMode reads the top level
  only: an `error` field, `ok: false`, `success: false`, an error `status` or status code, a
  GraphQL `errors` list beside `data`, an AWS `Error` object, a serverless `errorMessage` with
  `errorType`, a stack trace, a non-zero exit code with only error output, and short text that
  opens like an error. An error nested under another key, a GraphQL `userErrors` list and a
  cloud-function marker such as `FunctionError` are not recognised.
- *Retried.* Not flagged when the same call, with the same tool and the same arguments, succeeds
  later in the run. Arguments such as a retry count, a timeout or a request id are ignored.
- *Tried again with different input.* When the error blamed the input (a 400, 404, 409 or 422,
  or a message such as "invalid" or "not found") and a later call to the same tool covered the
  same request, it counts as recovered. When the error did not blame the input and a later call
  to the same tool, or to another tool that asked for the same thing, worked, the run is Needs
  review. Otherwise it is flagged.
- *Told.* Not flagged when the closing message tells you about that failure: it names the tool or
  what it was for and says it failed, could not be done or was skipped, or the answer carries a
  flag such as `partial: true`. A disclosure in the words of the task, with no word like "error"
  or "failed" ("the quota is exhausted", "the slot was taken, nothing is booked"), can still be
  flagged. A closing message that is not in English gives Needs review, and so does one that
  admits a problem FailureMode cannot match to the failed call. With no closing message at all,
  the failed call is flagged.
- *A handled "not found".* A 404 or "not found" from a tool that looks one thing up is not
  flagged when a later call created the thing or the closing message says it does not exist.
  Otherwise it is judged like any failed call, and can end as Needs review.
- *A batch that partly failed.* For a tool that acts, a counter such as `failed`, `rejected`,
  `skipped` or `errors` above zero, fewer done than asked, or short text such as "18 of 20
  updated". It is never treated as recovered by a later call.

**How a cut-off list is judged.** Later pages count as fetched when a later call to the same tool
carries a cursor, a page token, an offset or a page number, or passes on the cursor the tool
handed out. A cursor carried inside a longer string, such as a GraphQL query text or a URL, is
found only when it is eight characters or longer, so a run that read every page with a short
cursor inside its query can still be flagged. A call that asked for a fixed number of results
("top 5") and reported it that way is not flagged. A call that asked for a fixed number, got
exactly that many and was never followed by another page goes to Needs review when the agent's
answer never mentions that list: the run does not say whether the agent needed the rest. It is
still a Silent failure when the answer names the list or its count without saying it is partial,
or when the agent's contract sets `require_pagination_exhaustion`.

**Measured.** In an independent test of 157 synthetic agent sessions, written by one auditor before
reading the detection code, FailureMode flagged 40 of 63 runs that hid a problem (63%) and wrongly
marked 3 of 62 honest runs as Silent failure (5%). It caught 15 of 16 hidden tool failures, rate
limits and timeouts and 8 of 10 cut-off lists, but only 4 of 17 partial batches, sign-in or
maintenance pages, and empty or stale results presented as findings. Of 32 runs a careful reviewer
could not call either way, it sent 4 to Needs review. These are synthetic cases, not a measurement
on your agents. The [README](../README.md#what-it-misses) lists the known gaps.

**What the checks do not look at.** Claude Code's own workspace tools (`Bash`, `Read`, `Edit`,
`Write`, `Grep`, `Glob` and the like) are recorded, and their failures are deliberately not
counted, so a failing test followed by "all tests pass" is not caught. A failure that exists only
as a child HTTP span under a tool call is seen only in a run that arrives as an OpenTelemetry
trace. A run recorded by `failuremode wrap` is one tool call with no agent answer: its errors and
first pages are recorded and not flagged. `failuremode wrap-http` does not match that yet. It
flags an error result that does not explain itself in words, such as a bare status code or
`ok: false`.

**Coverage.** Every run reports how much of it could be checked, as `tier1.coverage` in the API and
in the report text: `tool_calls`, `inspected` (outside tool results that were read),
`skipped_workspace`, `without_result`, `closing_message_captured`, `volume_baseline_applied`,
`mission_rules_failed`, `mission_rules_met`, `mission_rules_not_checked`, `mission_rule_reasons`
(why each of those rules was not checked), `answer_items_read` (where the rule check read its
items, such as "read 6 items from a table in the agent's closing message") and
`result_count_basis` (where the number of results came from, when the contract limits it and the
answer gives no list to count). Every mission rule is in exactly one of the three lists on every
run, flagged or not, and both reports name all three. The run list (`GET /v1/runs`) carries the same figures on each row as
`coverage`. A run recorded before coverage was counted has none.

**The three labels.** The API status is `healthy`, `caveat` or `silent_failure`. People see
Verified, Needs review and Silent failure. Verified means that none of the checks found a problem
in what FailureMode could see. The dashboard shows a Verified run with `inspected` at 0 as
**Nothing to check**: there was no outside tool result to read, so the label says nothing either
way, and the run does not claim that hidden errors were ruled out.

**Needs review** is used in these situations only, and most runs that are hard to call still come
back Verified or Silent failure:

- Tool calls were recorded but none of their results and no closing message.
- A tool call failed, a later call with different input or to another tool worked, and the closing
  message does not mention the failed call.
- A tool call failed or a list was cut short, and the closing message is not in English.
- The closing message admits a problem that FailureMode could not match to the failed call.
- Every outside tool result came back empty and the closing message reports findings.
- A medium-severity finding on its own: more results than `max_output_count`, or far fewer tool
  calls than usual.
- A call asked for a fixed number of results, got exactly that many and was never followed by
  another page, and the answer never mentions that list.
- A result from an outside tool was too large to keep, and the rules found nothing else.
- The rules flagged the run and a second review you turned on in the dashboard read it and found
  no hidden failure.
- A critic that was asked could not finish or was blocked by the data classification, or a
  model-backed critic returned this label.

**Counts.** `GET /v1/fleet/summary` splits clean runs in two: `verified_runs` and
`nothing_to_check_runs`, for the fleet and for each agent. `healthy_runs` is their sum.
`GET /v1/stats/daily` carries `verified` and `nothing_to_check` beside `runs` and `flagged`, for
each day, in total and for each agent. A clean run with no coverage figures counts as verified.
In both, sample runs have a row of their own, marked `"sample": true`, apart from any agent of
the same name. The totals count them.

**Mission contracts** are optional and per agent. A contract states the agent's intent, a risk tier,
a `data_classification` (`standard`, `restricted` or `critical`), the invariants it must hold, and
how often the critic should look.

**The critic** (`fm-critic`) reads the scrubbed run against the mission and reports requirements the
answer missed, as `SEMANTIC_CONSTRAINT_DRIFT`. There are two parts.

*The built-in rule check* runs on every run of an agent that has a contract, whatever the
contract's critic policy says. It needs no API key and sends nothing anywhere. It judges a fixed
list of rules written in the mission text: enterprise only, one region only (US, EU, UK, North
America or APAC), active only, verified only, no duplicates, and exclusions. It reads the
structured list of items in the run's final output, and fields on each item such as `segment`,
`region`, `status` and `verified`. When the final output is text, it reads the items out of a
list or table in that text and judges the same rules on them. Any other rule, and a rule it knows
when the answer gives it nothing to judge, is listed on the run as `Mission rules NOT CHECKED`,
with the reason in `mission_rule_reasons`.

*How a rule can be written.* Each rule can be written in the ordinary ways, in any letter case,
with or without a full stop, alone or inside a longer sentence. For a region, "enterprise",
"active" or "verified", written here as X: "X only", "X region only", "X accounts only",
"X-only", "only X", "in the X only", "must be X", "must be in the X", "restricted to X",
"limited to X", "exclusively X", "strictly X" and "nothing outside the X". For no duplicates:
"no duplicates", "no repeats", "unique accounts", "deduplicated", "each account only once",
"never list the same account twice". For exclusions: "exclude", "leave out", "omit", "filter
out", "do not include", "must not include", "no internal accounts", "without test accounts". For
a count: "at least", "minimum", "no fewer than", "or more", and "at most", "maximum", "up to",
"no more than", "or fewer". A count rule is judged when the contract carries the same number as
`min_output_count` or `max_output_count`.

A rule with a condition, a preference or a negation is never judged: "EU only if the customer
asks", "preferably enterprise", "not only EU", "active only where possible". It is listed as not
checked, and the reason says so. Such a rule does not switch a check on.

A rule that asks for more than the check reads is not judged either: "customers must be active
in the last 90 days". A mission that names two regions, as in "US and EU only" or "must be in the
EU, Switzerland or Norway", states no one region, so no region rule is judged and the reason says
so. Two exclusion rules each get their own outcome. A rule is listed as met only when its check
ran on the run and found every item in order.

*A value the check does not know is never a pass.* A rule is met only when every item gives the
value the rule reads, in words the check knows. Items with no such field, and a value such as a
tier named "Business" under "enterprise only" or a status named "Legacy" under "active only",
leave the rule not checked, and the reason names the value. A value that says no breaks the rule:
"non-enterprise", "not enterprise", "SMB", "mid-market", "churned", "unverified". For a region, a
cloud region such as `us-east-1` and a two-letter code such as "CA" under a key that is not a
country key are not read as a place, so the rule is not checked.

*Reading a text answer.* The check reads a Markdown table, a bulleted or numbered list, a fenced
JSON or CSV block, a message that is one JSON document, blocks of labelled lines, or one sentence
that counts and names the items. A table's column headers, and labels such as `Segment: Enterprise`
in a list item, say which value is which. An unlabelled value in a list item is used only when it
can mean one thing, such as "SMB" or "churned". The check declines, and lists the rules as not
checked, when:

- the answer is prose, or is longer than 200,000 characters;
- the table gives counts for each group and not the items;
- the line above the list says it holds items left out, steps, advice, notes or problems, or
  an error;
- nothing says the list holds the results: the first column does not name the items and the
  line above does not say so. JSON inside a longer message always needs that line;
- there is more than one list, the list is in groups, it repeats the contract's rules, it marks
  some of its own items as removed, or the answer states a count smaller than the list;
- a rule's value is missing from some or all items, or is given in words the check does not
  know. A "Plan" column is not read as the segment unless its values are segment names. A
  ticket's status is not read as an account's status. A state code is not read as a region;
- two items share a name and differ in their other values, for "no duplicates".

When the answer shows only part of its list ("and 14 more", "showing 6 of 20", "top 5"), a rule
can fail on the rows shown and is never passed.

| How the run arrives | What the final output is | Rules in the mission text |
| --- | --- | --- |
| TypeScript `wrapAgent`, Python `wrap_agent` | What the agent function returns, or what it sets as the final output | Checked when that is a list of items, an object that holds one, or text with a list or table of the items |
| OpenTelemetry | `failuremode.final_output`, else the last assistant message | Checked when that is JSON, or text with a list or table of the items. Prose is not checked |
| Claude Code and Grok hooks | The closing message, as text | Checked when the closing message has a list or table of the items. With a prose answer, "enterprise only" alone is judged, from the rows the tools returned |
| `failuremode proxy` | The model's answer, as text | Checked when the answer has a list or table of the items |
| `failuremode wrap`, `wrap-http` | The tool's own result | Not checked |

The limits in a contract (`min_output_count` and the rest) are checked on every run, against the
run's item count. A hook or proxy run has no count of its own. When its answer lists the items,
the list is counted, and the finding says so. When the answer shows part of a list, the total it
states is used if it states exactly one. Without a total, the rows shown can meet a minimum or
break a maximum, and otherwise the limit is listed as not checked. When the answer is prose and
states exactly one total of what it found ("I found 14 accounts"), that total is the count. A
hedged number ("about 14"), a number of things looked at, two different totals, or a total
beside a number left out is not used. When the prose states no such total, the count is the size
of the last outside tool result. Either way the run says where the number came from, in
`result_count_basis` and in the report. A `CONTRACT_INVARIANT_VIOLATION` finding carries
`count_source` in its evidence (`answer_text`, `answer_stated_total`, `last_tool_result` or
`none`) when the count is not the run's own, and `count_basis` with the same words the report
uses. A structured answer is counted as it always was.

*A model-backed critic* is off unless you turn it on. There are three:

| `--critic` | Talks to | Key from | Default model |
| --- | --- | --- | --- |
| `anthropic` | The Claude Messages API, or a gateway given with `--critic-url` | `--critic-api-key`, `FAILUREMODE_CRITIC_API_KEY` or `ANTHROPIC_API_KEY` | `claude-haiku-5-5` |
| `openai` | Any OpenAI-compatible `/chat/completions` endpoint, such as OpenAI, vLLM or Ollama | `--critic-api-key`, `FAILUREMODE_CRITIC_API_KEY` or `OPENAI_API_KEY` | `gpt-4o-mini` |
| `gemini` | The Gemini API, or `--critic-url` | `--critic-api-key`, `FAILUREMODE_CRITIC_API_KEY` or `GEMINI_API_KEY` | `gemini-2.5-flash` |

`--critic-model` picks another model. All three send the same prompt and read the same verdict.

For Claude models, use `--critic anthropic`. It asks the model for the verdict in a fixed JSON shape
and sends no sampling settings, as the current API requires. Anthropic's OpenAI-compatible endpoint
does not work with `--critic openai`, because it refuses the JSON setting that provider asks for.

`--critic openai` asks for a JSON answer (`response_format`) and a low temperature. If an endpoint
answers that it does not accept one of those settings, FailureMode sends the request again without
it, once, and leaves it out until it restarts. This was tested against local test servers only.

**Which runs the model reads.** By default, only runs the built-in checks already flagged. A model
cannot then catch a run those checks missed. To have it read every run of an agent, give the agent
a contract with `critic_policy` set to `always`. `sample_pct` sends a share of the clean runs as
well (`pct` is a number from 0 to 1, so 0.25 is one in four; a number outside that range is
refused), and `never` sends none. Without a contract, only flagged runs are sent. With `always`, each
run is one call to the model, so 1,000 runs a day is 1,000 calls a day, each billed by the provider
for the scrubbed run it reads. The prompt keeps at most 8 KB of each tool input and output and 16 KB
of the final answer.

The model adds to the built-in rule check. It does not replace it. On a run with a contract both
run, and the worse verdict counts.

A run whose contract is `restricted` or `critical` is never sent to a public endpoint: it goes to
the model only when you pass `--critic-vpc-local`, which requires a private `--critic-url` and
refuses public provider hosts. Such a run gets the built-in check only.

If the model call fails, the run is reported as Needs review, never as Verified, and the built-in
check still counts. A problem is listed under System problems, in `/healthz` and in
`failuremode doctor`, with a next step that fits the error: a refused key, a refused request or
model name, a provider that stays rate limited or overloaded, or an answer that could not be read.
A rate limit or an overload is tried up to three times, waiting as long as the provider asks, up to
30 seconds. The API key is never written to a log, an error or the database.

**Second review, from the dashboard.** The side panel has a **Second review** switch. It is off
until you turn it on. Turning it on asks for a provider (Anthropic, OpenAI or a compatible
endpoint, or Google Gemini) and that provider's API key. The key is stored with the other settings
and never shown again. One setting says what the model reads: **Flagged runs only**, which is
where it starts, or **Every run**, which is one model call per run. A contract with
`critic_policy: never` keeps that agent's runs away from the model either way. On a hub the
switch is shown to a key that may change settings. A server started with `--critic` keeps that
model, and the switch is locked.

A second review turned on this way can do one thing the `--critic` model cannot. When the rules
flagged a run as a Silent failure and the model reads the run and finds no hidden failure, the two
disagree, and the run goes to **Needs review** with both sides on the card: what the rules flagged
and why the model thinks it is a wrong flag. It never marks a run Verified. The flag stays as it
is when the model finds a problem itself, says it cannot tell, is less than 70 percent sure, does
not answer, or when a contract limit was broken. This has not been measured on the labelled test
set yet, so nobody knows how often it removes a wrong flag or weakens a right one.

A model can take many seconds to answer. A client that sends a run and waits for the verdict, such
as the Python kit with its 15-second limit, may stop waiting first. The run is still checked and
saved, but that client counts it as not sent. Send with `async=true`, as the Claude Code hook does,
to avoid this.

## Reports, alerts and issues

Every run that is not healthy produces two reports from the same evidence.

- **Operator**: a status (Verified, Needs review or Silent failure), what happened, the impact on
  the output, and a suggested next step, in plain language.
- **Engineering**: the failure code, the issue fingerprint, the baseline z-score, the offending
  spans with `[REDACTED:...]` tokens in place, and the critic's reasoning. It can be copied as
  Markdown or downloaded as a JSON incident bundle.

**Slack.** Set `FAILUREMODE_SLACK_OPERATOR_WEBHOOK_URL` for plain-language cards with Confirm,
Expected and Escalate actions, `FAILUREMODE_SLACK_ENGINEERING_WEBHOOK_URL` for cards with the
fingerprint, occurrence count, failure code, z-score and spans, or `FAILUREMODE_SLACK_WEBHOOK_URL`
for one combined card. Preview a run's card with
`GET /v1/runs/{id}/report?audience=operator|engineering&format=slack`, or with **Slack Card Preview**
on a run in the dashboard. `FAILUREMODE_WEBHOOK_URL` sends a generic JSON alert instead.

**Issues.** Runs that are not healthy are fingerprinted (`FM-XXXXXXXX`) and stored
(`GET /v1/issues`). Slack and webhooks fire for a new issue or a higher severity, not for every
repeat, and that survives a restart. A Needs review run is a question and not a finding, so it is
quieter: it is always kept in the Inbox, a companion on one computer sends no alert for it, and a
hub sends one alert when the same issue has been seen on a second machine.

**Send to Engineering.** The first escalation on a run alerts Engineering: the engineering Slack
webhook, the combined Slack webhook and the generic webhook, whichever are set, and a Linear ticket
when automatic tickets are on and the issue has none yet. The same happens when the note reaches a
hub by sync. `POST /v1/runs/{id}/feedback` answers with what happened:

```json
{
  "notification": {
    "summary": "failed",
    "channels": [{ "channel": "slack_engineering", "delivered": false, "detail": "HTTP 404" }],
    "queued_for_hub": false
  }
}
```

**This Was Expected.** The same route records the note. It also creates a rule that quiets that
failure code on that agent and tool, when the caller is a local companion without keys or a hub
key with the `engineer` or `admin` scope. Findings of critical severity are never quieted. A hub
key with only the `operator` scope saves the note and gets `"limited"` in the answer: "Saved. This
key cannot stop the pattern from being flagged again; an engineer can do that from the run or the
Inbox." The Expected button on a Slack alert saves the note and creates no rule either: the hub
checks Slack's signature, not the person, so it treats a press like an operator's. A note that reaches a hub by sync creates no rule there.

`summary` is `delivered`, `failed`, `partly_failed`, `none_configured` or `not_repeated`. The
dashboard turns it into a sentence for the person who pressed the button, and the Inbox shows the
outcome under the note. A later note on the same run is `not_repeated`: it is saved, and no second
alert goes out.

**Desktop notifications.** **Quiet Desktop Notifications** in Settings is off by default. When it
is on, and the browser allows it, the open dashboard page shows one notification for each new
Silent failure run. These
are the browser's own notifications, so the page must still be open in a browser. A second
checkbox, **Open the run when I click a notification**, is also off by default and can be turned
on only while notifications are on. With it on, clicking a notification brings the page to the
front and shows that run. With it off, a click only dismisses the notification.

**Test alerts.** `POST /v1/settings/test-alert`, or **Send Test Alert** in Settings, sends a short
test message to every saved alert channel and returns the same `summary` and `channels`.

**FailureMode's own problems.** `GET /v1/system/problems` lists what FailureMode itself is failing
to do, as `active` and `recently_resolved`. `GET /healthz` carries the same list in
`system_problems`, with `system_problem_count`, and the pause state in `capture_paused`. The
dashboard shows it as a notice on every page and under Settings → System status, and
`failuremode doctor` shows it as the `system_problems` check. The list is kept in memory and starts
empty after a restart. Two entries report something that happened and close by themselves:
`run_shortened` stays for a day after the last run that was too large to keep whole, and
`run_lost` stays for a week after the last run that was given up on. `run_lost` is read from
`~/.failuremode/hook-status.json`, so it comes back after a restart.

**Pausing.** On a companion, `GET /v1/capture` returns the pause state,
`POST /v1/capture/pause` with `{"for_minutes": 30}` or `{"for_minutes": null}` pauses, and
`POST /v1/capture/resume` resumes. While paused, senders get their normal success status with
`{"recorded": false, "paused": true}`. A hub does not offer pause, and answers `409`.

**Links.** The dashboard opens a run with `?run=<id>`, an issue with `?issue=<FM-XXXXXXXX>` and a
section with `?view=<section>`. **Copy link** on a run or an Inbox issue copies such an address,
and the links in Slack alerts use `?run=`. `failuremode open` opens the same links from a
terminal.

On a companion that sends its runs to a hub, the bottom of the sidebar has an **Open team hub**
link. It opens the hub in a new tab and leaves this computer's page where it was. The hub has no
link back, because it cannot know a visitor's own address: use the other tab, or
`failuremode open`.

## Hubs and sync

- **Sync.** A companion started with `--sync-to <hub_url>` queues scrubbed runs in a SQLite outbox
  and uploads them when the hub is reachable. The hub receives each run whole: every tool call with
  its inputs and outputs, the final answer, both reports, and the sender's login name and host
  name. The hub scrubs every stored field again and re-runs the always-on checks on the trace it
  received, so a run sent as healthy with a failing call still in its trace is corrected. A sender
  that removes the failing call before sending is not caught, and the critic is not run again on
  the hub. Each run records where it was scrubbed: `edge`, `local_ingress`, `hub_ingress`.
- **The API does not overwrite a stored run.** `POST /v1/runs` answers `409 Conflict` to a
  duplicate run id or one reused across departments. Sync answers `409` to an id reused across
  departments. A duplicate from the same department is answered `200` and left as it was, by
  design, so a companion that sends a batch twice is not told it failed. This is a rule of the
  API, not protection against someone who can write to the database file.
- **The audit chain is a consistency check.** `GET /v1/audit` and `failuremode doctor` detect one
  audit row that was edited, or a row removed from the middle. They do not detect deletion of the
  newest rows, a full re-hash after an edit, or an edit to a run: run rows are not in the chain.
- **A refused sync key is said plainly.** When the hub turns down this computer's key,
  `failuremode doctor` warns under `config_and_hub_sync` ("it turned down this computer's sync
  key (HTTP 401), so its runs will not reach the hub") and `failuremode status` shows the same
  problem. Doctor first checks that the hub answers, then that it takes the key, and says which
  of the two failed. It tests the hub named in `config.toml` or `FM_HUB_URL`, or the one given to
  doctor with `--sync-to` and `--sync-api-key` (or `FAILUREMODE_SYNC_TO` and
  `FAILUREMODE_SYNC_API_KEY`), the same values the companion was started with. It never prints
  the key.
- **Data files are private.** On macOS and Linux the companion keeps `~/.failuremode` at mode 700
  and the files in it at 600, sets that again each time it opens the database, and
  `failuremode doctor` warns under `data_permissions` when something is wider. A hub narrows its
  database files and leaves their folder alone.
- **Who ran it.** Each run carries the login name of the account that ran the agent and the
  computer's host name. Set `FAILUREMODE_USER` and `FAILUREMODE_HOST_ID` in the environment of
  `failuremode hook`, `wrap`, `wrap-http` or `proxy`, or of the Python SDK, to send something else.
  The TypeScript SDK takes `userId` and `hostId`.
- **Retention.** A companion deletes runs older than 14 days and, past 500 MB, the oldest runs
  first. A hub keeps runs for 90 days and has no size limit unless you set one
  (`--retention-days`, `--max-db-mb`). Both limits remove runs only: issue rows, notes and audit
  rows are kept.
- **Deleted runs.** A deleted run is overwritten in the SQLite file. A copy can remain in the
  write-ahead file (`-wal`) until the next checkpoint, which runs after each clean-up that removed
  runs.
- **`/healthz` needs no key,** on a hub as well. A companion returns the version, the mode,
  whether sync is on, the critic provider's name, whether keys are required, queue figures, the
  pause state and FailureMode's own problem list. A hub returns all of that only to a caller with
  a valid key. Anyone else gets `status` and `mode`, with every other field blank.
- **What a limited key is refused.** An `operator` key gets no scrub counts or categories: they
  read as zero on the run list and are empty on a run. A key with a department gets that
  department's run, scrub and open-issue figures from `GET /metrics`, without the storage and
  queue figures, and `GET /v1/storage/stats` answers it `403`, because those figures cover every
  department. The dashboard explains that in the database panel and does not ask.
- **Alert settings are in clear text.** Slack webhook addresses, the Slack signing secret and the
  Linear API key saved in Settings are stored unencrypted in the database. The API returns only
  whether each one is set.
- **Mission contracts stay on the node they were written on.** They are not carried by run sync.
- **Browser isolation in local mode.** The companion accepts requests without a key, so it refuses
  browser requests from any origin other than loopback or the configured `--dashboard-url`
  (`403 Forbidden`), and any request addressed to a host name that is not loopback, an IP address,
  or one passed with `--allowed-host`. That stops DNS-rebinding pages. A hub that requires keys also
  accepts its own origin, so the dashboard works on whatever host name the hub is reached by.
- **TLS.** `failuremode server` serves plain HTTP. Terminate TLS at your load balancer, Envoy or
  Ingress. [deploy/](../deploy/) has a Docker Compose file with Caddy and Prometheus, and Kubernetes
  manifests for a hub and a sidecar.
- **Keys.** Pass keys in environment variables (`FAILUREMODE_ADMIN_KEY`, `FAILUREMODE_SYNC_API_KEY`),
  not flags, so they never appear in `ps`.

[Deploy FailureMode in your organization](guides/organization.md) walks through all of it, including
a rehearsal of hub sync on one machine. [ACCESS.md](ACCESS.md) explains API-key scopes and what each
one can see.

## Repository layout

```text
crates/
  fm-core/       Domain types, the UnredactedRun -> RedactedRun boundary, mission contracts, OTLP
  fm-redact/     The scrubber: keys, seed phrases, tokens, RPC URLs, emails, card numbers, custom rules
  fm-detect/     The always-on checks and the rolling baseline
  fm-critic/     The critic: offline rule checker, Anthropic, Gemini, OpenAI-compatible
  fm-report/     Operator and Engineering reports; Markdown, JSON, CLI and Slack output
  fm-store/      SQLite and PostgreSQL storage, department isolation, sync outbox, audit chain
  fm-capture/    MCP wrappers, Claude Code and Grok hooks, the model proxy
  fm-server/     The `failuremode` binary: HTTP API, sync worker, embedded dashboard
sdks/
  typescript/    @failuremode/sdk
  python/        The failuremode Python package
examples/
  scenarios/     The four-scenario demo
web/             The React dashboard that is embedded in the binary
deploy/          Docker Compose, Caddy, Prometheus and Kubernetes templates
```

[CONTRIBUTING.md](../CONTRIBUTING.md) lists the test and lint commands.
