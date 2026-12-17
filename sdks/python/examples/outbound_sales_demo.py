"""Runnable Python SDK example demonstrating edge redaction & silent-failure detection.

Usage:
    PYTHONPATH=sdks/python/src python3 sdks/python/examples/outbound_sales_demo.py
"""

from __future__ import annotations

import sys
from typing import Any, Dict

from failuremode import FailureModeClient, RunTracker


def main() -> None:
    fm = FailureModeClient(
        agent_id="python-sales-researcher",
        department_id="sales",
        model="gpt-4o",
        transport="otlp",
        gzip_otlp=True,
        edge_redact=True,
        print_operator_caveat=True,
        fail_open=False,
    )

    health = fm.health()
    print(f"Connected to FailureMode ({health.get('mode')} v{health.get('version')})")

    @fm.wrap_agent(mission_override="Return all matching enterprise accounts with zero dropped pages.")
    def search_enterprise_accounts(query: str, tracker: RunTracker) -> Dict[str, Any]:
        # Page 1 succeeds with has_more=True; page 2 hits HTTP 429 and is swallowed silently!
        with tracker.trace_tool(
            "crm.search_accounts",
            {
                "query": query,
                "page": 1,
                "api_key": "sk-proj-synthetic-python-demo-secret-1234567890",
            },
        ) as sp1:
            sp1.set_output({"items": [{"name": "Acme Corp"}], "has_more": True, "next_cursor": "p2"})
            sp1.set_attribute("pagination.has_more", True)
            sp1.set_attribute("pagination.next_cursor", "p2")

        with tracker.trace_tool("crm.search_accounts", {"query": query, "page": 2}) as sp2:
            sp2.set_http_status(429)
            sp2.set_output({"error": "Rate limit exceeded"})

        tracker.record_llm_span(model="gpt-4o", input_tokens=450, output_tokens=90)
        return {"items": [{"name": "Acme Corp"}]}

    result = search_enterprise_accounts("enterprise")
    print(f"Agent returned {len(result['items'])} account(s) (see inline caveat above).")


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:  # pragma: no cover
        print(f"Demo error (is `failuremode local` running on :4318?): {exc}", file=sys.stderr)
        sys.exit(1)
