# Join your team

For someone whose team already runs FailureMode. You use agents to get your work done, and someone
else looks after the hub.

**When you finish:** your agents are checked on your own computer, and each run goes to your
team's hub after scrubbing. When an answer looks wrong, one button sends it to the people who can
fix it.

**Time:** about ten minutes.

**In a hurry?** Skip to [Hand this to your agent](#hand-this-to-your-agent).

## What to ask your admin for

Three things. Your admin has them, and the [Admin](admin.md) guide tells them to send you exactly
this list.

| What | Looks like | Notes |
| --- | --- | --- |
| The hub address | `https://failuremode.internal:8443` | Where your team's hub lives |
| Your department | `sales` | One short word. It decides who can see your runs |
| The sync key | a long random string | Treat it like a password. Do not paste it into a chat |

## 1. Install FailureMode

If `failuremode --version` already prints a version, skip this step. Otherwise:

```bash
curl -fsSL https://github.com/im-trustworthy/failure-mode/releases/latest/download/install.sh | sh
```

The installer downloads the latest published release for your computer, checks it against the
published SHA-256 checksum, and puts one program at `~/.local/bin/failuremode`. It never uses
`sudo` and never edits your shell profile. You can [read it first](../../scripts/install.sh).

At the end it may ask whether to start FailureMode in that window now. Press Enter for no: step 3
starts it in the background with your team's settings.

If it says `~/.local/bin` is not on your PATH, add the line it prints to your shell's startup file
and open a new terminal. If it says there is no release or no build for your computer, nothing was
installed. [Just me](solo.md#1-install-it) explains each message.

**Or build it from source.** You need [Rust](https://rustup.rs) 1.94 or newer,
[Node.js](https://nodejs.org) 20 or newer and [git](https://git-scm.com).

```bash
git clone https://github.com/im-trustworthy/failure-mode.git
cd failure-mode
(cd web && npm ci && npm run build)
cargo install --path crates/fm-server --locked
```

## 2. Tell it about your team

Create the settings file and make it readable only by you:

```bash
mkdir -p ~/.config/failuremode
touch ~/.config/failuremode/config.toml
chmod 600 ~/.config/failuremode/config.toml
```

Open `~/.config/failuremode/config.toml` in an editor and put your three values in it:

```toml
hub_url = "https://failuremode.internal:8443"
department_id = "sales"
enroll_token = "paste-the-sync-key-here"
```

## 3. Start it in the background

```bash
failuremode uninstall
failuremode install
```

The first line stops an earlier background copy so the new settings are picked up. It does nothing
if there was none. If `failuremode local` is running in a terminal, stop it first with Ctrl+C.

## 4. Check it

```bash
failuremode doctor
```

Look for `[PASS]` next to `config_and_hub_sync`, with the words "Hub configured and reachable". A
`[WARN]` there means the address is wrong or you are off the company network. Your runs wait on
your computer and are sent when the hub can be reached again.

The last line sums it up: `Overall status: HEALTHY`, or `NEEDS ATTENTION` or `ISSUES DETECTED`
with the names of the checks to look at.

## 5. Connect your agent

```bash
failuremode open
```

This opens your own dashboard, [http://127.0.0.1:4318](http://127.0.0.1:4318), in your browser.
The checklist lists the agents FailureMode knows and shows the command for each. For Claude Code:

```bash
failuremode connect claude
```

Then restart Claude Code. The other agents are in the
[agent guides](README.md#then-connect-your-agent).

If you use the [Claude Code plugin](claude-code.md#the-claude-code-plugin) instead of that command,
set its **Department** option to your department. Use the plugin or the command, never both.

## Using it day to day

Run `failuremode open`, or open [http://127.0.0.1:4318](http://127.0.0.1:4318), and stay on
**Operator**. Each finished run is a card in plain language: what happened, the impact on your
output, and what to do next.

**Your page and the hub's page.** `failuremode open` always opens your own computer's page. To see
the team's hub, run `failuremode open --hub`, or press **Open team hub** at the bottom of the
sidebar on your own page. The hub opens in a new tab, and your own page stays in the tab it was
in. The hub has no link back to your computer, because it cannot know your computer's address. To
come back, switch to the other tab or run `failuremode open`. If no hub is set up, or the hub does
not answer, for example because you are off the company network, `failuremode open --hub` says so
and opens nothing.

- **Send to Engineering** saves the run with your note and puts it in the Engineering Inbox on the
  hub at the next sync, a few seconds later. Write what you expected. "Expected about 900 leads,
  got 10" is the most useful kind of note. [What happens next](#what-happens-when-you-send-to-engineering)
  is below.
- **Report a problem** is the same button on a run marked Verified. Use it when the answer was
  wrong and FailureMode did not notice.
- **Copy prompt for my agent**, on a Silent failure card, copies a message that tells your agent what was flagged. The agent
  checks the flag first, then redoes what it missed. If the flag is wrong, it changes nothing and
  says why.
- **Confirm Failure** and **This Was Expected** tell FailureMode whether the flag was right. On
  your own page, This Was Expected also quiets that type of failure on that agent and tool on
  your computer from then on, not only on this run, so press it only when the failure really is
  normal. On the hub's page, with an Operator key, it saves your note and the card tells you that
  the pattern can still be flagged. Quieting it for the department takes an engineer.

## What happens when you send to Engineering

The first note on a run alerts Engineering. The page tells you, right where you pressed the
button, what was saved and whether anyone was told.

| The message starts with | What it means |
| --- | --- |
| "Saved here. It will reach the hub Inbox on the next sync. This computer has no alert channel of its own, so nobody has been notified yet." | The usual case. Your note is saved and on its way. The hub alerts Engineering when it arrives |
| "Sent. Engineering was notified in Slack." | Your own computer has an alert channel, and the alert arrived |
| "Saved to the Inbox, but the Slack alert failed (HTTP 404). Tell Engineering directly, and tell an admin so they can fix the webhook." | The note is saved. The alert did not arrive, so tell someone yourself |
| "Note added to the Inbox. An alert goes out only for the first note on a run, so no new alert was sent." | You sent a second note on the same run |

If you press the button on the hub's own page, you are told the result directly. That includes
"Saved to the Inbox. No alert channel is set up, so nobody was notified. Tell Engineering directly, and tell an admin so they can set one up."

![A run card on the hub right after Send to Engineering was pressed, with the note and, under it, the message that Engineering was notified in Slack.](images/send-to-engineering-result.png)

On the hub, the alert goes to Engineering's Slack channel, to the team's webhook if there is one,
and to Linear if your admin switched on automatic tickets. Your computer cannot see whether the
hub's alert arrived. The engineer sees that on the row in the hub's Inbox. If it is urgent, say so
in person as well.

## What your team sees

The hub receives each run whole, after scrubbing: every tool call with its inputs and outputs, the
final answer, both reports, and your login name and your computer's host name. To send a different
name, set `FAILUREMODE_USER` and `FAILUREMODE_HOST_ID` in the environment your agent starts from.

Recognised secrets are replaced with markers such as `[REDACTED:API_KEY]` on your computer, before
anything is sent, and the hub scrubs again when the run arrives. This is pattern matching, not a
guarantee. In an independent test on synthetic data it removed 355 of 428 planted fake secrets
(83%), and 254 of 267 (95%) of the kinds listed as covered.

- **Scrubbed:** private key blocks with their BEGIN and END lines, JWTs, Bearer and Basic headers,
  most vendor keys and tokens with a known prefix, passwords in URLs and connection strings,
  values under a field or configuration line named like `password`, English seed phrases
  separated by spaces, labelled wallet private keys, email addresses, card numbers, US Social
  Security numbers and common US phone formats.
- **Not scrubbed:** a password or an unprefixed token typed in chat text or on a command line
  such as `docker login`, a vendor key under a neutral field name such as `value`, secrets in
  tables and CSV columns, a secret wrapped across lines or split in two, a seed phrase written
  with commas or in a grid, a key with no label, passports, driving licences, identity numbers
  from outside the US, postal addresses, dates of birth, phone numbers in dotted or non-US
  formats, and anything in a format the scrubber does not know.
- **Kept on purpose:** an email address or phone number used as your user id, public wallet
  addresses, transaction hashes (mostly), and the Claude Code session id.

[The reference](../REFERENCE.md#what-is-scrubbed) has the full list. A secret the scrubber does not
recognise is stored, sent to the hub and included in alerts as written. If your work involves one,
pause recording first with `failuremode pause`.

People with an Operator key for your department see the plain-language card. People with an
Engineering key also see the tool calls. [Dashboard workspaces and access](../ACCESS.md) has the
full list.

## If FailureMode itself has a problem

- **A notice at the top of every page** that starts "FailureMode has a problem", for example
  "Runs are not reaching the hub". Press **See system status** to read what is wrong and what to
  do.
- **Runs wait, they are not lost.** While the hub cannot be reached, your runs wait on your
  computer and are sent when it is back. While FailureMode is not running at all, the runs your
  agent could not hand over are kept too, and `failuremode status` counts them on the
  **Undelivered** line.
- **`failuremode doctor`** ends with `HEALTHY`, `NEEDS ATTENTION` or `ISSUES DETECTED`.

The README has [what each of these means](../../README.md#failuremode-itself-has-a-problem).

## Hand this to your agent

Before you paste this, have the hub address and your department ready. Keep the sync key out of
the chat. The agent will tell you where to put it.

```text
Please connect this computer to my team's FailureMode hub. FailureMode watches the tool calls an
agent makes and tells me when an answer hides a failed or cut-off tool call.

First ask me for two things and wait for my answer: the hub address and my department name.
Never ask me for the sync key and never read it back to me. I will type it into the file myself.

Then do these steps in order, telling me what you are doing as you go.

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
2. Create ~/.config/failuremode/config.toml with permissions 600 and these three lines, using my
   answers for the first two and leaving the third exactly as written:
     hub_url = "<the hub address>"
     department_id = "<my department>"
     enroll_token = "PASTE-SYNC-KEY-HERE"
   If the file already exists, show me its hub_url and department_id lines only, and ask before
   changing it.
3. Tell me to open that file in my editor, replace PASTE-SYNC-KEY-HERE with the sync key from my
   admin, and save. Wait until I say it is done. Do not open or print the file after that.
4. If `failuremode local` is running in a terminal, ask me to stop it. Then run
   `failuremode uninstall` followed by `failuremode install`, and wait a few seconds.
5. Run `failuremode doctor` and show me the output. The config_and_hub_sync line should say [PASS].
   If it says [WARN], tell me the hub could not be reached and ask whether I am on the company
   network or VPN.
6. Connect yourself. Run `failuremode status` and read the "Claude Code" line. If it says
   connected, skip this step. If it says connected twice, show me the line and ask before you
   run the command it names. Otherwise, if you are Claude Code, tell me you are about to add
   three hooks to ~/.claude/settings.json (a backup is saved next to it), wait for my yes, then
   run `failuremode connect claude`. If you are a different agent, follow the guide for your
   kind of agent at
   https://github.com/im-trustworthy/failure-mode/blob/main/docs/guides/README.md and ask me
   before you edit any settings file.

Rules:
- Do not change my default model address or any API key.
- If a step fails twice, stop and show me the error.

When you are done, tell me the page to open (http://127.0.0.1:4318, or run `failuremode open`;
`failuremode open --hub` opens the team's hub) and whether I need to restart you for the hooks to
load. Also tell me that `failuremode status` shows what it is doing, and
`failuremode pause` stops recording for a while.
```

## Pause, stop or leave

- **Pause.** `failuremode pause --for 30m` stops recording for a while. Nothing is deleted, and
  nothing recorded during the pause reaches the hub. `failuremode resume` turns it back on.
- **Stop.** `failuremode stop` turns the background program off, and `failuremode start` turns it
  on again.
- **Leave the team.** Delete the three lines from `~/.config/failuremode/config.toml`, then run
  `failuremode uninstall` followed by `failuremode install`. FailureMode goes back to running
  privately on your computer.
- **Remove it completely.** Run `failuremode remove --dry-run` to see the plan, then
  `failuremode remove`. It also deletes the settings file that holds your sync key.

[Pause, stop or remove](pause-stop-remove.md) walks through each one.
