# Use FailureMode with Grok

This guide is the local `grok` coding agent: hooks, the MCP server, and an opt-in model. Grok Bot, the cloud assistant with its own computer, is a different product. Connect that one through [Watch a cloud bot](cloud-agents.md).

Grok can report tool calls through hooks, and it can send model traffic through the FailureMode proxy when you pick the opt-in model. The default `grok-build` model stays on xAI.

## 1. Start the companion

```bash
failuremode local --port 4318
```

Leave that process running. The dashboard is [http://127.0.0.1:4318](http://127.0.0.1:4318).

## 2. Install the Grok hooks

Grok runs hook commands and passes the event as JSON on stdin. `Stop` is a lifecycle event, so that hook must not include a `matcher`. Tool hooks can match everything.

Create `~/.grok/hooks/failuremode.json`:

```json
{
  "hooks": {
    "PostToolUse": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "failuremode hook --event post-tool-use --server http://127.0.0.1:4318 --agent-id grok",
            "timeout": 10
          }
        ]
      }
    ],
    "PostToolUseFailure": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "failuremode hook --event post-tool-use-failure --server http://127.0.0.1:4318 --agent-id grok",
            "timeout": 10
          }
        ]
      }
    ],
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "failuremode hook --event stop --server http://127.0.0.1:4318 --agent-id grok",
            "timeout": 10
          }
        ]
      }
    ]
  }
}
```

Use the full path to the `failuremode` binary if it is not on your `PATH`. Grok sends camelCase fields (`toolName`, `sessionId`). Claude Code sends snake_case (`tool_name`, `session_id`). The hook command accepts both.

Restart Grok after saving the file. Confirm the hooks loaded with `/hooks`.

If Claude Code hooks are also installed, Grok will run those too, and every Grok tool call will be recorded a second time under `claude-code`. Turn that scan off in `~/.grok/config.toml`:

```toml
[compat.claude]
hooks = false
```

Grok still reads Claude skills and rules. Only hook scanning is off.

## 3. Give Grok the triage MCP server

Six of this server's tools are for triage. Five only read: they list scrubbed issues, return evidence, export replay fixtures, check a fix, and suggest a stricter contract without saving it. One writes: it saves a triage note on an issue in the FailureMode database. The server also has five tools for setup. [Set it up by talking](claude-code.md#set-it-up-by-talking) lists them and what each can change. One more tool, `open_dashboard`, opens the dashboard in your browser and changes nothing. No tool writes to GitHub or to your agents' code.

```bash
grok mcp add failuremode -- failuremode mcp --db ~/.failuremode/state.db
```

Pass the same `--db` path the companion was started with. A companion started as `failuremode local --db /tmp/failuremode-local.db` is read with that same path.

## 4. Start the xAI proxy

```bash
failuremode proxy --provider xai --port 4320 --agent-id grok --server http://127.0.0.1:4318
```

Add an opt-in model. Leave `[models] default` as `grok-build`.

```toml
[model.grok-via-failuremode]
model = "grok-4"
base_url = "http://127.0.0.1:4320/v1"
name = "Grok via FailureMode"
env_key = "XAI_API_KEY"
```

`env_key` tells Grok to read `XAI_API_KEY` from the environment. The key is not written into `config.toml`. Select **Grok via FailureMode** in the model picker when you want that session recorded. Other sessions keep using `grok-build` directly.

SDKs that honor `XAI_BASE_URL` can point at the same proxy:

```bash
export XAI_BASE_URL=http://127.0.0.1:4320
```

## 5. Confirm a run

Use a Grok tool, or send a sample event:

```bash
printf '%s' '{"sessionId":"demo","toolName":"crm.search_leads","toolInput":{"page":2},"toolResponse":{"http_status":429,"error":"rate limit"}}' \
  | failuremode hook --event post-tool-use --server http://127.0.0.1:4318 --agent-id grok
printf '%s' '{"sessionId":"demo","toolName":"crm.format_reply","toolResponse":{"summary":"Prepared 1 lead"}}' \
  | failuremode hook --event post-tool-use --server http://127.0.0.1:4318 --agent-id grok
printf '%s' '{"sessionId":"demo"}' \
  | failuremode hook --event stop --server http://127.0.0.1:4318 --agent-id grok
```

Run health shows the swallowed tool error. The agent finished and still returned a lead.

![Grok silent failure on the Run health page](images/operator-run-health.png)

The Inbox files the same run as a hidden tool error on `tool.crm.search_leads`. In this screenshot
two other agents hit the same tool, so the Inbox has put all three in one group.

![The Inbox with the Grok issue open, grouped with two other agents that hit the same tool](images/inbox-group-detail.png)

Open **Run details** to see the HTTP 429 span. Recognised secrets in tool input are scrubbed before they are stored.

![Run details for the Grok run, with the SWALLOWED_TOOL_ERROR code](images/engineering-grok-run.png)
