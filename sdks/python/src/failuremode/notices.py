"""One-line notices for the developer when a run was not recorded.

Each kind of notice is written once per server while the condition lasts, never once per
run. It is written again only after that server has recorded a run in between, so a second
pause in a long-lived process is not missed.
"""

from __future__ import annotations

import threading
import urllib.parse
from typing import Callable, Optional, Set, Tuple

PAUSED_NOTICE = (
    "FailureMode is paused on this computer, so this run was not recorded. "
    "Run `failuremode resume` to record again."
)

_UNAFFECTED = "Your agent was not affected."

_lock = threading.Lock()
_announced: Set[Tuple[str, str]] = set()


def announce_once(endpoint: str, kind: str, line: str, write: Callable[[str], None]) -> bool:
    """Writes `line` unless this kind was already announced for this server. Never raises."""
    key = (endpoint, kind)
    with _lock:
        if key in _announced:
            return False
        _announced.add(key)
    try:
        write(line)
    except Exception:
        return False
    return True


def clear_announcements(endpoint: Optional[str] = None) -> None:
    """Called when a server records a run again, so its next problem is announced afresh."""
    with _lock:
        if endpoint is None:
            _announced.clear()
            return
        for key in [k for k in _announced if k[0] == endpoint]:
            _announced.discard(key)


def display_endpoint(endpoint: str) -> str:
    """The server address as it may be shown: no user name, password, query or fragment."""
    try:
        parts = urllib.parse.urlsplit(endpoint)
        host = parts.hostname or ""
        if not parts.scheme or not host:
            return "the configured address"
        if ":" in host:
            host = f"[{host}]"
        if parts.port is not None:
            host = f"{host}:{parts.port}"
        return urllib.parse.urlunsplit((parts.scheme, host, parts.path.rstrip("/"), "", ""))
    except ValueError:
        return "the configured address"


_DEFAULT_ADDRESSES = ("http://127.0.0.1:4318", "http://localhost:4318")


def _check_command(command: str, where: str) -> str:
    """A `failuremode` command that checks the address the SDK used: the bare command on the
    default address, and with `--server` on any other."""
    if where.startswith(("http://", "https://")) and where not in _DEFAULT_ADDRESSES:
        return f"failuremode {command} --server {where}"
    return f"failuremode {command}"


def describe_reporting_failure(exc: BaseException, endpoint: str) -> Tuple[str, str]:
    """Turns a reporting error into `(kind, the sentence the developer reads)`."""
    status = getattr(exc, "status", None)
    is_api_error = type(exc).__name__ == "FailureModeError" and isinstance(status, int)
    where = display_endpoint(endpoint)

    if is_api_error and getattr(exc, "unreadable", False):
        return (
            "unreadable",
            "FailureMode sent an answer the SDK could not read, so this run may not have been "
            f"recorded. {_UNAFFECTED} Run `{_check_command('doctor', where)}` to check it.",
        )
    if is_api_error and status == 0:
        if "timed out" in str(getattr(exc, "message", "")).lower():
            return (
                "unreachable",
                f"FailureMode did not answer in time at {where}, so this run was not recorded. "
                f"{_UNAFFECTED} Run `{_check_command('status', where)}` to check it.",
            )
        return (
            "unreachable",
            f"FailureMode could not be reached at {where}, so this run was not recorded. "
            f"{_UNAFFECTED} Run `{_check_command('status', where)}` to check it.",
        )
    if is_api_error and status >= 500:
        return (
            "server_error",
            f"FailureMode had a problem of its own (HTTP {status}), so this run was not "
            f"recorded. {_UNAFFECTED} Run `{_check_command('doctor', where)}` to see why.",
        )
    if is_api_error:
        next_step = (
            "Check the FailureMode API key."
            if status in (401, 403)
            else f"Run `{_check_command('doctor', where)}` to see why."
        )
        return (
            "refused",
            f"FailureMode refused this run (HTTP {status}), so it was not recorded. "
            f"{_UNAFFECTED} {next_step}",
        )
    return (
        "sdk",
        f"The FailureMode SDK could not send this run ({type(exc).__name__}), so it was not "
        f"recorded. {_UNAFFECTED}",
    )
