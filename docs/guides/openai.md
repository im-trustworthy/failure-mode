# Use FailureMode with OpenAI

Codex, the OpenAI Agents SDK, and any other client that speaks the OpenAI APIs can send traffic through a local proxy. Tool-level silent failures still need a tracker around the tools, because a model call that returns HTTP 200 can hide a bad tool result.

## 1. Start the companion and the proxy

```bash
failuremode local --port 4318
failuremode proxy --provider openai --port 4321 --agent-id openai-agent --server http://127.0.0.1:4318
```

The proxy listens on `127.0.0.1:4321` and forwards `/v1/...` to `https://api.openai.com`. Store the API key in `OPENAI_API_KEY`. The proxy forwards the `Authorization` header.

## 2. Codex

Codex reads `openai_base_url` from `~/.codex/config.toml`. Setting it there changes every Codex session. Add a profile instead, at `~/.codex/failuremode.config.toml`:

```toml
# codex --profile failuremode
openai_base_url = "http://127.0.0.1:4321/v1"
```

Start that profile only when the proxy is running:

```bash
codex --profile failuremode
```

A normal `codex` launch keeps using OpenAI directly. The macOS Codex app reads the same user config. A project `.codex/config.toml` cannot override `openai_base_url`, so the profile has to live next to your user `config.toml`.

## 3. OpenAI Agents SDK

The Agents SDK reads `OPENAI_BASE_URL` and expects the `/v1` suffix:

```bash
export OPENAI_BASE_URL=http://127.0.0.1:4321/v1
export OPENAI_API_KEY=...   # your existing key, unchanged
```

```python
from agents import Agent, Runner

agent = Agent(name="research", instructions="Answer from tool results.")
result = await Runner.run(agent, "Find the enterprise accounts.")
```

Model requests now land in FailureMode as `openai-agent`. Tracing export still goes to OpenAI unless you disable it or point it at a separate key. A proxy 401 or a clean completion is a model-call record. It is a silent failure only when a tool failed and the agent still returned a normal answer.

![An openai-agent run on the Run health page, recorded through the proxy and marked Nothing to check because a plain model call has no outside tool result](images/operator-openai.png)

## 4. Catch silent tool failures in your own agent

Wrap the tools, not only the chat completion:

```python
from failuremode import FailureModeClient

fm = FailureModeClient(
    agent_id="openai-agent",
    department_id="sales",
    model="gpt-4o",
    edge_redact=True,
    print_operator_caveat=True,
)

@fm.wrap_agent()
def search(query: str, tracker):
    with tracker.trace_tool("crm.search_accounts", {"query": query}) as span:
        page = fetch_page(query)
        span.set_output(page)
        if page.get("has_more"):
            span.set_attribute("pagination.has_more", True)
    return page
```

A swallowed HTTP 429 inside `trace_tool`, followed by a short successful return value, is the silent failure Run health is for.
