"""Plain-English terminal caveat banners mirroring `fm-report::render_cli_operator_caveat`."""

from __future__ import annotations

import os
import sys
from typing import Any, Dict, Optional

_RESET = "\x1b[0m"
_BOLD = "\x1b[1m"
_RED = "\x1b[31m"
_YELLOW = "\x1b[33m"
_GREEN = "\x1b[32m"
_DIM = "\x1b[2m"


def _use_color(color: Optional[bool]) -> bool:
    if color is not None:
        return color
    if os.environ.get("NO_COLOR"):
        return False
    return hasattr(sys.stderr, "isatty") and sys.stderr.isatty()


def localize_next_step(text: str, local: bool) -> str:
    """The next step in the words of the dashboard the person will open. On a local
    companion the button reads "Flag for follow-up", not "Send to Engineering"."""
    return text.replace("Send to Engineering", "Flag for follow-up") if local else text


def format_operator_caveat(
    report: Dict[str, Any], *, color: Optional[bool] = None, local: bool = False
) -> str:
    """Renders a crisp, jargon-free terminal banner for operators. Pass `local=True` when
    the run went to a local companion."""
    status = str(report.get("status", "healthy"))
    operator = report.get("operator") or {}
    run_id = str(report.get("run_id", ""))
    what = str(operator.get("what_happened", ""))
    impact = str(operator.get("impact", ""))
    next_step = localize_next_step(str(operator.get("next_step", "")), local)

    ansi = _use_color(color)
    if status == "silent_failure":
        border = "#" * 72
        tag = "[SILENT FAILURE DETECTED] FailureMode"
        accent = _RED if ansi else ""
    elif status == "caveat":
        border = "=" * 72
        tag = "[NEEDS REVIEW] FailureMode"
        accent = _YELLOW if ansi else ""
    else:
        border = "-" * 72
        tag = "[VERIFIED] FailureMode"
        accent = _GREEN if ansi else ""

    bold = _BOLD if ansi else ""
    dim = _DIM if ansi else ""
    reset = _RESET if ansi else ""

    lines = [
        f"{accent}{border}{reset}",
        f"{accent}{bold}{tag}{reset}",
        f"{dim}{'-' * 72}{reset}",
        f"  {bold}What happened:{reset} {what}",
        f"  {bold}Impact:{reset}        {impact}",
        f"  {bold}Next step:{reset}     {next_step}",
        f"  {bold}Run ID:{reset}        {run_id}",
        f"{accent}{border}{reset}",
    ]
    return "\n".join(lines)
