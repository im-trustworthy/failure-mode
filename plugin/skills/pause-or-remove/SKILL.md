---
name: pause-or-remove
description: Check, open, pause, resume, stop, start, disconnect or remove FailureMode. Use when the person asks whether FailureMode is running or recording, asks to open FailureMode or its dashboard, wants it to stop watching for a while, wants to turn it back on, wants to disconnect it from Claude Code, or wants to uninstall or remove it from this computer.
---

# Check, pause or remove FailureMode

Pick the smallest step that does what the person asked. Pausing is not removing. If it is unclear
which one they want, ask.

| The person wants | Command |
| --- | --- |
| To know what is happening | `failuremode status` |
| To see the dashboard | The `open_dashboard` tool, or `failuremode open` |
| A break from recording | `failuremode pause`, or `failuremode pause --for 30m` (also `2h`, `1d`) |
| Recording back on | `failuremode resume` |
| The background program off | `failuremode stop` |
| The background program on again | `failuremode start` |
| Claude Code's settings-file hooks removed | `failuremode disconnect claude` |
| A wrapped tool server put back as it was | `failuremode disconnect mcp --config <file>` |
| FailureMode off this computer | `failuremode remove`, after a dry run |

## Rules

- Start with `failuremode status` and show the output, so you and the person both know the
  starting point. Opening the dashboard needs no status first.
- Ask before you stop, disconnect or remove anything. Pausing and resuming need no extra yes when
  the person asked for exactly that.
- Never delete stored data unless the person asks for it in their own words.
- Never stop a process yourself. If a copy of FailureMode is running in a terminal, ask the
  person to press Ctrl-C there.
- If a command fails twice, stop and show the error.
- Afterwards, run `failuremode status` again and say in one sentence what is now true.

## Open the dashboard

Call the `open_dashboard` tool of the FailureMode tool server. It opens this computer's dashboard
in the person's browser. Give `target` as `inbox`, an issue ID such as `FM-83BD57B5` or a run ID
to open that page. If the tool is not there, run `failuremode open` in a shell instead: it does
the same. Either way it only opens a page and changes nothing, so it needs no yes. Pass on what
it says, and always give the person the address:

- If it says FailureMode is not running, show that sentence. It names the command that starts
  FailureMode. Ask before you run it.
- In a remote session, or with no browser to open, it gives the address instead. Give the person
  that address.
- The browser opens on the computer the tool server runs on. If the answer says `opened` is
  false, do not say a page was opened.
- `hub` set to true, or `failuremode open --hub`, opens the team hub this computer sends its runs
  to, when there is one.

## Pause and resume

`failuremode pause` stops recording until `failuremode resume`. With `--for`, recording comes back
by itself after that time: `failuremode pause --for 30m`, `--for 2h` or `--for 1d`. Nothing is
deleted, and agents keep working. Tell the person that runs made while paused are counted but not
recorded, and cannot be recovered later. Pausing applies to this computer only. The dashboard has
the same switch under Settings, in the Recording section.

## Stop and start

`failuremode stop` turns the background program off. `failuremode start` turns it on again. While
it is off, the page at http://127.0.0.1:4318 does not open. Claude Code keeps working as normal,
and its runs are kept on this computer and sent when the program is back. To record nothing at
all, pause instead.

Both commands work on the background service that `failuremode install` set up. If there is no
service, they say so. A copy started by hand with `failuremode local` is stopped with Ctrl-C in
its terminal.

## Disconnect

- `failuremode disconnect claude` removes the FailureMode hooks from `~/.claude/settings.json`.
  It does not touch this plugin. Use it when the person ran `failuremode connect claude` in the
  past and also has this plugin, because both copies record and every run shows up twice.
- `failuremode disconnect mcp --config <file>` undoes `failuremode connect mcp`. It takes the
  FailureMode wrapper off a tool server in that settings file, so that server's calls are no
  longer recorded. Every server that FailureMode wrapped in the file is put back. Add
  `--server-name <name>` to put back only one. It does not touch this plugin.
- To stop this plugin from recording, the person disables or uninstalls the plugin:
  `claude plugin disable failuremode` or `claude plugin uninstall failuremode`. Ask before running
  either, and tell them to restart Claude Code afterwards.

## Remove

Always do a dry run first and show the plan before anything is removed.

1. Run `failuremode remove --dry-run`. It changes nothing. It prints a checklist of what would be
   removed and the leftovers it will not remove for you.
2. Show the person that output in full. Ask whether they want to keep their stored runs. Keeping
   them is the default.
3. After a clear yes, run `failuremode remove --yes`. Without `--yes` the command asks its own
   questions and needs a terminal to ask in. Add `--delete-data` only when the person said they
   want the stored runs deleted. Say plainly that deleted data cannot be brought back. The data is
   not deleted while a copy of FailureMode is still running. If the output says so, ask the
   person to stop that copy, then run the command again.
4. Go through the leftovers the command printed, one at a time, and ask before each. One of them
   is this plugin: `claude plugin uninstall failuremode`. Until the plugin is uninstalled, Claude
   Code says at the start of each session that the program is missing and nothing is being
   recorded.
5. Tell the person to restart Claude Code.

## If the program is already gone

If `failuremode` is not found, there is nothing to pause or stop. The plugin's hooks do nothing
without the program. Offer `claude plugin uninstall failuremode` to remove the plugin too, or the
`setup` skill to install the program again.
