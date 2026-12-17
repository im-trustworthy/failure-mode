# Setup guides

Start with the guide that matches where you sit. Each one is short, ends with a check that tells
you it worked, and has a section you can paste into your coding agent so it does the setup for you.

## Pick your guide

| You are | Start here | What you end up with |
| --- | --- | --- |
| Using agents on your own, with no team behind you | [Just me](solo.md) | FailureMode running privately on your computer, watching your agent |
| On a team that already runs FailureMode | [Join your team](team-member.md) | Your agents checked on your computer, with each run sent to your team's hub after scrubbing |
| The person who fixes agents when they fail | [Engineer](engineer.md) | The Inbox, and a coding agent that can read each issue and its evidence |
| Rolling FailureMode out for a team or a company | [Admin](admin.md) | A hub, keys for your people, and a one-page handout for everyone else |

Not sure? Start with [Just me](solo.md). It takes about ten minutes, and everything in it still
applies if you join a team later.

Already set up, and want it quiet for a while, switched off, or gone?
[Pause, stop or remove](pause-stop-remove.md) covers all of it.

## Then connect your agent

Every guide above sends you here for the last step. Pick the agent you use.

| Your agent | Guide | How it connects |
| --- | --- | --- |
| Claude Code, the Anthropic API, the Claude Agent SDK | [Claude](claude-code.md) | A plugin or hooks, a proxy, or hooks in your own code |
| Codex, the OpenAI Agents SDK | [OpenAI](openai.md) | A proxy, with a separate Codex profile |
| The local Grok coding agent | [Grok](grok.md) | Hooks, plus an opt-in model that goes through a proxy |
| Ollama, LM Studio, vLLM, llama.cpp | [Local models](local-llm.md) | A proxy in front of the local server |
| Grok Bot, OpenAI Dots, Claude Duet, Meta Muse | [Cloud bots](cloud-agents.md) | A wrapper around the remote tools they call |

## Hand it to your agent

Every guide has a section named **Hand this to your agent**. It is a block of text you copy and
paste into Claude Code, Codex, Grok or any other coding agent that can run commands on your
computer. The agent installs FailureMode, starts it, connects itself, and tells you what it did.

The prompts follow the same rules:

- The agent asks before it installs anything new or edits a settings file.
- The agent tries the one-line installer first, and builds from source only if that does not work.
- The agent never asks you to paste a key into the chat. It tells you which file to put the key in.
- The setup prompts finish by running `failuremode doctor` and showing you the result.

The dashboard has the four setup prompts under **Setup guides**, with a copy button.

![The Setup guides page in the dashboard: four seats to pick from, the steps for the one selected, and a Copy prompt button under Hand this to your agent.](images/setup-guides.png)

## One check for everything

```bash
failuremode doctor
```

Each line is marked `[PASS]`, `[INFO]`, `[WARN]` or `[FAIL]`, with a sentence that says what to
do. `[INFO]` is an optional part that is not set up, and nothing is wrong. The last line is the
verdict:

| Last line | What it means |
| --- | --- |
| `Overall status: HEALTHY` | No warnings and no failures |
| `Overall status: NEEDS ATTENTION: ...` | Something needs a look. The line names the checks |
| `Overall status: ISSUES DETECTED: ...` | A check failed. The line names the checks |

For a shorter answer to "what is it doing right now", run `failuremode status`.

Hooks, wrappers and the proxy fail open. If the companion is not running, your agent keeps working.
The runs it could not hand over are kept on your computer, already scrubbed, and sent when
FailureMode is back. The one exception is a model address pointed at a proxy that is
not running, which stops that agent from reaching its model. The Grok and Codex guides avoid this
by adding an opt-in profile beside your default one.

## Pause, stop or remove

[Pause, stop or remove](pause-stop-remove.md) is the guide for switching FailureMode off: how to
see what it is doing, pause recording for a while, stop it, disconnect it from Claude Code, and
take it off your computer completely. It has its own section to hand to your agent.
