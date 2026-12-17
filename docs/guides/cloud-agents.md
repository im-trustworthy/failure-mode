# Watch a cloud bot with FailureMode

Grok Bot, OpenAI Dots, Claude Duet, and Meta Muse are cloud assistants. They have their own computer, their own browser, and their own catalog of apps. This guide is the one to hand to an assistant that is setting FailureMode up for you. The [Grok](grok.md), [Claude](claude-code.md), and [OpenAI](openai.md) guides cover the local coding CLIs and the model APIs. They do not see what a cloud bot does.

## For the assistant doing the setup

Read this whole file before you change anything. Then do the machine steps yourself and talk the person through the clicks they have to make.

- Ask which remote MCP server they want watched, and get its HTTPS URL. A catalog app such as the vendor's Gmail or Slack connector never passes through this wrapper, so do not claim those calls will show up.
- Run the commands in "Start the wrapper" on their machine. Leave the processes running.
- When a step says the person does it, stop and give them the clicks. Stay with them until that screen is done.
- Never ask them to paste an API key, OAuth secret, tunnel token, or connector header into the chat. Tell them which field on their own screen gets the value.
- After they send the test message, open `http://127.0.0.1:4318` and confirm a run whose agent id is the one you passed to `--agent-id`.
- If a screen does not match the labels below, stop and describe the screen. Do not invent a menu.

## What you get

The cloud bot keeps doing the work. When it calls a tool on an MCP server you put FailureMode in front of, the wrapper records the call, scrubs secrets, and sends the run to the local dashboard.

The wrapper records each tool call as a card of its own. It never sees what the bot said afterwards, so it cannot tell whether the bot told you about a problem. Read these cards as a record of the tool call, not as a verdict on the bot's answer:

- **With `failuremode wrap-http`, which this guide uses,** a tool error that explains itself in words, such as "upstream timeout", or a first page that says more results exist, stays on the trace and the card says Verified. A tool error that does not explain itself, such as a bare status code, `ok: false` or a batch that reports some items failed, is marked Silent failure, although the bot has not answered yet.
- **With `failuremode wrap`, for a stdio server,** a tool error or a first page is recorded on the trace and never flagged.

Either way a Verified card does not mean the tool call worked. Open the trace to see what the tool returned. The menu names below were taken from vendor docs and can move. If a screen does not match, stop and use the labels on the screen.

You use it by talking to the bot the way you already do. After a task that used the wrapped tool, open [http://127.0.0.1:4318](http://127.0.0.1:4318) and read the newest card for that bot. If the card says Silent failure, a tool call failed: check whether the bot's summary accounts for it. Send to Engineering from that card when someone else should see the trace.

![A silent failure card. A cloud bot's card uses the agent id you chose, such as grok-bot or dots.](images/operator-run-health.png)

## What stays on the vendor's side

These calls never reach FailureMode:

- The bot's cloud browser and shell.
- Catalog apps the vendor hosts (their Gmail, Slack, Calendar, and the rest of the directory).
- The model request itself. There is no base-URL setting on these bots to point at `failuremode proxy`.

FailureMode sees a call only when the bot is aimed at your wrapper instead of at the original MCP URL.

## Start the wrapper

The assistant does this. Repeat it once per MCP server. Use a different port and `--agent-id` for each bot if you want separate cards. One wrapper has one agent id.

```bash
failuremode local --port 4318
```

```bash
failuremode wrap-http \
  --upstream https://mcp.example.com \
  --port 4322 \
  --agent-id grok-bot \
  --server http://127.0.0.1:4318
```

Replace `https://mcp.example.com` with the real server. Replace `grok-bot` with `dots`, `claude-duet`, or `muse` when that bot is the only caller. `--upstream` is the server origin. The bot's path is appended to it.

Confirm the wrapper is listening:

```bash
lsof -nP -iTCP:4322 -sTCP:LISTEN
```

The wrapper fails open. If FailureMode is down, the tool call still goes through to the upstream server. The run is kept on that machine, already scrubbed, and sent when FailureMode is back.

## Give the bot a public URL

Grok, ChatGPT, and Claude call the MCP server from their cloud, so they reject `127.0.0.1`. Publish port 4322 with a tunnel. The person creates the tunnel account and runs the login on their machine. The assistant may run the tunnel command after that.

Streamable HTTP upstreams can use a Cloudflare quick tunnel:

```bash
cloudflared tunnel --url http://127.0.0.1:4322
```

Copy the `https://….trycloudflare.com` URL. If the upstream speaks SSE, use ngrok instead. Cloudflare quick tunnels do not carry SSE. Grok documents this in [Custom MCP Server Tunneling](https://docs.x.ai/grok/connectors/custom-mcp-tunneling).

```bash
ngrok http 4322
```

Copy the `https://` forwarding URL. Free tunnel hostnames change on restart. After a restart, update the connector URL in the bot. Keep both the wrapper and the tunnel running while the bot is working.

## Connect Grok Bot

Grok Bot is the cloud teammate with its own computer. The local `grok` CLI is a different program, covered in [Grok](grok.md).

The person does this in the Grok Bot desktop app, from [Use the computer and apps](https://docs.x.ai/grok-bot/computer-and-apps):

1. Open **Connect apps** from the sidebar. On the phone, tap the avatar at the top left and choose **Connect apps**.
2. At the bottom, choose **Add a custom connector**.
3. Enter a name such as `crm via FailureMode`.
4. Set the type to **Remote HTTPS**.
5. Paste the tunnel URL as the **Server URL**. Leave headers and OAuth blank unless the upstream MCP server requires them. If it does, the person types those values into the fields. They do not go into the chat.
6. Choose **Add plugin**.
7. If the app shows **Needs auth**, finish **Authenticate**. Added means installed. It does not mean signed in.
8. In a Bot chat, type `@` and attach the new app. Ask it to call one read-only tool, for example "list the first page of accounts."

A team admin can block the server. If save fails with a policy message, the admin enables that host under the team MCP allowlist and turns on **Apply to MCP servers** in Network. The member then retries **Add plugin**.

Grok on the web uses the same idea at [grok.com/connectors](https://grok.com/connectors): **New Connector**, **Custom**, then the tunnel URL. Business and Enterprise admins add it first in the team console: **+ Add Connector**, **Other**, then the URL. See [Connector Management](https://docs.x.ai/grok/connector-management).

## Connect OpenAI Dots

A Dot is the always-on assistant inside ChatGPT. It uses the plugins on that ChatGPT account. OpenAI's plugin steps are in [Connecting custom MCP servers in ChatGPT](https://help.openai.com/en/articles/12584461-connecting-custom-mcp-servers-in-chatgpt).

The person does this on the ChatGPT website:

1. Open **Plugins**.
2. Select the plus button, then **Add custom MCP server**.
3. Name it `tools via FailureMode`.
4. Under **Connection**, paste the tunnel URL. Choose **Tunnel** only when OpenAI is offering one of its own Secure MCP Tunnels. Your `cloudflared` or `ngrok` URL goes in the server URL field.
5. Set authentication to match the upstream server. **No authentication** is right when the wrapper and the upstream do not require a token.
6. Read the risk warning and confirm it.
7. Select **Create as a plugin**, then install the plugin it creates.
8. Open the Dot at `chatgpt.com/dots`, or start a new chat. Type `@` and choose the plugin. Ask for one read-only tool call.

Workspace admins on Business, Enterprise, and Edu may have to allow custom MCP apps before this save works.

## Connect Claude Duet

Claude Duet uses the connectors already on the Claude account. Anthropic's connector article documents the list for Claude, Cowork, and Claude Desktop, and Duet runs on that same account. There is no second connector list to fill in inside Duet.

The person does this on claude.ai, from [Use connectors to extend Claude's capabilities](https://support.claude.com/en/articles/11176164-use-connectors-to-extend-claude-s-capabilities):

1. Open **Customize**, then **Connectors**.
2. Click **Add**.
3. Hover **Custom**, then select **Web**.
4. Name it `tools via FailureMode`.
5. Paste the tunnel URL, including the path if the upstream published one. Continue.
6. Accept the authentication Claude detected, or change it to **No sign in** when the wrapper does not require a login.
7. Save.
8. In Duet, ask it to use that connector for one read-only call. If Duet's own **Connectors** list is on screen, the new row should already be there.

On Team and Enterprise, an Owner adds the connector under **Organization settings → Connectors** before members can use it. Free plans can add one custom connector.

## Connect Meta Muse

Two different products use the Muse name.

**Muse, the personal agent** (the Muse app, muse.ai, and WhatsApp) connects to apps through Meta's connectors. The public docs describe catalog connectors and custom connectors Muse builds against a service's API. They do not document a Server URL field. The assistant opens Muse's connector screen with the person and looks for a custom MCP or remote server URL. If that field is there, paste the tunnel URL and run the same one-tool test. If the only choices are a catalog app or "build a connector from this API," those calls stay inside Meta. Say that out loud and stop. Do not invent a menu that puts FailureMode in front of them.

**Muse Code**, the terminal coding agent, can take an MCP server directly. Put the wrapped URL in `~/.config/muse/settings.json` under `mcpServers`, or point a stdio entry at `failuremode wrap` when the server is a local command. That is the coding agent, not the cloud Muse app.

## Prove a run arrived

The assistant checks this after the person sends the test message.

```bash
curl -sS http://127.0.0.1:4318/v1/runs | python3 -c '
import json,sys
data=json.load(sys.stdin)
for run in data.get("runs", [])[:5]:
    ident=run.get("identity") or {}
    print(ident.get("agent_id"), run.get("verdict_status"), (run.get("failure_codes") or [])[:3])
'
```

Expect a row for the agent id you set, such as `grok-bot`. Open the dashboard and read that card with the person. A successful tool call is **Verified**. A tool error the bot then described as finished is **Silent failure**.

While you are still testing, you can force the silent-failure shape without waiting for a real outage: ask the bot to call a tool you know returns a partial page or an HTTP error, then ask it to summarize the result as complete. The card should name the tool and tell you the output is incomplete.

## Keep it running

The companion, `failuremode wrap-http`, and the tunnel are three processes. Closing any one of them changes what happens:

| Process stopped | What the bot does |
| --- | --- |
| Companion (`failuremode local`) | Tool calls still succeed. The wrapper keeps each run on that machine, already scrubbed, and sends it when the companion is back. |
| Wrapper (`wrap-http`) | The bot cannot reach that tool. |
| Tunnel | The bot cannot reach that tool. The local wrapper is fine. |

After a tunnel restart, paste the new HTTPS URL into the connector and remove the old one. Grok, ChatGPT, and Claude store the URL you gave them. They do not follow a hostname change on their own.
