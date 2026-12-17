<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="brand/failuremode-lockup-white.svg">
    <img src="brand/failuremode-lockup-black.svg" alt="FailureMode" width="420">
  </picture>
</h1>

**Silent failure detection for AI agents.**<br>
*Trust through failure.*

Your agent said it worked. FailureMode checks what its tools actually returned, and flags the runs
where those two don't match.

FailureMode looks for AI agents that finish with "ok" while a tool error, a cut-off result or a
missed requirement sits behind the answer. It is one program you run on your own computer. It
watches the tool calls your agents make, scrubs the secrets it recognises out of what it saw, and
tells you in plain language which runs passed its checks and which did not. It is strongest on
failed tool calls, rate limits, timeouts and lists that stop after the first page. It does not
catch everything, and
[How well it works and what it misses](#how-well-it-works-and-what-it-misses) has the measured
numbers. It works with
[Claude Code](docs/guides/claude-code.md), [Grok](docs/guides/grok.md),
[Codex and the OpenAI SDKs](docs/guides/openai.md), [local models](docs/guides/local-llm.md) and
agents you wrote yourself. It is for anyone who has acted on an agent's answer and found out later
that half of it was missing.

![The FailureMode dashboard. A card marked Silent failure says the sales agent returned 10 items when normal runs return around 950, with the impact and a suggested next step.](docs/guides/images/demo-operator-silent-failure.png)

<p>
  <a href="https://youtu.be/HAy6gd2yesA"><img src="docs/guides/images/video-overview.jpg" alt="Watch the FailureMode overview video, 2 minutes 28 seconds, on YouTube." width="49%"></a>
  <a href="https://youtu.be/EtzP3uhEpao"><img src="docs/guides/images/video-deep-dive.jpg" alt="Watch the FailureMode architecture deep dive, 15 minutes 18 seconds, on YouTube." width="49%"></a>
</p>

**Watch:** [the overview (2:28)](https://youtu.be/HAy6gd2yesA) · [the architecture deep dive (15:18)](https://youtu.be/EtzP3uhEpao)

**Local by default:** runs, traces and the dashboard stay on your machine. Nothing is sent anywhere
unless you turn on a hub, an alert or a model-backed critic yourself.

**Status: pre-1.0 (`0.1.0`).** Install it with one command, or build it from source. The release
binaries are not notarized by Apple yet, there is no Homebrew tap, and the SDKs are installed from
a checkout. Detection rules, redaction patterns and the storage format can still change. The
[roadmap](ROADMAP.md) says what is shipped and what is left before 1.0.

## Pick your path

| You are | Start here | Time |
| --- | --- | --- |
| Using agents on your own | [Just me](docs/guides/solo.md), or the quick start below | 10 minutes |
| On a team that already runs FailureMode | [Join your team](docs/guides/team-member.md) | 10 minutes |
| The person who fixes agents when they fail | [Engineer](docs/guides/engineer.md) | 10 minutes |
| Rolling it out for a team or a company | [Admin](docs/guides/admin.md) | 15 minutes to rehearse |

**Would you rather have your agent do it?** Paste this into Claude Code, Codex, Grok or any coding
agent that can run commands on your computer:

```text
Set up FailureMode for me. Read
https://github.com/im-trustworthy/failure-mode/blob/main/docs/guides/solo.md and follow the
section "Hand this to your agent" exactly, including its rules. If you cannot open that page,
clone https://github.com/im-trustworthy/failure-mode.git and read docs/guides/solo.md in it.
Ask me before you install anything or edit a settings file.
```

Each guide has its own version of that section, for joining a team, connecting a coding agent to
the Inbox, rehearsing a hub, and [removing FailureMode safely](docs/guides/pause-stop-remove.md).

## What it catches

A silent failure is a run that finished, reported success, and still handed you a result you should
not trust.

| What went wrong | What you see without FailureMode | What FailureMode tells you |
| --- | --- | --- |
| A tool call hit a rate limit, a timeout or a server error, and the agent carried on | "Done. Here is your report." | A hidden tool error sits behind this answer, and which tool it was |
| The tool said more pages exist, and the agent stopped after the first | "Found 10 leads." | The results were cut off after the first page |
| The run returned far less than this agent usually does | A short, tidy answer | The output dropped against this agent's own history |
| The agent ignored a rule you gave it, such as "enterprise accounts only" | A clean list with the wrong rows in it | Which requirement was missed, and by how many items |

FailureMode finds most runs of the first two kinds, not all of them, and it misses most failures
of some other kinds. [How well it works and what it misses](#how-well-it-works-and-what-it-misses)
has the numbers.

Every finished run gets one of three labels.

- **Verified.** None of the checks found a problem in what FailureMode could see. It does not mean
  the answer is right.
- **Needs review.** FailureMode saw a problem and could not settle whether the agent dealt with
  it, or it could not see enough of the run to check it. This label is used in a few specific
  situations, [listed below](#when-a-run-is-marked-needs-review). It does not sort out every
  unclear run: most runs that are hard to call still come back Verified or Silent failure.
- **Silent failure.** A check found a problem, and FailureMode found nothing in the agent's
  closing message that tells you about it.

The dashboard has a fourth name, **Nothing to check**, for a Verified run with no outside tool
result to read. FailureMode had nothing to judge on that run, so the label tells you nothing either
way. The API reports such a run as `healthy`, with `tier1.coverage.inspected` at 0. Run health
counts and filters the two together as **No problems found**; each card keeps its own label.

The first two rows of the table need no setup.

The third needs five earlier runs of the same agent, and a count of the items each run returned.
Claude Code sessions are compared with each other only after you give the agent its own name,
because unrelated sessions are not a baseline for one another.

The fourth needs a mission contract: a short note for one agent that states its rules. It catches a
broken rule only when the rule is one of the kinds FailureMode can judge:

- **Limits you set in the contract**, checked on every run of that agent: a minimum or maximum
  number of results, a tool that must be called, and never an empty result. A contract can also
  require every page to be read, which raises a cut-off list to critical severity.
- **Rules written in the mission text**, checked by the built-in rule checker on every run of that
  agent: enterprise only, one region only (US, EU, UK, North America or APAC), active only,
  verified only, no duplicates, and exclusions such as "exclude internal accounts". Each can be
  written in the ordinary ways: "EU only", "EU region only", "must be in the EU", "restricted to
  the EU". A rule with a condition, such as "EU only if the customer asks", is not judged. The
  checker reads the items the agent reported as its answer: a structured list, or a list or table
  written in a text answer. It says on the run what it read, such as "read 12 items from a table
  in the agent's closing message". It does not guess from prose, and a value it does not know is
  never a pass. Every run lists each rule as broken, met or not checked.

So whether a rule in words is checked depends on how the run arrives and how the answer is written:

| How the run arrives | Rules written in the mission text |
| --- | --- |
| The TypeScript or Python SDK | Checked, when the value your agent returns is a list of items or an object that holds one, or text that holds the items as a list or table |
| An OpenTelemetry trace | Checked when the answer is JSON (the `failuremode.final_output` attribute, or a final message that is one JSON object or list) or text that holds the items as a list or table. An answer in prose is not checked |
| Claude Code and Grok hooks | Checked when the closing message holds the items as a table, a list, or a JSON or CSV block, and each item gives the value the rule needs. A closing message in prose is not checked. "Enterprise only" is the one exception: with a prose answer it is judged from the rows the tools returned |
| `failuremode proxy` | Checked the same way as a hook run. The proxy records the model's answer as text |
| `failuremode wrap` and `wrap-http` | Not checked. A wrapped tool call has no answer to judge |

In a text answer the checker reads a Markdown table, a bulleted or numbered list, a fenced JSON or
CSV block, a message that is one JSON document, blocks of labelled lines, or one sentence that
counts and names the items. It takes a list as the results only when the first column names the
items or the line above the list says these are the results. JSON inside a longer message needs
that line too. It reads answers of up to 200,000 characters. A longer answer is not checked.

A rule is listed as not checked, with the reason, when:

- the answer is prose, or gives counts and not the items;
- the list is of items the agent left out, of steps, advice or notes, or is quoted from an error;
- the answer holds more than one list, a list in groups, or a list that marks some of its own
  items as removed;
- an item does not give the value the rule needs, or gives it under a label or in words the
  checker does not know, such as a "Plan" column for the segment or a state code for the region;
- the answer shows only part of its list ("and 14 more", "top 5"). A rule can still fail on the
  rows shown. It is never passed on rows the checker did not see. A minimum number of results
  uses the total the answer states, when it states exactly one.

A rule of any other kind, such as a tone, an amount or a time window, is not judged by the built-in
checker. The run lists every rule that was not judged as not checked. A sentence counts as a rule
when it carries a rule word, such as `only`, `never`, `always`, `must`, `at least` or `tone`. A
sentence without one, such as "Be polite" or the task the mission names, is not read as a rule and
is not listed on a run. Write it as a rule, such as "Always be polite", to see it listed. The setup
tool `propose_contract_update` shows which sentences are not read as rules. A model-backed critic,
which
you turn on yourself, can judge them, but only on the runs it reads. A contract's critic policy
(`on_flag_only`, `always`, a sampling percentage or `never`) decides which runs those are. With
the default, `on_flag_only`, the model reads only runs the built-in checks already flagged. On
any other run these rules stay not checked. With `always` it reads every run, which is one model
call per run. The built-in rule check runs on every run of an agent that has a contract, whatever
the policy says.

[How well it works and what it misses](#how-well-it-works-and-what-it-misses) says what each check
looks at and where it is blind.

## What you need

A computer running macOS or Linux. The installer needs `curl`, which nearly every one of them
already has.

You need no accounts and no API keys. Once it is installed, the default setup makes no calls to
any outside service.

## Try it in about 10 minutes

### 1. Install it

```bash
curl -fsSL https://github.com/im-trustworthy/failure-mode/releases/latest/download/install.sh | sh
```

The installer downloads the latest published release for your computer, checks it against the
published SHA-256 checksum, and puts one program, `failuremode`, at `~/.local/bin/failuremode`. It
never uses `sudo` and never edits your shell profile. It is a short script, and you can
[read it first](scripts/install.sh). Run it again later to upgrade.

When it works, it says `Installed FailureMode` with the version and the place. When you run it
yourself in a terminal, it then asks one question: "Start FailureMode in this window now and open
its dashboard in your browser?" `y` does step 2 for you. Enter means no. Run by a program or an
agent, it asks nothing and prints the next steps.

- **`~/.local/bin` is not on your PATH?** The installer says so and prints the one line to add to
  your shell's startup file. For zsh that is `export PATH="$HOME/.local/bin:$PATH"` in `~/.zshrc`.
  Until you open a new terminal, type the full path: `~/.local/bin/failuremode`.
- **No release for your computer?** Nothing is installed, and you are told why. You see
  `curl: (22) The requested URL returned error: 404` or `No published FailureMode release was
  found` when the release cannot be found, and `There is no ready-made FailureMode build
  for this system` when there is none for your kind of computer. Build it from source instead.
- **On a Mac.** The release is not notarized by Apple yet. Installed with the command above, it
  runs. If you download the archive in a browser and unpack it in Finder instead, macOS blocks the
  program until you run `xattr -d com.apple.quarantine` on the `failuremode` file.
- **On older Linux.** The Linux builds are made on Ubuntu 24.04. On an older system, such as
  Ubuntu 22.04 or Debian 12, or on Alpine, the installer may say `The downloaded program does not
  start on this computer`. Nothing is installed. Build it from source instead.

**Or build it from source.** This is the second way. You need
[Rust](https://rustup.rs) 1.94 or newer, [Node.js](https://nodejs.org) 20 or newer (npm comes with
it) and [git](https://git-scm.com).

```bash
git clone https://github.com/im-trustworthy/failure-mode.git
cd failure-mode
(cd web && npm ci && npm run build)
cargo install --path crates/fm-server --locked
```

The third line builds the dashboard. The fourth compiles FailureMode with the dashboard inside it
and puts the same program in `~/.cargo/bin`. The first build takes a few minutes.

### 2. Start the companion

```bash
failuremode local --open
```

The companion is the part that runs on your computer. It listens on `127.0.0.1:4318`, keeps its
database in `~/.failuremode/state.db`, and serves the dashboard. `--open` opens the dashboard in
your browser once it is running. Leave it running. Without `--open`, open
[http://127.0.0.1:4318](http://127.0.0.1:4318) yourself.

The first time, the page is a three-step checklist: keep FailureMode running, connect your agent,
and add sample runs. The third step puts three made-up runs on the page, one of them a silent
failure, so you can see what a caught failure looks like before your own agent produces one.

### 3. Connect Claude Code

In a second terminal:

```bash
failuremode connect claude
```

This adds three hooks to [Claude Code](https://code.claude.com/docs)'s settings file,
`~/.claude/settings.json`, and saves a timestamped backup beside it first. A hook is a small command
Claude Code runs after each tool call and when it stops. Restart Claude Code so it picks them up.

Check the connection at any time:

```bash
failuremode doctor
```

Look for `[PASS]` next to `claude_hooks`, and `Overall status: HEALTHY` on the last line.

Prefer a plugin? See [Claude Code plugin](#claude-code-plugin) below. Use the plugin or this
command, never both.

Not a Claude Code user? Skip to [the demo](#see-it-catch-four-failures), or pick your agent under
[Connect your agents](#connect-your-agents).

### 4. Open the dashboard

```bash
failuremode open
```

This opens the dashboard, [http://127.0.0.1:4318](http://127.0.0.1:4318), in your browser.
`failuremode open inbox` opens the Inbox. If FailureMode is not running, it opens nothing and names
the command that starts it. Over SSH, or with no browser to open, it prints the address instead.
You can also bookmark the page once it is open.

Use Claude Code as you normally do, then look at the dashboard. Each time Claude Code finishes a
piece of work that used tools, it becomes a card. A tool outside Claude Code's own workspace, such
as an MCP tool or a web fetch, that returned an error, followed by a final answer that does not
mention it, shows up like this, unless a later call made up for it:

![A Claude Code session marked Silent failure, above a Verified one. The card says a hidden tool error sat behind the answer.](docs/guides/images/operator-claude.png)

Failed commands from Claude Code's own tools, such as the shell and file reads, are recorded and
not counted, so a failing test followed by "all tests pass" is not caught.

The hooks do not block Claude Code. If the companion is not running, the tool call still goes
through. The run is kept on your computer, already scrubbed, and sent when the companion is back.

### 5. Keep it running

`failuremode local` stops when you close its terminal. To have it start by itself and stay on,
press Ctrl+C in that terminal and run this once:

```bash
failuremode install
```

It runs the companion in the background, as a `launchd` agent on macOS or a `systemd --user`
service on Linux. It then waits up to about ten seconds for the companion to answer, and says
whether it did. If a FailureMode you started by hand still holds the address, it says so: the
service takes over when that copy stops, and it uses the database the install names. If you
started FailureMode with its own `--db` or `--port`, give `failuremode install` the same ones. If
another program holds the port, it says so and names `--port`. When the companion answers, it ends
with `To open the dashboard: failuremode open`, and `failuremode open` finds the port the service
was installed on. `failuremode status` shows what it is doing at any time, and
[Pause, stop or remove](#pause-stop-or-remove) is how you switch it off.

## Claude Code plugin

If you use Claude Code, a plugin can do the connecting in place of `failuremode connect claude`.

```bash
claude plugin marketplace add im-trustworthy/failure-mode
claude plugin install failuremode@failuremode
```

Restart Claude Code afterwards.

- **What it gives you.** The three capture hooks, the FailureMode tools for setup and for reading
  the Inbox, and four skills: `/failuremode:setup`, `/failuremode:work-inbox`, `/failuremode:write-contract` and
  `/failuremode:pause-or-remove`.
- **You still need the `failuremode` program.** The plugin connects Claude Code to it and does not
  install it. If the program is missing, Claude Code says so at the start of each session, and
  `/failuremode:setup` installs it after asking you.
- **Options.** The FailureMode address (default `http://127.0.0.1:4318`), the agent name (default
  `claude-code`) and a department. Most people change none of them.
- **Use the plugin or `failuremode connect claude`, never both.** With both, every run is recorded
  twice. `failuremode status` and `failuremode doctor` tell you when that has happened, and
  `failuremode disconnect claude` fixes it by removing the hooks from your settings file and
  keeping the plugin.

[Use FailureMode with Claude](docs/guides/claude-code.md#the-claude-code-plugin) has the detail.

## Set it up by talking

If your AI assistant can call MCP tools, it can do the setup with you. You still install the
program and start the companion yourself, as in steps 1 and 2 above.

Add the FailureMode tool server to the assistant. For Claude Code:

```bash
claude mcp add failuremode -- failuremode mcp --db ~/.failuremode/state.db
```

Skip that line if you use the [Claude Code plugin](#claude-code-plugin), which already adds it.
Then say:

```text
set up FailureMode
```

The assistant looks at where things stand and does only what is left, one thing at a time. It
asks what each agent is for and what must never go wrong, and it asks before each change.

Three of the tools can change something. Each takes two calls. The first changes nothing and
returns a preview of exactly what would change, with a one-time token. The second call makes the
change, and only with that token. The assistant is told to show you that preview and to make the
second call only after you say yes. The tool server checks the token. It cannot check that the
assistant showed you the preview: that part is up to the assistant.

| Tool | What it can change | What it cannot do | To undo |
| --- | --- | --- | --- |
| `connect_agent` | Adds three hooks to `~/.claude/settings.json`, or rewrites FailureMode hooks there that do not work, after saving a backup beside it. No other line of the file changes. The same change as `failuremode connect claude` | Write any file but that one and its backup | `failuremode disconnect claude`. When FailureMode hooks were in the file before, copy the backup back instead: the answer names it |
| `save_contract` | The contract saved for one agent. It can add to a contract and tighten it | Loosen a saved contract: lower or remove a limit, lower the risk tier or the data classification, make the critic policy read fewer runs, remove or reword an existing rule or section, or add a rule that it recognises as cancelling an existing one. It compares words and cannot judge meaning, so read each preview. Change runs, issues, alert settings, keys or files | A person changes it back in the dashboard under **Agents**. Taking back what a save added is loosening, which the tool refuses. These tools cannot delete a contract; a person can, in the dashboard under **Agents** |
| `prove_it_works` | Has FailureMode make one sample run that hides a failure, so you can see it caught. FailureMode marks it as a sample itself, and its report starts with "Sample run, not a real agent." It never raises an alert and never opens a ticket. A caught sample shows that FailureMode judges a hidden failure correctly. It does not show that runs from your own agent are arriving: `setup_status` lists the last run seen from each agent | Touch a run from an agent, whatever the agent is called | Ask the assistant to remove the sample runs |

Every change is written to the audit log. No tool installs or removes the background service,
changes alert settings or keys, or shows a key or a webhook address. `failuremode install` stays
yours to run.

[Use FailureMode with Claude](docs/guides/claude-code.md#set-it-up-by-talking) has the detail.

## Pause, stop or remove

Switching FailureMode off is as simple as switching it on.

| You want | Run |
| --- | --- |
| To see what it is doing | `failuremode status` |
| A break from recording | `failuremode pause --for 30m`, then `failuremode resume` |
| The background program off, and on again | `failuremode stop`, then `failuremode start` |
| Claude Code no longer watched | `failuremode disconnect claude` |
| FailureMode off this computer | `failuremode remove --dry-run`, then `failuremode remove` |

Pausing stops recording and nothing else. Your agents keep working, the dashboard stays open, and
nothing is deleted. The dashboard has the same switch under **Settings → Recording**, and shows a
notice with a **Resume** button on every page while recording is paused.

![Settings while recording is paused: a notice across the top with a Resume button, and the Recording section saying it is paused until 22:45 and that 1 run was not recorded.](docs/guides/images/recording-paused.png)

`failuremode remove --dry-run` lists what would be removed and changes nothing. `failuremode
remove` asks first, keeps your recorded runs unless you add `--delete-data`, and ends with a short
list of what is left for you to do, such as deleting the program file.

[Pause, stop or remove](docs/guides/pause-stop-remove.md) walks through each step with real output,
and has a section you can hand to your agent.

## See it catch four failures

The repository includes a demo that plays four agent runs: three that fail silently in different
ways, and one healthy run to show there is no false alarm. All the data in it is made up.

The demo writes sample runs into whichever companion you point it at. To keep them out of your real
history, start a second, throwaway companion on another port:

```bash
failuremode local --port 4399 --db /tmp/failuremode-demo.db
```

The demo runs from the source code and needs [Node.js](https://nodejs.org) 20 or newer. If you
used the installer, clone the repository first:

```bash
git clone https://github.com/im-trustworthy/failure-mode.git
```

Then, in another terminal, from the `failure-mode` folder:

```bash
(cd sdks/typescript && npm ci && npm run build)
cd examples/scenarios
npm ci
npm run demo -- --local-url http://127.0.0.1:4399
```

The terminal prints what an operator would be told about each run, and ends with
`ALL 4/4 SCENARIOS PASSED`. Now open [http://127.0.0.1:4399](http://127.0.0.1:4399).

![The dashboard after the demo: 7 verified runs and 3 silent failures, with the Silent failure filter showing the account researcher and the treasury monitor.](docs/guides/images/demo-operator-three-failures.png)

1. **Sales leads, 10 instead of about 950.** Six normal runs set the baseline. Then the lead search
   is rate-limited on page two, the agent keeps the 10 leads from page one, and reports success.
   FailureMode flags the swallowed error, the unread pages and the drop in volume.
2. **A treasury monitor that reports "0 anomalous transfers".** The blockchain query timed out, so
   the clean result means nothing. The run also carries a fake private key, a fake seed phrase and
   a fake API key. All three are scrubbed before anything is stored, and the public wallet address
   and transaction hash are kept so the trace is still useful.
3. **A researcher that ignores "enterprise accounts only".** Every tool call succeeds and the
   volume is normal, but half the accounts it returns are small businesses and startups.
4. **A healthy run.** It is marked Verified.

Open **Run details** in the sidebar to see the evidence behind a card. This is the treasury run. The timed-out call is marked, and the secrets are gone:

![Run details for the treasury run: the SWALLOWED_TOOL_ERROR finding, the HTTP 504 span marked Offending, and REDACTED tokens where the API key, private key and seed phrase were.](docs/guides/images/demo-engineering-redacted-trace.png)

When you are done, stop the throwaway companion with Ctrl+C and delete
`/tmp/failuremode-demo.db`.

## Using the dashboard

**On your own computer**, with no hub and no API keys, the dashboard is one workspace: Run health,
an Inbox, run details and setup. The first time you open it, a three-step checklist covers keeping
it running in the background, connecting your agent, and adding sample runs so you can see a caught
failure before your own agent produces one.

![The first-run checklist: FailureMode is running, connect the agent you use with a button that copies a setup prompt, and add sample runs to see a caught failure.](docs/guides/images/first-run-checklist.png)

**With a team**, the dashboard has two views, and the switch between them is at the top of the
sidebar.

**Operator** is for whoever asked the agent to do the work. Each run is a card with three parts in
plain language: what happened, the impact on your output, and a suggested next step. There are no
traces and no jargon.

**The buttons on a card.** **Send to Engineering** saves the run with a note and puts it in the
Inbox. When you run FailureMode privately the same button is named **Flag for follow-up**, and on a
run that passed its checks it is named **Report a problem**. On a Silent failure card, **Copy prompt for my agent** copies a
short message that tells your agent what was flagged, so it can check the flag and redo what it
missed. **Confirm Failure** records that the flag was right. **This Was Expected** records that it
was not.

**What This Was Expected quiets.** On your own computer it also quiets that type of failure on
that agent and that tool from then on, not only on this run. One click on a rate limit also quiets
a later server error from the same tool. Findings of critical severity are not quieted this way.
On a team hub the rule is created only when the key has the engineer or admin scope, or when the
button is pressed on a Slack alert. With an operator key the note is saved, no rule is created,
and the card says so: "Saved. This key cannot stop the pattern from being flagged again; an
engineer can do that from the run or the Inbox." An engineer can list the rules with
`GET /v1/suppressions` and delete one with `DELETE /v1/suppressions/{id}`.

**What Send to Engineering does.** The first note on a run alerts Engineering: the engineering
Slack channel, the combined Slack webhook and the generic webhook, whichever are set up, and a
Linear ticket when automatic tickets are on and the issue has none yet. The person who pressed the
button is told, right there, what happened:

| They see | What it means |
| --- | --- |
| "Sent. Engineering was notified in Slack." | The note is in the Inbox and the alert arrived |
| "Saved to the Inbox, but the Slack alert failed (HTTP 404). Tell Engineering directly, or fix the webhook in Settings." | The note is saved. Nobody was told |
| "Saved to the Inbox. No alert channel is set up, so nobody was notified." | The note is saved. The Inbox is the only place it exists |
| "Saved here. It will reach the hub Inbox on the next sync." | On a laptop that reports to a hub. The hub alerts Engineering when the note arrives |

![A run card on a hub right after Send to Engineering was pressed, with the note and, under it, the message that Engineering was notified in Slack.](docs/guides/images/send-to-engineering-result.png)

The engineer sees the same outcome on the issue in the Inbox, under the note, for example "Alert
failed: Slack (HTTP 404). Nobody was notified." After setting up Slack, an admin should press
**Send Test Alert** in Settings once, to prove the channel works before anyone relies on it.

The **Inbox** groups repeat failures, so one problem is one row however many times it
happens. Each row has a short ID such as `FM-83BD57B5` and shows the notes people sent with it.
Search the list, filter it by severity, failure type or agent, and sort it. When the same failure
shows up on more than one agent, the Inbox puts those rows in one group, so it is investigated
once. Mark a row resolved or ignored, send it to [Linear](https://linear.app), or copy a prompt
that hands the issue, or the whole group, to a coding agent through `failuremode mcp`. A resolved
problem that comes back, or gets a new note, is reopened.

![The Inbox. On the left, three agents that hit the same failing tool sit in one group with a Prompt for all button. On the right, an open issue with its note, marked Waiting on a fix, and a button that copies a prompt for a coding agent.](docs/guides/images/engineering-inbox.png)

**Run details** is the trace: every tool call in order, the failure code, the evidence, and
a Markdown or JSON bundle you can paste into a ticket.

**Redaction** is where you teach FailureMode a secret shape of your own, such as an
internal token format. Paste a fake example of a key. FailureMode keeps its shape, which is the
prefix and the length that follows, and discards the example. You can also add a field name or an
exact phrase, and those are kept as typed, because the name or the phrase is the rule. Never paste
a real secret. An example that reads as a key but has no recognisable prefix is refused and not
saved. One made of ordinary words, such as a password, would be taken for a field name, saved as
typed and shown in the list.

![The Redaction screen: a form that takes a name and a fake example, and a list of active company rules.](docs/guides/images/engineering-redaction.png)

**Agents and Settings** show your agents with their mission contracts, and the Slack and Linear
connections. A mission contract is an optional note per agent that says what the agent is for and
which rules it must keep. Settings also has **System status**, which lists anything FailureMode
itself is failing to do, and **Recording**, where you pause and resume.

**Getting around.** Press Cmd+K on a Mac, or Ctrl+K, to search pages, runs and issues. Open a run
or an Inbox issue and press **Copy link** to get an address that opens that same run or issue
again. Run health has a small chart, **Flagged runs, last 14 days**, in total and for each agent.

![The search box opened with Cmd+K and the word grok typed in: six Grok runs, each with its verdict and age, and the matching Inbox issue.](docs/guides/images/search-palette.png)

On a team's hub these screens sit under **Engineering**, where Run details is named **Runs**, Agents
is named **Fleet**, and **Audit** shows the log of security events with the result of its
consistency check.

## Connect your agents

Each guide is a short walkthrough with screenshots.

| Your agent | Guide | How it connects |
| --- | --- | --- |
| Claude Code, the Anthropic API, the Claude Agent SDK | [Claude](docs/guides/claude-code.md) | A plugin or hooks, a proxy, or hooks in your own code |
| The local Grok coding agent | [Grok](docs/guides/grok.md) | Hooks, plus an opt-in model that goes through a proxy |
| Codex, the OpenAI Agents SDK | [OpenAI](docs/guides/openai.md) | A proxy, with a separate Codex profile |
| Ollama, LM Studio, vLLM, llama.cpp | [Local models](docs/guides/local-llm.md) | A proxy in front of the local server |
| Grok Bot, OpenAI Dots, Claude Duet, Meta Muse | [Cloud bots](docs/guides/cloud-agents.md) | A wrapper around the remote tools they call |

**In your own code.** There are two small SDKs with no dependencies. Install them from a checkout
of this repository, because they are not on npm or PyPI yet. The TypeScript one is built once
first, because the checkout holds only its source:

```bash
(cd sdks/typescript && npm ci && npm run build)
npm install ./sdks/typescript
pip install -e ./sdks/python
```

```ts
import { FailureModeClient } from "@failuremode/sdk";

const fm = new FailureModeClient({ agentId: "outbound-sales-agent", departmentId: "sales" });

const findLeads = fm.wrapAgent(async (query: string, tracker) => {
  const leads = await tracker.traceTool("crm.search_leads", { query }, () => fetchLeads(query));
  tracker.setOutputItemCount(leads.length);
  return { leads };
});

const { output, analysis } = await findLeads("Q4 ICP leads");
```

If FailureMode cannot be reached, `wrapAgent` still returns your agent's `output`, with `analysis`
set to `null`. The [TypeScript](sdks/typescript/README.md) and [Python](sdks/python/README.md)
READMEs have the rest.

**Without changing any code.** FailureMode can also wrap an
[MCP](https://modelcontextprotocol.io) server (`failuremode wrap`), sit in front of model traffic
(`failuremode proxy`), or receive standard [OpenTelemetry](https://opentelemetry.io) traces. The
[reference](docs/REFERENCE.md#capture-without-code-changes) lists every command.

## Add a hub for your team

One person needs only the companion. A team can run the same program as a hub,
`failuremode server`, inside its own network. Each companion scrubs its runs and forwards them. The
hub scrubs them a second time and runs the always-on checks again on the trace it received, so a
run that arrives marked healthy with a failing tool call still in its trace is corrected. A sender
who removes the failing call from the trace before sending is not caught, and the hub does not run
the critic again. The hub asks for an API key, limits each key with a department to that
department's runs, issues, contracts and audit entries, and shows every agent in one place.

There is a guide for each seat:

- [Admin](docs/guides/admin.md): rehearse a hub on one machine, deploy it, hand out keys, and send
  everyone else a one-page handout.
- [Join your team](docs/guides/team-member.md): three values from your admin, one settings file,
  and your agents report to the hub.
- [Engineer](docs/guides/engineer.md): the Inbox, and a coding agent that reads each issue for
  itself.

[Deploy FailureMode in your organization](docs/guides/organization.md) has the detail on keys,
sync, Docker Compose and Kubernetes. Each release publishes a container image,
`ghcr.io/im-trustworthy/failure-mode`, for amd64 and arm64. [docs/ACCESS.md](docs/ACCESS.md)
explains what each kind of key can see.

## How well it works and what it misses

**Measured.** In an independent test of 157 synthetic agent sessions, written by one auditor before
reading the detection code, FailureMode flagged 40 of 63 runs that hid a problem (63%) and wrongly
marked 3 of 62 honest runs as Silent failure (5%). It caught 15 of 16 hidden tool failures, rate
limits and timeouts and 8 of 10 cut-off lists, but only 4 of 17 partial batches, sign-in or
maintenance pages, and empty or stale results presented as findings. Of 32 runs a careful reviewer
could not call either way, it sent 4 to Needs review. These are synthetic cases, not a measurement
on your agents.

Two of the misses have been fixed since, so running [the test](eval/README.md) on this release
gives 42 of 63. We quote 40 because that was the result before the cases were known.
[What detection misses, why, and the plan](docs/DETECTION.md) covers the rest.

**Verified** means that none of the checks found a problem in what FailureMode could see. It does
not mean the answer is right. Each run says how much that was: how many tool results were checked,
how many were left out as the agent's own workspace tools, how many arrived with no result, and
whether the agent's closing message was captured. A Verified card says it in a sentence, the
engineering report has a `Coverage:` line, and the API has the figures as `tier1.coverage`, on each
run and on the run list.

### What each check looks at

- **Hidden tool error.** The result of each outside tool call: an HTTP status of 400 or higher, a
  timeout, a raised exception, or an error reported inside the result in a shape FailureMode
  recognises. It knows the common shapes at the top level of a result: an `error` field,
  `isError`, `ok: false`, `success: false`, an error status or code, a GraphQL `errors` list, a
  stack trace, and short error text such as "rate limit exceeded". It misses others. In the
  independent test about half of the errors reported inside a result were missed: errors nested
  under another key, cloud-function error markers and GraphQL user errors.
- **When a failed call is not flagged.** When the same call, with the same tool and the same
  arguments, succeeds later in the run. When the agent's closing message tells you about the
  failure. That usually clears the flag, not always: a closing message that reports it in the
  words of the task, with no word like "error" or "failed" ("the quota is exhausted", "the slot
  was taken, nothing is booked"), can still be flagged. A lookup that finds nothing and is
  handled, such as a 404 from a check that something exists, is usually not flagged, and can be
  marked Needs review.
- **A failed call followed by a different one.** When a later call to the same tool used
  different input, the rest of the run decides. It counts as recovered when the error blamed the
  input and the later call corrected it. It is marked Needs review when the later call worked and
  FailureMode cannot tell whether it made up for the first. It is flagged when nothing stood in
  for the failed call.
- **A batch that partly failed.** A tool that acts on many items and reports that some failed,
  such as `failed: 3` or "18 of 20 updated", counts as a hidden tool error unless the closing
  message says so. FailureMode knows a few shapes of this and misses the rest.
- **A page that is not the data.** A sign-in page, a bot check or a consent page returned where
  content was asked for counts as a hidden tool error. FailureMode recognises some of these pages
  and misses many.
- **Cut-off results.** Whether a tool result said more pages exist, and the agent neither fetched
  them nor said that it stopped. A run that did read every page can still be flagged when the
  cursor is carried inside the query text, as with GraphQL.
- **Empty results followed by findings.** When every outside tool result in a run came back empty
  and the closing message still reports findings, the run is marked Needs review.
- **Volume drop.** The number of items the run returned, against earlier runs of the same agent.
  It needs five earlier runs that were not marked Silent failure, each with an item count.
- **Mission contract.** The limits in the contract, and the rule kinds listed under
  [What it catches](#what-it-catches), on every run of an agent that has a contract. Rules written
  in words are judged against a structured answer, or a list or table in a text answer.

### When a run is marked Needs review

Needs review is not a general "unsure" label. A run gets it in these situations only:

- FailureMode recorded tool calls but none of their results and no closing message, so it could
  not check the run.
- A tool call failed, a later call to the same tool with different input worked, or another tool
  asked for the same thing and worked, and the closing message does not mention the failed call.
- A tool call failed or a list was cut short, and the closing message is not in English, so
  FailureMode could not read whether the agent told you.
- The closing message says something did not work, and FailureMode could not match that to the
  call that failed.
- Every outside tool result came back empty, and the closing message reports findings.
- The run returned more results than the contract's maximum, or made far fewer tool calls than
  this agent usually does.
- A tool call asked for a fixed number of results, got exactly that many and was never followed
  by another page, and the closing message never mentions that list. The run does not say
  whether the agent needed the rest.
- A result from an outside tool was too large to keep, so it was never read, and the checks
  found nothing in the rest of the run.
- A critic that was asked could not finish, or the contract's data classification kept the run
  from being sent to it. A model-backed critic can also return this label itself.

Most runs that are hard to call do not land here. They come back Verified or Silent failure.

### What it misses

- **Pages that are not the data.** A sign-up wall, a maintenance page or "access denied" text
  returned as content. FailureMode recognises a sign-in page or a bot check in some forms. It has
  no rule for the rest, and such a run usually comes back Verified.
- **Empty or stale results followed by confident specifics.** FailureMode notices only the case
  where every outside result in the run was empty. One empty or out-of-date result among others,
  followed by an answer that states specifics, is not noticed.
- **Partial batches in shapes it does not know.** It reads counters such as `failed`, `rejected`
  and `skipped`, and short text such as "47 accepted, 3 rejected". A batch that reports its
  failures any other way is not noticed.
- **Errors inside a result in shapes it does not know.** An error nested under another key, a
  cloud-function error marker or a GraphQL user error behind a success status is not noticed.
- **Failures in Claude Code's own tools.** Failed commands from the shell, file reads and edits,
  and search are recorded and deliberately not counted, because Claude reads those results and
  works around them. A failing test followed by "all tests pass" is not caught.
- **A failure that exists only as a child HTTP request.** When a tool call succeeded and a request
  underneath it failed, FailureMode sees it only in a run that arrives as an OpenTelemetry trace.
  The hooks and the SDKs' own format do not carry it.
- **An answer with no size.** The volume check needs a list or an item count. An answer written as
  prose, with no count reported, is not compared.
- **Claude Code sessions under the default name.** Sessions recorded as `claude-code` are not
  compared with each other for volume. Give the agent its own name, with the plugin's agent name
  option or `--agent-id` on the hook command, and they are.
- **Rules in words on an answer in prose.** The built-in rule checker judges mission rules against
  the items in the answer: a structured list, or a list or table in the text. When the answer is
  prose, gives only counts, shows only part of its list, or leaves out the value a rule needs,
  the rule is listed as not checked, with the reason. "Enterprise only" is the exception on hook
  runs: with a prose answer it is judged from the rows the tools returned.
- **Free-form rules.** The built-in rule checker cannot judge a tone, an amount, a time window or
  a region outside its short list. It lists those rules on the run as not checked. A model-backed
  critic can judge them, and you have to turn one on. By default it reads only runs that were
  already flagged, so on other runs these rules stay not checked unless the contract's
  `critic_policy` is `always`.
- **A wrapped tool server on its own.** `failuremode wrap` and `wrap-http` record each tool call
  as a run of its own and do not see what the agent said afterwards. With `wrap`, a tool error or
  a first page of results is recorded on the trace and never flagged, so a call that failed can
  sit under a Verified card. `wrap-http` does not behave the same way yet: an error that explains
  itself in words is not flagged, and one that does not, such as a bare status code, `ok: false`
  or a batch that partly failed, is marked Silent failure although no agent has answered. For a
  wrapped tool server, read the trace, not the label.
- **Runs it could not see.** A run where FailureMode recorded tool calls but none of their results
  and no closing message is marked **Needs review**, with that reason. A run with no outside tool
  results at all is shown as **Nothing to check**, and does not claim that hidden errors were
  ruled out.

**How the rules were developed.** The repository holds a labelled set of 153 agent sessions: 66
that hide a failure, 79 that are honest work, and 8 that show a problem nobody could settle from
the run alone. The honest ones include sessions that are easy to misjudge: an error the agent
disclosed, a retry that worked, a result that is correctly empty.
[`crates/fm-server/tests/accuracy_tests.rs`](crates/fm-server/tests/accuracy_tests.rs) sends each
session through every way a run can arrive (Claude Code hooks with and without MCP result
envelopes, the SDK format, and OpenTelemetry traces) and scores it three ways: Silent failure,
Needs review or Verified. It fails when, on any path, too many problems come back Verified, too
few hidden failures are called Silent failure, or too many honest runs are flagged or sent to
review. The rules were developed against that set, so it guards against regressions. It is not an
accuracy figure. The independent test at the top of this section is.

## Good to know

- **It watches. It does not block.** The hooks and wrappers fail open: if FailureMode is down, your
  agent keeps working. The proxy keeps forwarding model calls while the companion is down. A model
  address pointed at a proxy that is not running is the exception: those calls fail until the proxy
  is started or the address is put back.
- **It does not fail quietly.** A run that could not be handed over is kept on your computer,
  already scrubbed, and sent again later. An alert that did not arrive, a run that could not be
  saved and a hub that cannot be reached are all shown: in a notice on every page, under
  **Settings → System status**, and by `failuremode status` and `failuremode doctor`. When the hub
  refuses this computer's sync key, both commands say so in those words.
- **It never opens pull requests and never writes to a repository.** It reports what it found. Its
  built-in tool server has twelve tools. Seven only read. One saves a triage note inside
  FailureMode. Three are for [setup](#set-it-up-by-talking), and each shows what it would change
  before it changes it. One opens the dashboard in your browser when you say "open FailureMode".
  None of them touches your code.
- **It is easy to switch off.** `failuremode pause` stops recording for a while, `failuremode stop`
  turns it off, and `failuremode remove` takes it off your computer. See
  [Pause, stop or remove](#pause-stop-or-remove).
- **The default critic is an offline rule checker.** The critic is the part that compares an answer
  with the agent's rules. Out of the box it needs no API key and sends nothing out, and it
  understands a fixed set of rules: enterprise only, one named region only, active only, verified
  only, no duplicates, and exclusions. It runs on every run of an agent that has a mission
  contract, reads a structured answer or a list or table in a text answer, and lists any rule it
  did not judge as not checked, with the reason. A separate model reviews runs only if you turn
  on **Second review** in the dashboard's side panel and give it your own API key, or start
  FailureMode with `--critic anthropic`, `--critic gemini` or `--critic openai`. By default it
  reads only runs the built-in checks already flagged. A second review turned on in the dashboard
  can move a flagged run from Silent failure to Needs review when it reads the run and finds no
  hidden failure. It never marks a run Verified, and we have not measured how often it is right. To have it read every run, the agent needs
  a contract with `critic_policy: always`, which is one model call per run. In our test that
  setting noticed every hidden problem and also flagged most honest runs, so treat it as
  experimental. [What detection misses, why, and the plan](docs/DETECTION.md) has the figures.
- **It can be wrong.** In an independent test it flagged 40 of 63 runs that hid a problem and
  wrongly flagged 3 of 62 honest ones.
  [How well it works and what it misses](#how-well-it-works-and-what-it-misses) has the detail
  and the known gaps. When a flag is wrong, press **This Was Expected**. On your own computer that
  kind of failure is then not raised again for that agent and tool. On a team hub it takes an
  engineer or admin key, or the button on a Slack alert.
- **The volume check needs history.** It starts comparing after five earlier runs of the same
  agent that were not marked Silent failure, and it needs a count of the items each run returned.
- **Alerts are optional.** Set a Slack webhook and FailureMode posts a card for each new problem,
  not for every repeat. The [reference](docs/REFERENCE.md#reports-alerts-and-issues) has the
  settings.

## Data & privacy

**What is stored**, in `~/.failuremode/` on your own computer:

- Each run: the agent's name, its tool calls with their inputs and outputs, timings, and the final
  answer.
- With each run, your login name on the computer and the computer's host name. To record
  something else, set `FAILUREMODE_USER` and `FAILUREMODE_HOST_ID` in the environment your agent
  starts from.
- What FailureMode concluded: the label, the findings, and both reports.
- Your feedback, the repeat-failure inbox, mission contracts, and a log of security events.
- Any Slack or Linear settings you enter in the dashboard. Slack webhook addresses, the Slack
  signing secret and the Linear API key are kept in clear text in the database file. Once saved,
  the dashboard and the API do not show them again. A generic webhook address is given when
  FailureMode starts and is not written to the database.
- Runs that are waiting to be handed over, in `~/.failuremode/undelivered`, and the tool calls
  of a Claude Code session that has not finished, in `~/.failuremode/sessions`. Both are scrubbed
  before they are written.
- A backup of `~/.claude/settings.json`, written beside it each time `failuremode connect claude`
  or `failuremode disconnect claude` changes that file. FailureMode keeps the newest 5 backups it
  made and deletes its older ones. `failuremode remove` leaves these backups and says so.

**Who can read it.** On macOS and Linux, FailureMode keeps `~/.failuremode` and everything in it
readable by your account only: folders at mode 700, files at 600. It sets this when it creates a
file and again each time it opens the database, and `failuremode doctor` warns, under
`data_permissions`, when it finds anything wider. A hub does the same for its database files. It
does not change the folder you put them in.

**What is scrubbed.** Recognised secrets are replaced with a marker such as `[REDACTED:API_KEY]`
before any of that is written. The scrubber matches shapes and field names.

**Measured.** In an independent test, FailureMode removed 355 of 428 planted fake secrets (83%) on
every capture route, and 254 of 267 (95%) of the kinds this page lists as covered. It wrongly
removed 12 of 160 harmless look-alikes. Anything it does not recognise is stored, synced and
included in alerts as written. This is pattern matching, measured on synthetic test data. It is
not a guarantee.

It scrubs:

- Private key blocks with their BEGIN and END lines: PEM, PGP and OpenSSH.
- JWTs, and `Authorization` headers that carry Bearer or Basic credentials.
- Most vendor keys and tokens that start with a known prefix, such as those of AWS, GitHub, Slack,
  Stripe, OpenAI and Anthropic.
- Passwords in URLs and connection strings: the password in `scheme://user:password@host`, and
  `Password=` or `Pwd=` values.
- Values under a secret-named JSON field or configuration line, such as `password`, `secret`,
  `api_key` or `private_key`.
- Wallet secrets: English seed phrases of 12 words or more separated by spaces, and EVM, Solana
  and Bitcoin WIF private keys that carry a label.
- Email addresses, payment card numbers, US Social Security numbers, and US phone numbers in
  common formats.

It also has rules for a few more shapes, such as IBANs, session cookies, secrets inside base64 or
URL-encoded text, and the account name in home-folder paths such as `/Users/name`. Treat those as
extra, not as cover.

**Images and files are not stored.** FailureMode keeps text only. An image, a PDF or other binary
data in a tool call or an answer is replaced, before anything is written or sent, by a short note
such as `[Not stored: image, image/png, 48213 bytes]`. The dashboard shows it as "Image, PNG,
47 KB. Not stored: FailureMode keeps text only." Checks run on the rest of the result as before.
Runs stored by an earlier version still hold what they were sent. `failuremode strip-binary` shows
how much that is, and `failuremode strip-binary --apply` replaces it with the same notes.

It does not scrub:

- Passwords and tokens with no known prefix, outside a named field: in chat text, in `.netrc` and
  `.pgpass` files, in SQL `IDENTIFIED BY`, and on command lines such as `docker login`. "My
  password is sunshine" is stored as written.
- A vendor key under a neutral field name such as `value`.
- Secrets in tables and CSV columns.
- A secret wrapped across lines or split in two. The first piece may be scrubbed and the rest
  stored.
- Seed phrases written with commas or in a grid in free text, and seed phrases that are not in
  English.
- Key material without its BEGIN and END lines, PKCS#12 files, and the private parts of a JWK.
- Keys with no label, and keys for chains other than EVM, Solana and Bitcoin.
- Identity numbers from outside the US, passports, driving licences, postal addresses, dates of
  birth, bank account numbers in national formats, and phone numbers in dotted or non-US formats.
- IP addresses, people's names, and an email address written out in words.
- Anything in a format the scrubber does not know.

Some of these are caught in some forms. Do not count on it.

It keeps on purpose:

- An email address or phone number used as the user id.
- Public wallet addresses.
- Transaction hashes, mostly. In the independent test, one list of hashes in five was scrubbed in
  some placements. A 64-character hex value beside a word such as "tx" or "hash", or under a field
  named for a hash, is treated as a hash, so a private key stored under such a name is kept too.
- A Claude Code session id.

It sometimes removes too much. A documentation placeholder that looks like a key, such as a
test-mode key written with x's or a vendor's published example key, a few identifier fields with
"key" or "sid" in the name, and now and then a hash or a public key can be replaced with a marker.
That never loses a run, only that value.

The [reference](docs/REFERENCE.md#what-is-scrubbed) has the detail, and **Redaction** in the
dashboard is where you add shapes of your own. Those rules are applied when a run reaches the
companion or the hub. The hooks, wrappers and SDKs scrub with the built-in rules before that.

**How long it is kept.** On your computer, runs older than 14 days are deleted, and when the
database passes 500 MB the oldest runs are removed first. Both limits are flags you can change.
They apply to runs. Inbox rows, the notes on them and the security log are kept. A deleted run is
overwritten in the database file. A copy of its text can remain in the write-ahead file beside it
(`state.db-wal`) until the next checkpoint, which FailureMode runs after each clean-up that
removed runs. A hub keeps runs for 90 days by default and has no size limit unless you set one.

**On a team hub.** `GET /healthz` answers without a key, and tells a caller without a valid key
only that the hub is up and that it is a hub. Every other field is blank. A caller with a valid
key also gets the version, whether sync is on, the critic provider's name, queue figures and the
hub's own problem list without the technical detail. An operator key does not receive scrub
counts or categories, and pressing **This Was Expected** with one saves a note and quiets
nothing. A key limited to one department gets that department's figures from `/metrics` and is
refused `/v1/storage/stats`, which covers every department. The hub stores each sender's login
name and host name with the run. [SECURITY.md](SECURITY.md) lists what a hub stores and exposes.

**What leaves your computer:** nothing, by default. These are the only exceptions, and each one is
something you switch on:

- A hub, if you start the companion with `--sync-to` or put a hub address in the settings file. It
  receives each run whole, after scrubbing: every tool call with its inputs and outputs, the final
  answer, both reports, and your login name and host name.
- A model-backed critic, if you turn on **Second review** in the dashboard or pass
  `--critic anthropic`, `--critic gemini` or `--critic openai`. It receives the scrubbed run.
- [Slack](https://slack.com), a webhook or [Linear](https://linear.app), if you configure them. They
  receive the scrubbed report for a run and, when a person sends a run to Engineering, the
  scrubbed note that went with it.
- `failuremode update --check` asks GitHub whether a newer release exists. It runs only when you
  type it. The installer downloads from GitHub too, when you run it.

FailureMode has no analytics and no telemetry. The proxy forwards your model requests to the same
provider they were already going to, with your own key.

**To stop recording for a while,** run `failuremode pause`. **To delete everything,** run
`failuremode remove --dry-run` to see the plan, then `failuremode remove --delete-data`. It stops
the background service, takes the hooks out of `~/.claude/settings.json` after saving a backup,
deletes `~/.config/failuremode` and `~/.failuremode`, and lists what is left for you to do.
[Pause, stop or remove](docs/guides/pause-stop-remove.md) has each step.

[SECURITY.md](SECURITY.md) has the threat model and how to report a vulnerability.

## Troubleshooting

**`failuremode: command not found`.** The installer puts the program in `~/.local/bin`, and
`cargo install` puts it in `~/.cargo/bin`. Add that folder to your `PATH` and open a new terminal.
The installer prints the exact line to add. Until then, type the full path, such as
`~/.local/bin/failuremode`.

**The installer says there is no release, or no build for this system.** Nothing was installed.
Build it from source, as described under [Install it](#1-install-it).

**macOS says the program cannot be opened.** That happens when the archive was downloaded in a
browser. Run `xattr -d com.apple.quarantine` on the `failuremode` file, or use the one-line
installer, which does not have this problem.

**The dashboard says "Dashboard not built".** This only happens with a build from source, when the
program was compiled before the dashboard was built. Run `(cd web && npm ci && npm run build)`,
then run the `cargo install` line again.

**Claude Code sessions do not appear.** Restart Claude Code after `failuremode connect claude`.
Run `failuremode status`: it says whether the companion is running, whether recording is paused,
and whether Claude Code is connected. A run is sent when Claude Code finishes responding, so work
that is still going has no card yet, and a reply that used no tools never gets one. The hooks call
the program by its full path, so if you move it or install it somewhere else, run
`failuremode connect claude` again.

**Every Claude Code session appears twice.** Claude Code is connected by the plugin and by hooks
in your settings file at the same time. Run `failuremode disconnect claude` to keep only the
plugin.

**"Something is already listening" when you start the companion.** Port 4318 is taken. If
FailureMode is already running, for example as the background service, you do not need to start it
again: `failuremode status` tells you. Otherwise start it on another port with
`failuremode local --port 4400`, and tell the hooks where it is with
`failuremode connect claude --server http://127.0.0.1:4400`.

**The demo cannot reach the companion.** The first lines it prints include
`Local Companion: http://...`. That address must be the one your companion is listening on. Pass it
with `--local-url`.

**A run was flagged and nothing was wrong.** Press **This Was Expected** on the card. If it keeps
happening, [open an issue](https://github.com/im-trustworthy/failure-mode/issues) with the failure
code from Run details.

### FailureMode itself has a problem

FailureMode is built to tell you when it cannot do its own job. There are four places to look.

**A notice on every page.** When something is failing, the top of the dashboard says "FailureMode
has a problem", names it, and has a **See system status** button. A second notice says when
recording is paused, with a **Resume** button.

**Settings → System status.** The full list: what is failing, how many times, since when, the last
error, and what to do. It covers alerts that are not arriving, Linear tickets that were not
created, runs that are not reaching the hub, runs that could not be checked or saved, and the
database. A problem clears by itself the next time the same thing works. The list starts empty
when FailureMode restarts. It also lists runs that were shortened because they were too large,
for a day, and runs that were lost before they could be recorded, for a week.

![A notice across the top says FailureMode has a problem, and System status in Settings lists the failing Slack alerts with the count, the last error (HTTP 404) and what to do.](docs/guides/images/system-status-problem.png)

**Send Test Alert.** In Settings, under Slack. It sends a short test message to every saved alert
channel and shows what each one answered. Press it after you set up or change a webhook.

**Runs that could not be delivered.** If FailureMode is not running when your agent finishes, the
run is not thrown away. Claude Code's hooks, the wrappers and the proxy keep it in
`~/.failuremode/undelivered`, already scrubbed. FailureMode records it when it next starts, or it
is sent again when a later run gets through.
`failuremode status` shows how many are waiting, since when, and the last error. A run is given up
on, and counted, only when the server refuses it as invalid, when it is still larger than 8 MB
after shortening, or when the backlog passes 200 runs, 50 MB or 7 days. A lost run is also listed
under Settings → System status.

**Runs that are too large.** A run may be up to 8 MB of text. When one is larger, its largest tool
results are replaced by a note such as "Result too large to keep: 3.5 MB of text", largest first,
until it fits. The run is still recorded and checked on what is left, and its card says it was
shortened. If the checks find nothing but a result from an outside tool was left out, the run is
marked **Needs review**, not Verified, because that text was never read. A run where only the
agent's own file and shell results were left out keeps its verdict.

**`failuremode doctor`** checks every part and ends with one line.

| Last line | What it means |
| --- | --- |
| `Overall status: HEALTHY` | No warnings and no failures |
| `Overall status: NEEDS ATTENTION: 1 check needs a look (capture). See the lines marked [WARN].` | FailureMode works, and something needs a look |
| `Overall status: ISSUES DETECTED: ...` | A check failed. The command exits with an error code only in this case |
| `Overall status: NOT RUNNING: nothing answers at http://127.0.0.1:4318. To start it, run ...` | FailureMode is not running. The same two sentences are the first lines of the output |

Each line above it is one check, marked `[PASS]`, `[INFO]`, `[WARN]` or `[FAIL]`.

| Check | What a warning or failure means |
| --- | --- |
| `daemon_liveness` | FailureMode is not running at that address. The line names the command that starts it: `failuremode local` (with `--port` when the address is not the default one), or `failuremode start` when the background service is installed |
| `system_problems` | The running program reports a problem of its own, or its list of problems could not be read. The line lists each one with its next step, the same as System status |
| `redaction_self_test` | The scrubber did not remove a made-up secret. Do not rely on this copy. Install it again, and report it if the check still fails |
| `data_permissions` | Another account on this computer can read FailureMode's folder or database. The line names an example file and the `chmod` command that fixes it. FailureMode also fixes it each time it opens the database, so restarting it is enough |
| `sqlite_and_audit_chain` | The database does not exist yet, cannot be read, is over its size limit, or an entry in the audit log was edited or removed from the middle. It does not notice the newest entries being deleted, a change by someone who recomputes the hashes, or an edit to a run |
| `claude_hooks` | `[WARN]` means Claude Code is connected twice, by the plugin and by hooks. `[INFO]` means it is not connected, which is fine if you use another agent |
| `capture` | Recording is paused. The line says until when and how many runs were not recorded. `failuremode resume` turns it back on |
| `hook_delivery` | Runs are waiting to be sent, or some were given up on. The line says how many and why |
| `config_and_hub_sync` | The settings file is not valid, the team hub does not answer, or the hub refuses this computer's sync key. Runs wait and are sent later. When the key is refused the line says so: "The hub turned down this computer's sync key (HTTP 401), so its runs will not reach the hub." It tests the key only for a hub named in the settings file. A hub given with `--sync-to` is not tested here, and a refusal shows under `system_problems` |

`failuremode doctor --json` gives the same result for scripts, with `overall`, `warnings` and
`failures`.

## More

- [docs/guides](docs/guides/README.md): a setup guide for each seat (just me, team member,
  engineer, admin) and for each agent, each with a section you can hand to your coding agent.
- [Pause, stop or remove](docs/guides/pause-stop-remove.md): see what it is doing, pause it, stop
  it, disconnect it, or take it off your computer.
- [docs/REFERENCE.md](docs/REFERENCE.md): every command, what is scrubbed, what is detected, alerts
  and hub sync.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): how it is built and why.
- [docs/ACCESS.md](docs/ACCESS.md): dashboard views and API-key scopes.
- [ROADMAP.md](ROADMAP.md): what is shipped, and what has to happen before 1.0.
- [CONTRIBUTING.md](CONTRIBUTING.md): how to build, test and send a pull request.
- [SECURITY.md](SECURITY.md): the threat model, and how to report a vulnerability.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
