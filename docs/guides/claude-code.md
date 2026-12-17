# Use FailureMode with Claude

Claude Code is connected with a plugin, or with one command that adds three fail-open hooks. Pick one. A separate proxy covers Anthropic API traffic. Agents built with the Claude Agent SDK can record tools in process.

## 1. Install FailureMode and start the companion

```bash
curl -fsSL https://github.com/im-trustworthy/failure-mode/releases/latest/download/install.sh | sh
```

That installs the `failuremode` program. [Just me](solo.md#1-install-it) explains what the installer does, and how to build from source if there is no release for your computer. Skip it if `failuremode --version` already prints a version.

```bash
failuremode local --port 4318
```

## 2. Connect Claude Code

There are two ways. Use one, never both.

### The Claude Code plugin

```bash
claude plugin marketplace add im-trustworthy/failure-mode
claude plugin install failuremode@failuremode
```

Restart Claude Code. The plugin gives you:

- **The three capture hooks** (`PostToolUse`, `PostToolUseFailure`, `Stop`). The plugin carries them itself, so no hooks are added to `~/.claude/settings.json`.
- **A message when something is off.** At the start of a session, Claude Code tells you if the `failuremode` program is missing, so nothing is being recorded, or if Claude Code is connected twice.
- **The FailureMode tool server**, so Claude Code can read the Inbox and help with setup. You do not run `claude mcp add`. [Engineer](engineer.md#4-give-your-coding-agent-access) lists the tools and prompts for the Inbox, and [Set it up by talking](#set-it-up-by-talking) the ones for setup.
- **Four skills**: `/failuremode:setup`, `/failuremode:work-inbox`, `/failuremode:write-contract` and `/failuremode:pause-or-remove`.

**The plugin does not install the program.** It connects Claude Code to the `failuremode` program on your computer, and that program still does the recording. Step 1 installs it, or type `/failuremode:setup` in Claude Code and it walks you through it. The plugin finds the program on your `PATH`, in `~/.local/bin` or in `~/.cargo/bin`.

**Options.** Most people need none.

| Option | Default | Change it when |
| --- | --- | --- |
| FailureMode address (`server_url`) | `http://127.0.0.1:4318` | You started the companion on another port |
| Agent name (`agent_name`) | `claude-code` | You want Claude Code's runs listed under another name, or you want the volume check. Sessions under the default name are not compared with each other, because they are unrelated jobs |
| Department (`department`) | empty | Your admin gave you a department name |

Set one when you install, for example `claude plugin install failuremode@failuremode --config department=sales`. To change one later, type `/plugin` in Claude Code and choose FailureMode.

### Or one command

```bash
failuremode connect claude
```

That edits `~/.claude/settings.json` and writes a timestamped backup next to it (`settings.json.failuremode.<timestamp>.bak`). It registers `PostToolUse`, `PostToolUseFailure`, and `Stop`. Each hook runs:

```bash
failuremode hook --event <event> --server http://127.0.0.1:4318
```

The agent id defaults to `claude-code`. Run it again later and it changes nothing if those hooks are already present: the file is left as it is and no backup is written. Each time it does change the file, it saves a fresh timestamped backup beside it first. It keeps the newest 5 backups it made and deletes its older ones, and never deletes a backup it did not make. `failuremode disconnect claude` takes the hooks out again.

### Use one, never both

With the plugin and the settings-file hooks both in place, every run is recorded twice. Two commands tell you:

```bash
failuremode status
failuremode doctor
```

`status` has a **Claude Code** line. With both in place it says:

```text
  Claude Code   connected twice, so every run is recorded twice (3 hooks in ~/.claude/settings.json and the FailureMode plugin). Run `failuremode disconnect claude` to keep only the plugin
```

`doctor` marks `claude_hooks` as `[WARN]` and says the same. Claude Code also says so at the start of a session. The fix is one command, which keeps the plugin and removes the hooks from the settings file:

```bash
failuremode disconnect claude
```

To keep the hooks instead, run `claude plugin uninstall failuremode`.

When things are right, `claude_hooks` is `[PASS]`, and the line says which of the two ways you use. `[INFO]` means neither was found, which is right if you do not use Claude Code. A plugin turned on only inside one project does not show in these checks.

### See the first run

Restart Claude Code so it reloads settings. The next tool call is buffered on disk only after redaction, and the `Stop` hook sends the run to the companion.

The run is judged against Claude's closing message, which the `Stop` hook receives. An MCP tool or web fetch that returns an error, followed by an answer that does not refer to that failure, usually shows up as a Silent failure. Not always. It is not flagged when the same call succeeds later, or when the error blamed the input and a corrected call to the same tool worked. It is marked Needs review when a later call with different input worked and the answer does not mention the first one, or when the closing message is not in English. An answer that says what went wrong is usually not flagged. If FailureMode recorded tool calls but none of their results and no closing message, the run is marked Needs review, with that reason. A session that used only Claude Code's own tools is shown as Nothing to check.

Mission rules written in words, such as "US only", are checked on Claude Code runs when Claude's closing message holds the results as a table, a list, or a JSON or CSV block, and each item gives the value the rule needs: a "Region" column for "US only", a "Segment" column for "enterprise only". The run says what was read, such as "read 12 items from a table in the agent's closing message". When the closing message is prose, gives only counts, or shows only part of the list, the rule is listed as not checked, with the reason. FailureMode does not guess. "Enterprise only" is the one exception: with a prose answer it is judged from the rows the tools returned. The limits in a contract, such as a minimum number of results, are checked. They count the items in the closing message when it lists them. When the closing message is prose and states one total of what it found, such as "I found 14 accounts", that total is used. Otherwise the count is the size of the last outside tool result. The run says which of these it used. Every run, flagged or not, lists each rule as broken, met or not checked.

Claude Code's own workspace tools (`Bash`, `Read`, `Edit`, `Write`, `Grep`, `Glob`, and the like) are recorded in the trace, but a failed command, a missing file, or a capped file listing from one of them is not counted as a hidden failure. Claude reads those results and works around them. That is a deliberate gap: a failing test followed by "all tests pass" is not caught. Each card says how many tool results were checked and how many were left out as workspace tools.

FailureMode keeps text only. When Claude Code reads an image or a PDF, the run shows a note such as "Image, PNG, 47 KB. Not stored" in its place. A session with very large tool results is shortened to fit: the largest results are replaced by a note, and the run card says so.

![A Claude Code session marked Silent failure after a swallowed tool error, above a Verified one](images/operator-claude.png)

## 3. Record Anthropic API traffic

```bash
failuremode proxy --provider anthropic --port 4323 --agent-id claude --server http://127.0.0.1:4318
export ANTHROPIC_BASE_URL=http://127.0.0.1:4323
```

The proxy forwards `/v1/messages` to `https://api.anthropic.com` and scrubs the body before it stores a run. Keep your `ANTHROPIC_API_KEY` in the environment. The proxy forwards the `x-api-key` header and does not need its own copy.

If you only want tool-level silent failures, the hooks in step 2 are enough. Leave `ANTHROPIC_BASE_URL` unset and Claude keeps talking to Anthropic directly.

## 4. Claude Agent SDK

For an agent you run yourself, record each tool on a `RunTracker` and finish the run when the agent stops:

```ts
import { FailureModeClient } from "@failuremode/sdk";

const fm = new FailureModeClient({
  agentId: "claude-code",
  departmentId: "local",
  model: "claude-sonnet-4-5",
  edgeRedact: true,
  printOperatorCaveat: true,
});

const tracker = fm.startRun();
const hooks = fm.createClaudeAgentHooks(tracker);

// Pass `hooks` to the Claude Agent SDK query (PreToolUse, PostToolUse, PostToolUseFailure).
const output = await yourAgent(prompt, hooks);
await tracker.finish(output);
```

`createClaudeAgentHooks` accepts the SDK's camelCase and snake_case payloads. `edgeRedact` scrubs recognised secrets before the run leaves the process.

## Set it up by talking

Claude Code can do the setup with you, through the FailureMode tool server. You install the program and start the companion yourself (step 1). Claude does the rest, and asks before each change.

**1. Give Claude Code the tool server.** With the plugin you already have it. Without the plugin:

```bash
claude mcp add failuremode -- failuremode mcp --db ~/.failuremode/state.db
```

If the companion is not on port 4318, add `--server http://127.0.0.1:<port>` after `mcp`. Restart Claude Code.

**2. Say it.**

```text
set up FailureMode
```

With the plugin, `/failuremode:setup` starts the same conversation. The tool server also offers it as a prompt named `setup`.

**What Claude will ask.** It first reads where things stand and tells you. Then it works through what is left, one thing at a time:

- Whether to connect Claude Code. It shows the lines it would add to `~/.claude/settings.json` and waits for your answer. If the plugin already connects Claude Code, it adds nothing. If FailureMode's hooks are in the file and do not work, it says why and shows the repair.
- What each agent is for and what must never go wrong. It turns your words into a draft contract, lists what your words did not settle, and marks each rule as one the built-in checker can judge or one that needs a model-backed critic. Nothing is saved until you agree to the preview.
- Whether to make one sample run that hides a failure, so you can see FailureMode catch it. That shows FailureMode judges a hidden failure correctly. It does not show that runs from your own agent are arriving: ask Claude for the last run seen from each agent.
- For anything only you can do, such as `failuremode install`, it gives you the command and waits.

It ends with a short summary: what is watched, what is not, how to undo each change, and where the dashboard is.

**Which tools read.** `setup_status` reads where setup stands. `find_agents` opens three files and nothing else: `~/.claude/settings.json`, and `.claude/settings.json` and `.claude/settings.local.json` in the folder the tool server was started in. `propose_contract_update` drafts a contract and saves nothing.

**Which tools change something.** Three, each in two calls. The first call changes nothing and returns a preview and a token. The second call makes the change, and only with that token. The assistant is told to show you the preview and to make the second call only after you say yes. The tool server cannot see your answer, and it cannot check that the assistant showed you the preview. What it enforces is the token: it is tied to the exact change in the preview, works once, expires after 5 minutes and is forgotten when the tool server stops. If the file or the contract changed after the preview, the change is refused and Claude has to preview again.

| Tool | What it can change | What it cannot do | To undo |
| --- | --- | --- | --- |
| `connect_agent` | Adds the three hooks to `~/.claude/settings.json`, or rewrites FailureMode hooks there that do not work, after writing a timestamped backup beside it. The preview shows every line that changes, and no other line of the file changes: key order, numbers, spacing and line endings stay as they were. It is the same change `failuremode connect claude` makes. If the file is a link to a file, the change is written to that file and the preview says so | Write any file but that one and its backup, including a project's `.claude` folder. It refuses when the tool server is pointed at a team hub, and when the file is not valid JSON, says the same key twice, is read-only, or is a link that leads nowhere, to a folder or back to itself. It never changes `disableAllHooks` | `failuremode disconnect claude`. If nothing else changed the file or removed the backup in between, that puts it back byte for byte. Otherwise it takes out the FailureMode hooks, with a `hooks` setting left empty by that. It takes out every FailureMode hook, so if some were in the file before, copy the backup back instead: the answer gives the command |
| `save_contract` | The contract saved for one agent. It can add to a contract and tighten it. On a team hub it needs an engineer key for the contract's department | Loosen a saved contract: lower or remove a limit, lower the risk tier or the data classification, make the critic policy read fewer runs, remove or reword an existing rule or section, or add a rule that it recognises as cancelling an existing one. It refuses, names each and shows the difference. It compares words and cannot judge meaning, so read each preview. Change runs, issues, alert settings, keys or any file | A person changes it back in the dashboard, on the **Agents** page (**Fleet** on a hub): taking back what a save added is loosening, which the tool refuses. These tools cannot delete a contract; a person can, on the same page, and the runs are kept |
| `prove_it_works` | Asks FailureMode to make one sample run that hides a failure, puts it through the real checks and returns the verdict, the reason and a link to the run. FailureMode marks the run as a sample itself. Its report starts with "Sample run, not a real agent." wherever the report is shown or exported, and the run carries `"sample": true` wherever it is listed or exported, a replay fixture included. It appears in the Inbox like any flagged run. It never raises an alert, never opens a ticket and is never sent to a team hub | Touch a run from an agent, whatever the agent is called: no run that arrives from outside can be a sample, and the name `sample-coding-agent` is only a label. It refuses when the tool server is pointed at a team hub, which has no samples | Ask Claude to remove the sample runs. That deletes the runs FailureMode marked as samples, with their notes and issues, after a preview |

**What "connected" means.** The tools call Claude Code connected only when all three hooks are in `~/.claude/settings.json`, each is as `connect` wrote it, each runs a program that exists, each sends to this FailureMode, and hooks are not switched off; or when the plugin is on for your user. Hooks that are there and do not work are reported as that, with the reason: a hook whose matcher was changed so it runs for some tools only, or whose `type` is not `command`, is reported as altered, and `connect_agent` offers the repair. A plugin turned on in one project is reported as connected in that project, not for the whole computer.

**When hooks are switched off.** `disableAllHooks` stops every hook, FailureMode's and the plugin's included. Claude Code takes it from the file that ranks highest among those that set it: the project's `.claude/settings.local.json`, then the project's `.claude/settings.json`, then `~/.claude/settings.json`. The status names the file that switched hooks off, for example "Connected for the other projects on this computer, but hooks are switched off in this project". No tool changes that setting. Settings an organization manages are not read.

**Something else at the address.** If another program answers at the FailureMode address, the tools say "Something else is answering at this address" and change nothing.

**What counts as loosening.** [The reference](../REFERENCE.md#the-tool-server) has the full table of what `save_contract` refuses and what it allows.

**Every change is logged.** Each one adds an entry to the audit log: `contract.upserted`, `run.ingested` marked as a sample, or `sample_runs.removed`. `connect_agent` writes two, to the database file the tool server was started with (`--db`): `agent.connect_started` before it touches the settings file and `agent.connected` after. If it cannot write the first, it does not change the file. If it cannot write the second, it puts the file back and says so. If the tool server is stopped between the two, `setup_status` names the change that was started and never finished.

**Undo is exact, with one exception.** `failuremode disconnect claude` gives back the earlier file byte for byte when nothing else changed the file or removed the backup. When FailureMode hooks from an earlier version were already in the file, disconnect takes those out as well, so the exact undo is to copy the backup back. The answer to `connect_agent` gives that command.

**A preview changes nothing.** Every preview carries `"nothing_changed_yet": true`. If something goes wrong inside one tool call, that call is refused in plain words and the tool server keeps running.

**What no tool does.** None installs, starts, stops or removes the background service. None changes alert settings or keys. None shows a key or a webhook address: `setup_status` says only whether alerts are set up and of which kind. None opens a pull request or edits code.

## Pause, stop or remove

`failuremode pause --for 30m` stops recording for a while without disconnecting anything. To disconnect Claude Code, run `failuremode disconnect claude` for the hooks, or `claude plugin disable failuremode` for the plugin. [Pause, stop or remove](pause-stop-remove.md) covers the rest, including taking FailureMode off your computer.
