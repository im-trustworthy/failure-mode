# Just me

For one person using agents on their own computer. No team, no accounts, no API keys.

**When you finish:** FailureMode runs quietly in the background, your agent reports to it, and a
page on your own computer tells you which of your agent's answers you can trust.

**Time:** about ten minutes.

**In a hurry?** Skip to [Hand this to your agent](#hand-this-to-your-agent) and let it do the steps
below for you.

## What you need

A Mac or a Linux computer with `curl`, which nearly all of them have. Nothing else.

## 1. Install it

```bash
curl -fsSL https://github.com/im-trustworthy/failure-mode/releases/latest/download/install.sh | sh
```

The installer downloads the latest published release for your computer, checks it against the
published SHA-256 checksum, and puts one program at `~/.local/bin/failuremode`. It never uses
`sudo` and never edits your shell profile. It is a short script, and you can
[read it first](../../scripts/install.sh).

When it works, it says `Installed FailureMode` with the version and the place, then the two
commands to run next.

When you run it yourself in a terminal, it ends with one question: "Start FailureMode in this
window now and open its dashboard in your browser?" Type `y` to do step 2 below right away. Press
Enter for no. Run by a program or an agent, it asks nothing.

**If it says `~/.local/bin` is not on your PATH,** your terminal cannot find the program by its
short name yet. The installer prints the one line to add to your shell's startup file. For zsh,
the default on a Mac, add this to `~/.zshrc` and open a new terminal:

```bash
export PATH="$HOME/.local/bin:$PATH"
```

Until then, type the full path: `~/.local/bin/failuremode`.

**If there is no release for your computer,** nothing is installed and you are told why.

| You see | What it means |
| --- | --- |
| `curl: (22) The requested URL returned error: 404`, or `No published FailureMode release was found` | The release could not be found at that address |
| `There is no ready-made FailureMode build for this system` | Releases cover macOS and Linux, on Intel/AMD and Arm processors |
| `The downloaded program does not start on this computer` | The Linux builds are made on Ubuntu 24.04. Older systems, such as Ubuntu 22.04 or Debian 12, and Alpine may not run them |

In each case, build it from source instead.

**On a Mac.** The release is not notarized by Apple yet. Installed with the command above, it
runs. If you download the archive in a browser and unpack it in Finder instead, macOS blocks the
program until you run `xattr -d com.apple.quarantine` on the `failuremode` file.

### Or build it from source

You need [Rust](https://rustup.rs) 1.94 or newer, [Node.js](https://nodejs.org) 20 or newer, and
[git](https://git-scm.com).

```bash
git clone https://github.com/im-trustworthy/failure-mode.git
cd failure-mode
(cd web && npm ci && npm run build)
cargo install --path crates/fm-server --locked
```

This puts the same program in `~/.cargo/bin`. The first build takes a few minutes.

## 2. Start it

```bash
failuremode local --open
```

This starts FailureMode and opens its dashboard in your browser. Without `--open`, open
[http://127.0.0.1:4318](http://127.0.0.1:4318) yourself. You should see **Private, on this
computer** in the corner and a three-step checklist. Leave this page open.

To open the dashboard again at any time, run `failuremode open`. Or bookmark the page in your
browser.

![The first-run checklist, with the list of agents and the Add sample runs button.](images/first-run-checklist.png)

## 3. Connect your agent

The checklist's second step lists the agents FailureMode knows. Pick yours and it shows the command
to run. For Claude Code it is one line, in a second terminal:

```bash
failuremode connect claude
```

Then restart Claude Code. For any other agent, the checklist and the
[agent guides](README.md#then-connect-your-agent) have the steps.

Claude Code can also be connected with a plugin, in place of that command. Use one or the other,
never both. [Use FailureMode with Claude](claude-code.md#the-claude-code-plugin) has the two
commands.

## 4. See it work

You have two ways to see a result, and you can do both.

- **Use your agent.** When it finishes a task that used a tool, a card appears on the page by
  itself. No refresh is needed.
- **Add sample runs.** The checklist's third step has a button, **Add sample runs**. It adds three
  runs from a pretend agent: one clean, one where the agent admits a tool failed, and one where it
  hides the failure and reports success. The third one is what FailureMode is for.

## 5. Keep it running

`failuremode local` stops when you close the terminal. To have it start by itself and stay on,
press Ctrl+C in that terminal, then run this once:

```bash
failuremode install
```

It says whether the companion answers in the background, and ends with
`To open the dashboard: failuremode open` when it does. If it says a FailureMode started by hand
is still running, stop that one with Ctrl+C. If you started that one with its own `--db` or
`--port`, run `failuremode install` again with the same ones, or your runs stay in the other
database.

Check it:

```bash
failuremode doctor
```

The last line should say `Overall status: HEALTHY`. An `[INFO]` line next to `claude_hooks` is not
a problem. It means Claude Code is not connected, which is right if you use a different agent.

If the last line says `NEEDS ATTENTION` or `ISSUES DETECTED`, it names the checks to look at, and
each of those lines says what to do.

## Using it day to day

Each finished run is a card with one of three labels. **Verified** means none of the checks found
a problem in what FailureMode could see. **Silent failure** means a check found a problem the
agent did not tell you about. **Needs review** means FailureMode saw a problem and could not
settle whether the agent dealt with it, or could not see enough of the run to check it. A fourth
name, **Nothing to check**, marks a clean run with no outside tool result to read: it tells you
nothing either way. At the top of the page the two are counted together as **No problems found**.
FailureMode does not catch everything, and
[the README](../../README.md#how-well-it-works-and-what-it-misses) says what it misses. On a card:

- **Copy prompt for my agent**, on a Silent failure card, copies a short message that tells your agent what was flagged.
  Paste it back to the agent. It checks the flag first, then redoes what it missed. If the flag is
  wrong, it changes nothing and says why.
- **Flag for follow-up** saves the run to your **Inbox** with a note, so you can come back to it.
  If you have set up Slack under **Settings**, the first note on a run also sends an alert there,
  and the page tells you whether it arrived.
- **Report a problem** is the same button on a run that passed. Use it when the answer was wrong
  and FailureMode did not notice.
- **This Was Expected** tells FailureMode the flag was wrong. It stops raising that type of failure
  for that agent and tool, not only for this run.

**Second review** is a switch in the side panel, and it is off until you turn it on. Turn it on,
choose your provider and paste your own API key, and a model of your choice reads the runs the
rules flagged. When it reads a flagged run and finds no hidden failure, the card moves from Silent
failure to Needs review and shows both sides, so you settle it. It never marks a run Verified.
Runs are sent to your provider after scrubbing, and your provider bills you for each one.

![The side panel with the Second review form open: provider, API key and what it reads.](images/second-review-form.png)

The **Inbox** collects every problem once, however many times it happens. If the same failure shows
up on more than one of your agents, the Inbox puts them in one group.

![The Inbox on a personal setup: a group of three agents with the same failure, and an open issue with a note.](images/engineering-inbox.png)

A few things that save time:

- **Search.** Press Cmd+K on a Mac, or Ctrl+K, to jump to a run, an issue or a page.
- **Links.** Open a run or an Inbox issue and press **Copy link**. The link opens that same run or
  issue again.
- **From the terminal.** `failuremode open inbox` opens the Inbox. `failuremode open FM-83BD57B5`
  opens that issue, and `failuremode open` followed by a run ID opens that run.
- **Trend.** The Run health page has a small chart, **Flagged runs, last 14 days**, in total and
  for each agent.

## If FailureMode itself has a problem

FailureMode tells you when it cannot do its own job.

- **A notice at the top of every page** that starts "FailureMode has a problem". Press **See
  system status** to read what is wrong and what to do. The same list is under **Settings →
  System status**.
- **`failuremode status`** shows runs that could not be handed over, on the **Undelivered** line.
  Your agent keeps working when FailureMode is not running. Its runs are kept on your computer,
  already scrubbed, and sent when FailureMode is back.
- **`failuremode doctor`** ends with `HEALTHY`, `NEEDS ATTENTION` or `ISSUES DETECTED`.

The README has [what each of these means](../../README.md#failuremode-itself-has-a-problem).

## Hand this to your agent

Copy everything in the box and paste it into your coding agent.

```text
Please set up FailureMode on this computer for me. FailureMode is an open-source program that
watches the tool calls an agent makes and tells me when an answer hides a failed or cut-off tool
call. It runs locally and needs no account.

Do these steps in order, and tell me what you are doing as you go.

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
2. Run `failuremode install` so it runs in the background, then wait a few seconds.
3. Run `failuremode doctor`. The lines daemon_liveness, redaction_self_test and
   sqlite_and_audit_chain must say [PASS]. If one does not, show me the line and stop.
4. Connect yourself. Run `failuremode status` and read the "Claude Code" line. If it says
   connected, skip this step. If it says connected twice, show me the line and ask before you
   run the command it names. Otherwise, if you are Claude Code, tell me you are about to add
   three hooks to ~/.claude/settings.json (a backup is saved next to it), wait for my yes, then
   run `failuremode connect claude`. If you are a different agent, follow the guide for your
   kind of agent at
   https://github.com/im-trustworthy/failure-mode/blob/main/docs/guides/README.md and ask me
   before you edit any settings file.
5. Run `failuremode doctor` again and show me the full output. The last line should say
   "Overall status: HEALTHY". If it says NEEDS ATTENTION or ISSUES DETECTED, tell me which
   lines are marked [WARN] or [FAIL] and what they say to do.

Rules:
- Do not change my default model address or any API key.
- Do not turn on a hub, Slack, Linear or a model-backed critic. I want everything to stay on this
  computer.
- If a step fails twice, stop and show me the error instead of trying something else.

When you are done, tell me: how you installed it and where the program is, the page to open
(http://127.0.0.1:4318, or run `failuremode open`), whether I need to restart you for the hooks
to load, and that I can press
"Add sample runs" on that page to see a caught failure. Also tell me that `failuremode status`
shows what it is doing, and `failuremode pause` stops recording for a while.
```

## Pause, stop or remove it

```bash
failuremode status
```

That shows what FailureMode is doing right now. From there:

- `failuremode pause --for 30m` stops recording for a while. Nothing is deleted.
- `failuremode stop` turns the background program off, and `failuremode start` turns it on again.
- `failuremode remove --dry-run` lists what removing it would take off your computer, and changes
  nothing. `failuremode remove` then does it, and keeps your data unless you ask otherwise.

[Pause, stop or remove](pause-stop-remove.md) walks through each one.

## Later

- Working with other people? [Join your team](team-member.md) keeps everything above and adds
  sharing with a hub.
- Want a coding agent to pick up problems and fix them? See [Engineer](engineer.md).
