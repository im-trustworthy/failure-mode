# `failuremode` — Official Python SDK

Zero-dependency Python SDK (standard library only, Python 3.9+) for **FailureMode**: silent-failure detection for AI agents, with recognised secrets scrubbed before a run leaves your process. It fails open by default: if FailureMode cannot be reached, your agent still runs and returns its own output.

The SDK sends runs to a FailureMode companion (`failuremode local`, default `http://127.0.0.1:4318`) or a hub. Start one first. For a companion on another address, pass `endpoint="http://127.0.0.1:4400"` to `FailureModeClient`, or set `FAILUREMODE_URL` or `FAILUREMODE_LOCAL_URL`. Both SDKs read both variables. When both are set, `FAILUREMODE_LOCAL_URL` wins.

## Install

```bash
pip install failuremode
```

To work on the SDK itself, install it from a checkout of this repo:

```bash
pip install -e ./sdks/python
```

## Quickstart (Sync & Async Agents)

```python
from failuremode import FailureModeClient, RunTracker

fm = FailureModeClient(
    agent_id="outbound-sales-agent",
    department_id="sales",
    model="gpt-4o",
    transport="native",      # or "otlp" (with gzip compression)
    edge_redact=True,        # scrubs private keys, seed phrases, tokens & PII before leaving Python
    fail_open=True,          # never stalls or crashes your agent if FailureMode daemon is offline
    print_operator_caveat=True,
)

@fm.wrap_agent()
def run_sales_agent(query: str, tracker: RunTracker):
    with tracker.trace_tool("crm.search_leads", {"query": query}) as span:
        # An API error or a pagination cutoff behind the scenes is recorded and checked against the answer
        leads = [{"id": 1, "name": "Acme Corp"}]
        span.set_output({"items": leads, "has_more": True, "next_cursor": "page_2"})
    tracker.set_output_item_count(len(leads))
    return {"leads": leads}

result = run_sales_agent("enterprise accounts")
```

### Context-Manager Style (No Decorator Required)

```python
with fm.start_run(mission_override="Return all active enterprise accounts.") as tracker:
    with tracker.trace_tool("warehouse.query", {"segment": "enterprise"}) as span:
        rows = query_warehouse()
        span.set_output({"items": rows, "has_more": False})
    tracker.set_final_output({"items": rows}, output_item_count=len(rows))
```

### When a Run Is Not Recorded

A paused FailureMode (`failuremode pause`) is a normal answer, not an error: nothing is raised and nothing is sent again, with `fail_open` on or off. `tracker.finish()` and `submit_run()` return the server's answer, `{"recorded": False, "paused": True, ...}`, which has no `"report"`. A wrapped agent returns its own output as always.

The SDK says so in one line through `caveat_writer` (standard error by default): "FailureMode is paused on this computer, so this run was not recorded. Run `failuremode resume` to record again." With `fail_open=True` it does the same, once, when a run could not be sent: FailureMode unreachable, the run refused, a server error, an answer the SDK could not read, or a full background queue. The line is written once while the problem lasts, not for every run. `fm.delivery_stats()` returns the counts: `recorded`, `queued`, `paused`, `failed`, `dropped`.

### Async Agents

`@fm.wrap_agent()` automatically detects `async def` functions and awaits them.

## Running Tests

```bash
PYTHONPATH=sdks/python/src python3 -m unittest discover -s sdks/python/tests -v
```
