"""Zero-dependency LangChain / LangGraph callback handler for FailureMode.

Implements the standard LangChain `BaseCallbackHandler` hook signatures via duck typing
so teams can pass `callbacks=[fm.langchain_callback()]` into any LangChain/LangGraph
runnable without requiring `langchain-core` as a hard dependency.
"""

from __future__ import annotations

from typing import Any, Dict, List, Optional, Sequence
import uuid

from .client import FailureModeClient, RunTracker, _utc_now_iso


class FailureModeLangChainCallback:
    """Captures LangChain / LangGraph chain, LLM, and tool lifecycle hooks automatically."""

    raise_error: bool = False
    run_inline: bool = True

    def __init__(
        self,
        client: FailureModeClient,
        *,
        mission_override: Optional[str] = None,
    ) -> None:
        self._client = client
        self._mission_override = mission_override
        self._tracker: Optional[RunTracker] = None
        self._root_run_id: Optional[str] = None
        self._active_tools: Dict[str, Dict[str, Any]] = {}
        self._active_llms: Dict[str, Dict[str, Any]] = {}

    def _ensure_tracker(self, run_id: Any) -> RunTracker:
        if self._tracker is None:
            rid = str(run_id) if run_id else str(uuid.uuid4())
            self._root_run_id = rid
            self._tracker = self._client.start_run(
                mission_override=self._mission_override,
                attributes={"framework": "langchain"},
            )
        return self._tracker

    # --- Chain lifecycle ---

    def on_chain_start(
        self,
        serialized: Dict[str, Any],
        inputs: Dict[str, Any],
        *,
        run_id: Any = None,
        parent_run_id: Any = None,
        **kwargs: Any,
    ) -> None:
        if parent_run_id is None:
            self._ensure_tracker(run_id)

    def on_chain_end(
        self,
        outputs: Dict[str, Any],
        *,
        run_id: Any = None,
        parent_run_id: Any = None,
        **kwargs: Any,
    ) -> None:
        if self._tracker is None:
            return
        if parent_run_id is None or str(run_id) == self._root_run_id:
            self._tracker.set_final_output(outputs)
            self._tracker.finish()
            self._tracker = None
            self._root_run_id = None

    def on_chain_error(
        self,
        error: BaseException,
        *,
        run_id: Any = None,
        parent_run_id: Any = None,
        **kwargs: Any,
    ) -> None:
        if self._tracker is None:
            return
        if parent_run_id is None or str(run_id) == self._root_run_id:
            self._tracker.set_status("error")
            self._tracker.set_final_output({"error": str(error)})
            self._tracker.finish()
            self._tracker = None
            self._root_run_id = None

    # --- Tool lifecycle ---

    def on_tool_start(
        self,
        serialized: Dict[str, Any],
        input_str: str,
        *,
        run_id: Any = None,
        inputs: Optional[Dict[str, Any]] = None,
        **kwargs: Any,
    ) -> None:
        self._ensure_tracker(run_id)
        key = str(run_id or uuid.uuid4())
        tool_name = (serialized or {}).get("name") or "langchain_tool"
        self._active_tools[key] = {
            "name": str(tool_name),
            "input": inputs if inputs is not None else input_str,
            "started_at": _utc_now_iso(),
        }

    def on_tool_end(
        self,
        output: Any,
        *,
        run_id: Any = None,
        **kwargs: Any,
    ) -> None:
        tracker = self._ensure_tracker(run_id)
        key = str(run_id or "")
        info = self._active_tools.pop(
            key, {"name": "langchain_tool", "input": None, "started_at": _utc_now_iso()}
        )
        tracker.record_tool_span(
            info["name"],
            input_data=info["input"],
            output=output,
            started_at=info["started_at"],
            ended_at=_utc_now_iso(),
        )

    def on_tool_error(
        self,
        error: BaseException,
        *,
        run_id: Any = None,
        **kwargs: Any,
    ) -> None:
        tracker = self._ensure_tracker(run_id)
        key = str(run_id or "")
        info = self._active_tools.pop(
            key, {"name": "langchain_tool", "input": None, "started_at": _utc_now_iso()}
        )
        tracker.record_tool_span(
            info["name"],
            input_data=info["input"],
            status="error",
            error={
                "message": str(error) or type(error).__name__,
                "code": type(error).__name__,
                "http_status": getattr(error, "status_code", None),
            },
            started_at=info["started_at"],
            ended_at=_utc_now_iso(),
        )

    # --- LLM / ChatModel lifecycle ---

    def on_llm_start(
        self,
        serialized: Dict[str, Any],
        prompts: List[str],
        *,
        run_id: Any = None,
        **kwargs: Any,
    ) -> None:
        self._ensure_tracker(run_id)
        key = str(run_id or uuid.uuid4())
        model = (serialized or {}).get("kwargs", {}).get("model_name") or (
            serialized or {}
        ).get("name")
        self._active_llms[key] = {
            "model": model,
            "prompt": prompts,
            "started_at": _utc_now_iso(),
        }

    def on_chat_model_start(
        self,
        serialized: Dict[str, Any],
        messages: Sequence[Sequence[Any]],
        *,
        run_id: Any = None,
        **kwargs: Any,
    ) -> None:
        rendered = [[str(getattr(m, "content", m)) for m in batch] for batch in messages]
        self.on_llm_start(serialized, [str(rendered)], run_id=run_id, **kwargs)

    def on_llm_end(
        self,
        response: Any,
        *,
        run_id: Any = None,
        **kwargs: Any,
    ) -> None:
        tracker = self._ensure_tracker(run_id)
        key = str(run_id or "")
        info = self._active_llms.pop(key, {"model": None, "prompt": None})
        llm_output = getattr(response, "llm_output", None) or {}
        usage = llm_output.get("token_usage") or llm_output.get("usage") or {}
        tracker.record_llm_span(
            model=info.get("model") or llm_output.get("model_name"),
            prompt=info.get("prompt"),
            completion=str(getattr(response, "generations", response)),
            input_tokens=usage.get("prompt_tokens") or usage.get("input_tokens"),
            output_tokens=usage.get("completion_tokens") or usage.get("output_tokens"),
            total_tokens=usage.get("total_tokens"),
        )

    def on_llm_error(
        self,
        error: BaseException,
        *,
        run_id: Any = None,
        **kwargs: Any,
    ) -> None:
        tracker = self._ensure_tracker(run_id)
        key = str(run_id or "")
        info = self._active_llms.pop(key, {"model": None, "prompt": None})
        tracker.record_llm_span(
            model=info.get("model"),
            prompt=info.get("prompt"),
            error={
                "message": str(error) or type(error).__name__,
                "code": type(error).__name__,
                "http_status": getattr(error, "status_code", None),
            },
        )
