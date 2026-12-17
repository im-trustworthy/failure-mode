# Pause, stop or remove

For anyone who has FailureMode on their computer and wants it quiet for a while, switched off, or
gone.

**When you finish:** you know what FailureMode is doing right now, and you can pause it, stop it,
disconnect it from Claude Code, or take it off your computer without leaving pieces behind.

**Time:** a minute for each step. Removing it completely takes about five.

**In a hurry?** Skip to [Hand this to your agent](#hand-this-to-your-agent).

Pick the smallest step that does what you want. Pausing is not removing.

| You want | Run |
| --- | --- |
| To see what it is doing | `failuremode status` |
| A break from recording | `failuremode pause --for 30m` |
| Recording back on | `failuremode resume` |
| The background program off | `failuremode stop` |
| The background program on again | `failuremode start` |
| Claude Code no longer watched | `failuremode disconnect claude` |
| FailureMode off this computer | `failuremode remove --dry-run`, then `failuremode remove` |

## 1. See what it is doing

```bash
failuremode status
```

One screen, and it changes nothing:

```text
FailureMode status

  Companion     running at http://127.0.0.1:4318 (version 0.1.0)
  Capture       on
  Service       not installed
  Claude Code   connected (3 hooks in ~/.claude/settings.json)
  Team hub      not set up
  Data          ~/.failuremode (426 KB)
  Undelivered   none (last run delivered 2026-12-13 21:44)

Next:
  failuremode pause --for 1h   stop recording for a while
  failuremode doctor           check every part more closely

To open the dashboard: failuremode open
```

| Line | What it tells you |
| --- | --- |
| Companion | Whether the program is running, and the page to open. When it is running, the last line names `failuremode open`, which opens that page in your browser |
| Problem | Shown only when the running program says it is failing at something, such as an alert that does not arrive. It comes with the next step |
| Capture | `on`, or paused and until when |
| Service | `installed and running` or `installed but stopped` after `failuremode install`. `not installed` means it runs only while a terminal with `failuremode local` is open |
| Claude Code | Connected by hooks, connected by the plugin, not connected, or connected twice |
| Team hub | The hub your runs are shared with, or `not set up` |
| Data | Where your runs are kept, and how much space they take |
| Undelivered | Runs that could not be handed to FailureMode yet. They are kept and sent again |

The lines under **Next** are the commands that make sense from where you are.

## 2. Pause for a while

Pausing stops FailureMode from recording new runs. Everything else stays as it is.

```bash
failuremode pause --for 30m
```

```text
Capture is paused until 2026-12-13 22:12 (30 minutes from now).
Nothing new is recorded while it is paused. Nothing was deleted, and the dashboard and everything else keep running.
To start recording again: failuremode resume
```

Use `30m`, `2h` or `1d`. Recording comes back by itself when the time is up. Without `--for`, it
stays paused until you resume it. Add `--reason "client demo"` to leave yourself a note that
`failuremode status` shows.

To turn recording back on:

```bash
failuremode resume
```

```text
Capture is on again. FailureMode records new agent runs from now.
It had been paused since 2026-12-13 21:44. 1 run arrived while it was paused and was not recorded.
```

**In the dashboard.** Open **Settings** and find **Recording**. It has three buttons: **Pause for
30 minutes**, **Pause for 2 hours** and **Until I resume**. While recording is paused, every page
shows a notice with a **Resume** button, so you cannot forget it is off. The buttons are on the
page of your own computer. A team's hub has no pause.

![Settings while recording is paused: a notice across the top with a Resume button, and the Recording section saying it is paused until 22:45 and that 1 run was not recorded.](images/recording-paused.png)

**What pause does:**

- New runs from every agent on this computer are not recorded: Claude Code, the proxy, the
  wrappers and the SDKs.
- FailureMode counts the runs that arrived while it was paused, and tells you the number when you
  resume.

**What pause does not do:**

- It does not stop your agents. They work exactly as before.
- It does not stop the program or close the dashboard.
- It does not delete anything. Runs recorded before the pause are still there.
- It does not save the runs made during the pause for later. They are not recorded, and they
  cannot be brought back.

## 3. Stop it

**If FailureMode runs in the background** (you ran `failuremode install`):

```bash
failuremode stop
```

The background service stays installed but no longer runs, and it stays stopped after you log in
again. Nothing is deleted. To bring it back:

```bash
failuremode start
```

Both commands check that it really stopped or started, and say so. When `start` finds it running,
it ends with `To open the dashboard: failuremode open`.

**If you started it by hand** with `failuremode local`, press Ctrl+C in that terminal. `failuremode
stop` does not touch a copy started by hand. It tells you instead:

```text
No background service is installed, so there is nothing for this command to stop.
Something still answers at http://127.0.0.1:4318. A companion started by hand in a terminal is stopped with Ctrl-C in that terminal.
```

While FailureMode is stopped, your agents keep working and the page at
[http://127.0.0.1:4318](http://127.0.0.1:4318) does not open. `failuremode open` then opens
nothing, says FailureMode is not running, and names the command that starts it. Runs that Claude
Code, the wrappers and the proxy could not hand over are kept in `~/.failuremode/undelivered`, already scrubbed, and
sent when FailureMode is running again. `failuremode status` shows how many are waiting.

`failuremode uninstall` goes one step further than `stop`: it takes the background service out,
and leaves your hooks, settings and data where they are.

## 4. Disconnect it from Claude Code

Claude Code is connected in one of two ways. `failuremode status` says which.

**Hooks in your settings file** (you ran `failuremode connect claude`):

```bash
failuremode disconnect claude
```

It takes the three FailureMode hooks out of `~/.claude/settings.json`, saves a backup next to the
file first, and leaves your other hooks and settings alone. Restart Claude Code afterwards. Sessions
that are already open keep the old hooks until you do.

**The Claude Code plugin:**

```bash
claude plugin disable failuremode
```

That turns the plugin off and keeps it installed. `claude plugin uninstall failuremode` removes it.
Restart Claude Code after either one.

If you wrapped a tool server with `failuremode connect mcp`, put it back with
`failuremode disconnect mcp --config <file>`, using the same settings file you gave to `connect`.

## 5. Remove it completely

Always look before you remove. The dry run changes nothing:

```bash
failuremode remove --dry-run
```

```text
Dry run: nothing was changed. This is what `failuremode remove` would do.

  not found     Background service   no service file at ~/Library/LaunchAgents/io.failuremode.agent.plist
  would remove  Claude Code hooks    3 hooks in ~/.claude/settings.json (a backup is written first, and your other hooks stay)
  would keep    Claude backups       2 backup copies of your Claude Code settings beside the file. To delete them: rm ~/.claude/settings.json.failuremode*.bak
  not found     Settings             no folder at ~/.config/failuremode
  would keep    Data                 ~/.failuremode (544 KB: the database, session buffers and logs). To delete it too: failuremode remove --delete-data

Afterwards these would be left for you to do:
  1. If you wrapped an MCP server with `failuremode connect mcp`, undo that before you delete the program: failuremode disconnect mcp --config <file>
  2. If you added the Claude Code plugin: claude plugin uninstall failuremode
  3. If you pointed an agent at `failuremode proxy`, unset ANTHROPIC_BASE_URL, OPENAI_BASE_URL and XAI_BASE_URL wherever you set them (for example in ~/.zshrc).
  4. Delete the program itself: rm ~/.local/bin/failuremode
```

Each line is marked `would remove`, `would keep` or `not found`. This example is from a computer
where FailureMode was started by hand. If you ran `failuremode install`, the first line says the
service would be stopped and removed. If you joined a team, the **Settings** line lists
`~/.config/failuremode`, which holds your hub address and sync key.

When the plan looks right:

```bash
failuremode remove
```

It asks **Go ahead?** before it touches anything. Then it asks separately whether to delete your
data, and names the folder and its size. Anything other than `y` or `yes` means no.

```text
FailureMode was taken off this computer.

  not found     Background service   no service file at ~/Library/LaunchAgents/io.failuremode.agent.plist
  removed       Claude Code hooks    3 hooks taken out of ~/.claude/settings.json (backup: ~/.claude/settings.json.failuremode-disconnect.20261214T024505Z.bak)
  kept          Claude backups       3 backup copies of your Claude Code settings beside the file. To delete them: rm ~/.claude/settings.json.failuremode*.bak
  not found     Settings             no folder at ~/.config/failuremode
  kept          Data                 ~/.failuremode (544 KB: the database, session buffers and logs). To delete it too: failuremode remove --delete-data

Left for you to do:
  1. If you wrapped an MCP server with `failuremode connect mcp`, undo that before you delete the program: failuremode disconnect mcp --config <file>
  2. If you added the Claude Code plugin: claude plugin uninstall failuremode
  3. If you pointed an agent at `failuremode proxy`, unset ANTHROPIC_BASE_URL, OPENAI_BASE_URL and XAI_BASE_URL wherever you set them (for example in ~/.zshrc).
  4. Delete the program itself: rm ~/.local/bin/failuremode
```

**What is kept unless you ask.** Your data in `~/.failuremode`: the database of runs, session
buffers and logs. Keeping it is the default, so you can install FailureMode again later and find
your history. To delete it as well, answer `y` to the second question, or run:

```bash
failuremode remove --delete-data
```

Deleted data cannot be brought back. FailureMode will not delete the data while a copy of it is
still running. Stop that copy first, then run the command again.

**Left for you to do.** `remove` cannot do these for you, so it lists them with the exact command.
Go through them in order.

If a copy you started by hand is still running, the first line of the output says "but a companion
is still running", and the list starts with one more step: stop it with Ctrl-C in the terminal
where it runs.

1. **A wrapped tool server.** Only if you used `failuremode connect mcp`. Undo it before you delete
   the program, or that tool server will not start.
2. **The Claude Code plugin.** Only if you installed it. Until you uninstall it, Claude Code tells
   you at the start of each session that the program is missing and nothing is being recorded.
3. **Model addresses.** Only if you pointed an agent at `failuremode proxy`. An agent whose model
   address still points at a proxy that is gone cannot reach its model.
4. **The program itself.** One file. The last line shows where yours is. The installer puts it at
   `~/.local/bin/failuremode`, and a build from source puts it at `~/.cargo/bin/failuremode`. If
   you built from source, you can delete the folder you cloned as well.

## Check it

```bash
failuremode status
```

Run it after any step on this page. After a pause, the **Capture** line says until when. After a
stop, the **Companion** line says `not running`. After a removal, and before you delete the
program, it looks like this:

```text
FailureMode status

  Companion     not running (nothing answers at http://127.0.0.1:4318)
  Capture       on
  Service       not installed
  Claude Code   not connected (no FailureMode hooks or plugin in ~/.claude/settings.json)
  Team hub      not set up
  Data          ~/.failuremode (nothing there yet)
  Undelivered   none

Next:
  failuremode local     run FailureMode in this terminal
  failuremode install   keep it running in the background
```

## Hand this to your agent

Copy everything in the box and paste it into your coding agent.

```text
Please take FailureMode off this computer for me, safely. FailureMode is a program that watches
the tool calls my agents make. I want to see the plan before anything is removed.

Do these steps in order, and tell me what you are doing as you go.

1. Run `failuremode status` and show me the full output. If the command is not found, try
   ~/.local/bin/failuremode and ~/.cargo/bin/failuremode. If neither exists, tell me the program
   is already gone. Then, if you are Claude Code and the FailureMode plugin is installed, offer
   to run `claude plugin uninstall failuremode`, and stop there.
2. Run `failuremode remove --dry-run` and show me the full output. It changes nothing.
3. Ask me two questions and wait for my answers: "Shall I go ahead?" and "Do you want to keep
   your recorded runs?" Keeping them is the default.
4. If the dry run says a companion still answers and no background service is installed, ask me
   to press Ctrl+C in the terminal where `failuremode local` is running. Do not stop any process
   yourself.
5. After my yes, run `failuremode remove --yes`. Add `--delete-data` only if I said, in my own
   words, that I want my recorded runs deleted. Tell me first that deleted data cannot be
   brought back. Show me the full output.
6. Go through the list under "Left for you to do", one item at a time. Tell me what each one
   means and ask before you do it. Skip the ones that do not apply to me. If you are Claude Code
   and the FailureMode plugin is installed, the command is `claude plugin uninstall failuremode`.
7. Delete the program file last, after I say yes. Its path is on the last line of that list.

Rules:
- Never delete ~/.failuremode yourself. Only `failuremode remove --delete-data` may do that,
  and only after I asked for it.
- Do not edit ~/.claude/settings.json or my shell profile by hand. Show me the line to change
  and let me do it.
- If a line in the output says "failed", or a step fails twice, stop and show me the output.

When you are done, tell me in a few lines: what was removed, what was kept and where it is, what
is still left for me to do, and whether I need to restart you.
```

## Later

- Want it back? [Just me](solo.md) takes about ten minutes. If you kept your data, your history is
  still there.
- Only want fewer flags? Press **This Was Expected** on a card instead. On your own computer,
  FailureMode stops raising that pattern. On a team hub that takes an engineer.
