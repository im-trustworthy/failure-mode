"""Zero-dependency Python client for FailureMode Local Companion & Central VPC Hub."""

from __future__ import annotations

import atexit
import functools
import getpass
import gzip
import http.client
import inspect
import json
import os
import queue
import socket
import sys
import threading
import urllib.error
import urllib.parse
import urllib.request
import uuid
from contextlib import contextmanager
from datetime import datetime, timezone
from typing import Any, Callable, Dict, Iterator, List, Optional, Sequence, Tuple, TypeVar

from .caveat import format_operator_caveat
from .notices import (
    PAUSED_NOTICE,
    announce_once,
    clear_announcements,
    describe_reporting_failure,
)
from .otlp import encode_run_to_otlp
from .redactor import CustomRedactionRule, EdgeRedactor

DEFAULT_ENDPOINT = "http://127.0.0.1:4318"
DEFAULT_TIMEOUT_SECS = 15.0

F = TypeVar("F", bound=Callable[..., Any])


class FailureModeError(RuntimeError):
    """Raised when FailureMode API returns an error and `fail_open=False`.

    `status` is 0 when the server could not be reached. `unreadable` is true when the server
    answered with success but the answer was not something the SDK can read as a result.
    """

    def __init__(self, status: int, message: str, *, unreadable: bool = False) -> None:
        super().__init__(f"FailureMode HTTP {status}: {message}")
        self.status = status
        self.message = message
        self.unreadable = unreadable


def _utc_now_iso() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


def resolve_target(
    endpoint: Optional[str] = None,
    deployment_mode: Optional[str] = None,
) -> Tuple[str, str]:
    """Resolves `(endpoint, deployment_mode)` from explicit args or environment variables."""
    if endpoint and endpoint.strip():
        resolved_ep = endpoint.strip().rstrip("/")
        mode = deployment_mode or "local"
        return resolved_ep, mode

    hub = (os.environ.get("FAILUREMODE_HUB_URL") or "").strip()
    if hub:
        return hub.rstrip("/"), deployment_mode or "cloud"

    local = (
        os.environ.get("FAILUREMODE_LOCAL_URL")
        or os.environ.get("FAILUREMODE_ENDPOINT")
        or os.environ.get("FAILUREMODE_URL")
        or ""
    ).strip()
    if local:
        return local.rstrip("/"), deployment_mode or "local"

    return DEFAULT_ENDPOINT, deployment_mode or "local"


def _infer_output_item_count(final_output: Any) -> Optional[int]:
    if isinstance(final_output, list):
        return len(final_output)
    if isinstance(final_output, dict):
        for key in ("items", "results", "leads", "records", "rows", "data"):
            val = final_output.get(key)
            if isinstance(val, list):
                return len(val)
    return None


class SpanHandle:
    """Mutable handle yielded inside `with tracker.trace_tool(...)`."""

    def __init__(self, span: Dict[str, Any]) -> None:
        self._span = span

    def set_output(self, output: Any) -> None:
        self._span["output"] = output

    def set_attribute(self, key: str, value: Any) -> None:
        self._span.setdefault("attributes", {})[key] = value

    def set_http_status(self, status_code: int) -> None:
        self._span.setdefault("attributes", {})["http.response.status_code"] = status_code
        if status_code >= 400:
            self._span["status"] = "error"
            self._span["error"] = {
                "message": f"HTTP status {status_code}",
                "code": f"http_{status_code}",
                "http_status": status_code,
            }

    def set_error(
        self,
        message: str,
        *,
        code: Optional[str] = None,
        http_status: Optional[int] = None,
    ) -> None:
        self._span["status"] = "error"
        self._span["error"] = {
            "message": message,
            "code": code,
            "http_status": http_status,
        }


class RunTracker:
    """Collects spans, tool outputs, token counts, and final results for one agent run."""

    def __init__(
        self,
        client: "FailureModeClient",
        *,
        run_id: Optional[str] = None,
        mission_override: Optional[str] = None,
        attributes: Optional[Dict[str, Any]] = None,
        transport: Optional[str] = None,
        edge_redact: Optional[bool] = None,
    ) -> None:
        self._client = client
        self.run_id = run_id or str(uuid.uuid4())
        self.started_at = _utc_now_iso()
        self.ended_at: Optional[str] = None
        self.status = "ok"
        self.spans: List[Dict[str, Any]] = []
        self.final_output: Any = None
        self.output_item_count: Optional[int] = None
        self.token_count: Optional[int] = None
        self.mission_override = mission_override
        self.attributes: Dict[str, Any] = dict(attributes or {})
        self._transport = transport
        self._edge_redact = edge_redact
        self._finished = False
        self.result: Optional[Dict[str, Any]] = None

    def set_final_output(
        self,
        output: Any,
        *,
        output_item_count: Optional[int] = None,
    ) -> None:
        self.final_output = output
        if output_item_count is not None:
            self.output_item_count = output_item_count

    def set_output_item_count(self, count: int) -> None:
        self.output_item_count = count

    def add_tokens(self, tokens: int) -> None:
        self.token_count = (self.token_count or 0) + max(0, int(tokens))

    def set_status(self, status: str) -> None:
        self.status = status

    def record_tool_span(
        self,
        name: str,
        *,
        input_data: Any = None,
        output: Any = None,
        status: str = "ok",
        attributes: Optional[Dict[str, Any]] = None,
        error: Optional[Dict[str, Any]] = None,
        started_at: Optional[str] = None,
        ended_at: Optional[str] = None,
    ) -> Dict[str, Any]:
        now = _utc_now_iso()
        span = {
            "id": uuid.uuid4().hex[:16],
            "parent_id": None,
            "name": name,
            "kind": "tool",
            "started_at": started_at or now,
            "ended_at": ended_at or now,
            "status": "error" if error else status,
            "input": input_data,
            "output": output,
            "attributes": dict(attributes or {}),
            "error": error,
        }
        self.spans.append(span)
        return span

    def record_llm_span(
        self,
        name: str = "llm.completion",
        *,
        model: Optional[str] = None,
        prompt: Any = None,
        completion: Any = None,
        input_tokens: Optional[int] = None,
        output_tokens: Optional[int] = None,
        total_tokens: Optional[int] = None,
        attributes: Optional[Dict[str, Any]] = None,
        error: Optional[Dict[str, Any]] = None,
    ) -> Dict[str, Any]:
        now = _utc_now_iso()
        attrs = dict(attributes or {})
        if model:
            attrs["gen_ai.response.model"] = model
        if input_tokens is not None:
            attrs["gen_ai.usage.input_tokens"] = int(input_tokens)
        if output_tokens is not None:
            attrs["gen_ai.usage.output_tokens"] = int(output_tokens)
        if total_tokens is not None:
            self.add_tokens(total_tokens)
        elif input_tokens is not None or output_tokens is not None:
            self.add_tokens((input_tokens or 0) + (output_tokens or 0))

        span = {
            "id": uuid.uuid4().hex[:16],
            "parent_id": None,
            "name": name,
            "kind": "llm",
            "started_at": now,
            "ended_at": now,
            "status": "error" if error else "ok",
            "input": prompt,
            "output": completion,
            "attributes": attrs,
            "error": error,
        }
        self.spans.append(span)
        return span

    @contextmanager
    def trace_tool(
        self,
        name: str,
        input_data: Any = None,
        *,
        attributes: Optional[Dict[str, Any]] = None,
    ) -> Iterator[SpanHandle]:
        """Context manager timing a tool call and automatically capturing uncaught exceptions."""
        span: Dict[str, Any] = {
            "id": uuid.uuid4().hex[:16],
            "parent_id": None,
            "name": name,
            "kind": "tool",
            "started_at": _utc_now_iso(),
            "ended_at": None,
            "status": "ok",
            "input": input_data,
            "output": None,
            "attributes": dict(attributes or {}),
            "error": None,
        }
        handle = SpanHandle(span)
        try:
            yield handle
        except BaseException as exc:
            span["status"] = "error"
            span["error"] = {
                "message": str(exc) or type(exc).__name__,
                "code": type(exc).__name__,
                "http_status": getattr(exc, "status_code", None),
            }
            raise
        finally:
            span["ended_at"] = _utc_now_iso()
            self.spans.append(span)

    def to_unredacted_run(self) -> Dict[str, Any]:
        inferred_count = (
            self.output_item_count
            if self.output_item_count is not None
            else _infer_output_item_count(self.final_output)
        )
        return {
            "id": self.run_id,
            "identity": self._client.build_identity(),
            "started_at": self.started_at,
            "ended_at": self.ended_at or _utc_now_iso(),
            "status": self.status,
            "spans": self.spans,
            "final_output": self.final_output,
            "output_item_count": inferred_count,
            "token_count": self.token_count,
            "mission_override": self.mission_override,
            "attributes": self.attributes,
        }

    def finish(self) -> Optional[Dict[str, Any]]:
        """Finalizes and submits the tracked run (idempotent)."""
        if self._finished:
            return self.result
        self._finished = True
        self.ended_at = _utc_now_iso()
        try:
            self.result = self._client.submit_run(
                self.to_unredacted_run(),
                transport=self._transport,
                edge_redact=self._edge_redact,
            )
        except Exception as exc:
            if not self._client.fail_open:
                raise
            self._client._note_failure(exc)
            self.result = None
        return self.result

    def __enter__(self) -> "RunTracker":
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        if exc is not None and self.status == "ok":
            self.status = "error"
        self.finish()


class FailureModeClient:
    """Thin, zero-dependency Python client for FailureMode Local & Hub servers."""

    def __init__(
        self,
        agent_id: str,
        *,
        department_id: Optional[str] = None,
        user_id: Optional[str] = None,
        host_id: Optional[str] = None,
        deployment_mode: Optional[str] = None,
        agent_version: Optional[str] = None,
        model: Optional[str] = None,
        endpoint: Optional[str] = None,
        api_key: Optional[str] = None,
        transport: str = "native",
        gzip_otlp: bool = False,
        async_ingest: bool = False,
        edge_redact: bool = True,
        custom_redaction_rules: Optional[Sequence[CustomRedactionRule]] = None,
        fail_open: bool = True,
        background: bool = False,
        background_queue_size: int = 256,
        print_operator_caveat: bool = True,
        print_verified_caveat: bool = False,
        timeout_secs: float = DEFAULT_TIMEOUT_SECS,
        caveat_writer: Optional[Callable[[str], None]] = None,
    ) -> None:
        self.agent_id = agent_id
        self.department_id = (
            department_id
            or os.environ.get("FAILUREMODE_DEPARTMENT")
            or "local"
        )
        self.user_id = user_id or os.environ.get("FAILUREMODE_USER") or _safe_username()
        self.host_id = host_id or os.environ.get("FAILUREMODE_HOST_ID") or _safe_hostname()
        self.endpoint, self.deployment_mode = resolve_target(endpoint, deployment_mode)
        self.agent_version = agent_version
        self.model = model
        self.api_key = api_key or os.environ.get("FAILUREMODE_API_KEY")
        self.transport = transport
        self.gzip_otlp = gzip_otlp
        self.async_ingest = async_ingest
        self.edge_redact = edge_redact
        self.fail_open = fail_open
        self.background = background
        self.print_operator_caveat = print_operator_caveat
        self.print_verified_caveat = print_verified_caveat
        self.timeout_secs = timeout_secs
        self._caveat_writer = caveat_writer or (lambda msg: print(msg, file=sys.stderr))
        self._stats_lock = threading.Lock()
        self._stats: Dict[str, int] = {
            "recorded": 0,
            "queued": 0,
            "paused": 0,
            "failed": 0,
            "dropped": 0,
        }
        self.redactor = EdgeRedactor(
            stage="edge",
            custom_rules=custom_redaction_rules,
        )
        self._bg_queue: Optional["queue.Queue[Tuple[Dict[str, Any], Optional[str], Optional[bool]]]"] = None
        if background:
            self._bg_queue = queue.Queue(maxsize=max(1, int(background_queue_size)))
            worker = threading.Thread(target=self._background_worker, daemon=True)
            worker.start()
            atexit.register(self.flush)

    def _background_worker(self) -> None:
        assert self._bg_queue is not None
        while True:
            run, transport, edge_redact = self._bg_queue.get()
            try:
                self._submit_run_strict(run, transport=transport, edge_redact=edge_redact)
            except Exception as exc:
                # Nobody is waiting for this result, so the notice is the only way to know.
                self._note_failure(exc)
            finally:
                self._bg_queue.task_done()

    def flush(self, timeout: float = 5.0) -> bool:
        """Waits up to `timeout` seconds for queued background runs to be sent.

        Returns `True` when nothing is left waiting. When runs are still waiting it says so
        once and returns `False`: a process that exits now loses them.
        """
        if self._bg_queue is None:
            return True
        done = threading.Event()

        def _join() -> None:
            assert self._bg_queue is not None
            self._bg_queue.join()
            done.set()

        t = threading.Thread(target=_join, daemon=True)
        t.start()
        if done.wait(timeout=timeout):
            return True
        waiting = int(getattr(self._bg_queue, "unfinished_tasks", self._bg_queue.qsize()))
        if waiting <= 0:
            return True
        runs = "1 run was" if waiting == 1 else f"{waiting} runs were"
        self._announce(
            "flush_timeout",
            f"FailureMode stopped waiting after {timeout:g} seconds and {runs} still not sent. "
            "They are not recorded if the program exits now.",
        )
        return False

    def delivery_stats(self) -> Dict[str, int]:
        """Counts for this client: runs `recorded`, `queued` by the server for later, not
        recorded because FailureMode was `paused`, `failed` to send, and `dropped` from a full
        background queue."""
        with self._stats_lock:
            return dict(self._stats)

    def _count(self, key: str) -> None:
        with self._stats_lock:
            self._stats[key] = self._stats.get(key, 0) + 1

    def _announce(self, kind: str, line: str) -> None:
        announce_once(self.endpoint, kind, line, self._caveat_writer)

    def _note_failure(self, exc: BaseException) -> None:
        """Counts a run that could not be reported and says so once. Never raises."""
        try:
            self._count("failed")
            kind, line = describe_reporting_failure(exc, self.endpoint)
            self._announce(kind, line)
        except Exception:
            pass

    def langchain_callback(self, *, mission_override: Optional[str] = None) -> Any:
        """Returns a zero-dependency LangChain / LangGraph callback handler bound to this client."""
        from .langchain import FailureModeLangChainCallback

        return FailureModeLangChainCallback(self, mission_override=mission_override)

    def build_identity(self) -> Dict[str, Any]:
        return {
            "department_id": self.department_id,
            "user_id": self.user_id,
            "host_id": self.host_id,
            "agent_id": self.agent_id,
            "deployment_mode": self.deployment_mode,
            "agent_version": self.agent_version,
            "model": self.model,
        }

    def start_run(
        self,
        *,
        run_id: Optional[str] = None,
        mission_override: Optional[str] = None,
        attributes: Optional[Dict[str, Any]] = None,
        transport: Optional[str] = None,
        edge_redact: Optional[bool] = None,
    ) -> RunTracker:
        return RunTracker(
            self,
            run_id=run_id,
            mission_override=mission_override,
            attributes=attributes,
            transport=transport,
            edge_redact=edge_redact,
        )

    def wrap_agent(
        self,
        *,
        mission_override: Optional[str] = None,
        attributes: Optional[Dict[str, Any]] = None,
        transport: Optional[str] = None,
        edge_redact: Optional[bool] = None,
    ) -> Callable[[F], F]:
        """Decorator wrapping either a sync or `async def` agent function with a `RunTracker`.

        The wrapped function returns exactly what the agent returned. A paused or unreachable
        FailureMode never changes that with `fail_open=True` (the default): the SDK says once
        that the run was not recorded, and `delivery_stats()` keeps the count.
        """

        def decorator(fn: F) -> F:
            sig = inspect.signature(fn)
            accepts_tracker = "tracker" in sig.parameters

            if inspect.iscoroutinefunction(fn):

                @functools.wraps(fn)
                async def async_wrapper(*args: Any, **kwargs: Any) -> Any:
                    tracker = self.start_run(
                        mission_override=mission_override,
                        attributes=attributes,
                        transport=transport,
                        edge_redact=edge_redact,
                    )
                    try:
                        if accepts_tracker and "tracker" not in kwargs:
                            kwargs["tracker"] = tracker
                        out = await fn(*args, **kwargs)
                        if tracker.final_output is None:
                            tracker.set_final_output(out)
                        return out
                    except BaseException:
                        tracker.set_status("error")
                        raise
                    finally:
                        tracker.finish()

                return async_wrapper  # type: ignore[return-value]

            @functools.wraps(fn)
            def sync_wrapper(*args: Any, **kwargs: Any) -> Any:
                tracker = self.start_run(
                    mission_override=mission_override,
                    attributes=attributes,
                    transport=transport,
                    edge_redact=edge_redact,
                )
                try:
                    if accepts_tracker and "tracker" not in kwargs:
                        kwargs["tracker"] = tracker
                    out = fn(*args, **kwargs)
                    if tracker.final_output is None:
                        tracker.set_final_output(out)
                    return out
                except BaseException:
                    tracker.set_status("error")
                    raise
                finally:
                    tracker.finish()

            return sync_wrapper  # type: ignore[return-value]

        return decorator

    def _request_json(
        self,
        method: str,
        path: str,
        *,
        body: Any = None,
        use_gzip: bool = False,
    ) -> Any:
        return self._request(method, path, body=body, use_gzip=use_gzip)[1]

    def _request(
        self,
        method: str,
        path: str,
        *,
        body: Any = None,
        use_gzip: bool = False,
    ) -> Tuple[int, Any]:
        url = f"{self.endpoint}{path}"
        headers = {"Accept": "application/json"}
        if self.api_key and self.api_key.strip():
            headers["Authorization"] = f"Bearer {self.api_key.strip()}"

        raw_data: Optional[bytes] = None
        if body is not None:
            encoded = json.dumps(body, default=str).encode("utf-8")
            if use_gzip:
                raw_data = gzip.compress(encoded)
                headers["Content-Encoding"] = "gzip"
            else:
                raw_data = encoded
            headers["Content-Type"] = "application/json"

        req = urllib.request.Request(url, data=raw_data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=self.timeout_secs) as resp:
                status = getattr(resp, "status", 200)
                resp_bytes = resp.read()
        except urllib.error.HTTPError as exc:
            try:
                detail = exc.read().decode("utf-8", errors="replace") if exc.fp else str(exc)
            finally:
                exc.close()
            raise FailureModeError(exc.code, detail) from exc
        except urllib.error.URLError as exc:
            raise FailureModeError(0, str(exc.reason)) from exc
        except (OSError, http.client.HTTPException) as exc:
            # Read timeouts, connection resets and truncated responses are not URLError.
            raise FailureModeError(0, str(exc) or type(exc).__name__) from exc

        if not resp_bytes:
            return status, None
        try:
            return status, json.loads(resp_bytes.decode("utf-8"))
        except ValueError as exc:
            raise FailureModeError(
                status, f"response was not valid JSON: {exc}", unreadable=True
            ) from exc

    def submit_run(
        self,
        run: Dict[str, Any],
        *,
        transport: Optional[str] = None,
        edge_redact: Optional[bool] = None,
    ) -> Optional[Dict[str, Any]]:
        """Scrubs at the capture edge (default) and submits a run via native or OTLP transport.

        Returns the analyzed run (it has a `report`) when FailureMode recorded it. While
        FailureMode is paused it returns the server's answer, `{"recorded": False,
        "paused": True, ...}`, and does not raise, whatever `fail_open` is. With async ingest
        it returns `{"queued": True, ...}`. It returns `None` when the run was handed to the
        background worker, or could not be sent and `fail_open` is on.
        """
        if self._bg_queue is not None:
            # Drop-oldest backpressure when queue is full so agent threads never block.
            try:
                self._bg_queue.put_nowait((run, transport, edge_redact))
            except queue.Full:
                dropped = 0
                try:
                    self._bg_queue.get_nowait()
                    self._bg_queue.task_done()
                    dropped += 1
                except queue.Empty:
                    pass
                try:
                    self._bg_queue.put_nowait((run, transport, edge_redact))
                except queue.Full:
                    dropped += 1
                for _ in range(dropped):
                    self._count("dropped")
                if dropped:
                    self._announce(
                        "dropped",
                        "FailureMode is being given runs faster than it can send them, so a "
                        "waiting run was dropped and not recorded. Your agent was not affected.",
                    )
            return None

        return self._submit_run_sync(run, transport=transport, edge_redact=edge_redact)

    def _submit_run_sync(
        self,
        run: Dict[str, Any],
        *,
        transport: Optional[str] = None,
        edge_redact: Optional[bool] = None,
    ) -> Optional[Dict[str, Any]]:
        try:
            return self._submit_run_strict(run, transport=transport, edge_redact=edge_redact)
        except Exception as exc:
            # Fail open covers everything between the agent's result and the server's answer:
            # redaction, encoding, the request itself, and printing the caveat. Reporting must
            # never replace the agent's own return value or error. It is counted and said once.
            if self.fail_open:
                self._note_failure(exc)
                return None
            self._count("failed")
            raise

    def _submit_run_strict(
        self,
        run: Dict[str, Any],
        *,
        transport: Optional[str] = None,
        edge_redact: Optional[bool] = None,
    ) -> Optional[Dict[str, Any]]:
        do_redact = self.edge_redact if edge_redact is None else edge_redact
        payload_run = self.redactor.scrub_run(run)[0] if do_redact else run
        mode = (transport or self.transport).lower()
        qs = "?async=true" if self.async_ingest else ""

        if mode == "otlp":
            status, resp = self._request(
                "POST",
                f"/v1/traces{qs}",
                body=encode_run_to_otlp(payload_run),
                use_gzip=self.gzip_otlp,
            )
        else:
            status, resp = self._request("POST", f"/v1/runs{qs}", body=payload_run)

        return self._read_ingest_answer(status, resp)

    def _read_ingest_answer(self, status: int, resp: Any) -> Dict[str, Any]:
        """Decides what the server's answer to a sent run means.

        A success status is not proof of a recording: a paused companion and a queueing server
        answer with success and no report, and anything else without a report is an error,
        never a recording.
        """
        if not isinstance(resp, dict):
            raise FailureModeError(
                status, "the answer was not a run report", unreadable=True
            )

        if resp.get("recorded") is False:
            if resp.get("paused") is True:
                self._count("paused")
                self._announce("paused", PAUSED_NOTICE)
            else:
                # The server said it did not record the run, for a reason this SDK does not know.
                self._count("failed")
                detail = str(resp.get("message") or "").strip()[:200]
                self._announce(
                    "not_recorded",
                    "FailureMode did not record this run" + (f": {detail}" if detail else "."),
                )
            return resp

        runs = resp.get("runs")
        analyzed = (runs[0] if runs else None) if isinstance(runs, list) else resp
        if isinstance(analyzed, dict) and isinstance(analyzed.get("report"), dict):
            self._count("recorded")
            clear_announcements(self.endpoint)
            self._maybe_print_caveat(analyzed["report"])
            return analyzed

        if resp.get("queued") is True:
            self._count("queued")
            clear_announcements(self.endpoint)
            return resp

        raise FailureModeError(status, "the answer had no run report", unreadable=True)

    def _maybe_print_caveat(self, report: Dict[str, Any]) -> None:
        status = report.get("status", "healthy")
        local = self.deployment_mode == "local"
        if status != "healthy" and self.print_operator_caveat:
            self._caveat_writer(format_operator_caveat(report, local=local))
        elif status == "healthy" and self.print_verified_caveat:
            self._caveat_writer(format_operator_caveat(report, local=local))

    def health(self) -> Dict[str, Any]:
        return self._request_json("GET", "/healthz")

    def upsert_contract(self, contract: Dict[str, Any]) -> Dict[str, Any]:
        agent_id = urllib.parse.quote(str(contract["agent_id"]), safe="")
        return self._request_json("PUT", f"/v1/contracts/{agent_id}", body=contract)

    def get_report(
        self,
        run_id: str,
        *,
        audience: str = "both",
        fmt: str = "json",
    ) -> Any:
        rid = urllib.parse.quote(run_id, safe="")
        return self._request_json("GET", f"/v1/runs/{rid}/report?audience={audience}&format={fmt}")

    def submit_feedback(
        self,
        run_id: str,
        kind: str,
        *,
        note: Optional[str] = None,
        actor: Optional[str] = None,
    ) -> Dict[str, Any]:
        rid = urllib.parse.quote(run_id, safe="")
        return self._request_json(
            "POST",
            f"/v1/runs/{rid}/feedback",
            body={"kind": kind, "note": note, "actor": actor},
        )

    def get_fleet_summary(self, department_id: Optional[str] = None) -> Dict[str, Any]:
        qs = f"?department_id={urllib.parse.quote(department_id)}" if department_id else ""
        return self._request_json("GET", f"/v1/fleet/summary{qs}")

    def list_issues(self, department_id: Optional[str] = None) -> Dict[str, Any]:
        qs = f"?department_id={urllib.parse.quote(department_id)}" if department_id else ""
        return self._request_json("GET", f"/v1/issues{qs}")

    def get_issue_triage(self, fingerprint: str) -> Dict[str, Any]:
        fp = urllib.parse.quote(fingerprint, safe="")
        return self._request_json("GET", f"/v1/issues/{fp}/triage")

    def export_replay_fixture(self, run_id: str) -> Dict[str, Any]:
        rid = urllib.parse.quote(run_id, safe="")
        return self._request_json("GET", f"/v1/runs/{rid}/replay-fixture")

    def get_contract_proposal(self, run_id: str) -> Dict[str, Any]:
        rid = urllib.parse.quote(run_id, safe="")
        return self._request_json("GET", f"/v1/runs/{rid}/contract-proposal")

    def trigger_sync(self) -> Dict[str, Any]:
        return self._request_json("POST", "/v1/sync/trigger")


def _safe_username() -> str:
    try:
        return getpass.getuser() or "local-user"
    except Exception:
        return "local-user"


def _safe_hostname() -> str:
    try:
        return socket.gethostname() or "local-host"
    except Exception:
        return "local-host"
