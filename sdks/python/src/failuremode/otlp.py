"""OTLP/HTTP GenAI trace serializer matching `fm-core::otlp::normalize_otlp_traces`."""

from __future__ import annotations

import hashlib
import json
import re
from datetime import datetime, timezone
from typing import Any, Dict, List, Optional

SDK_SCOPE_NAME = "failuremode-python"
SDK_SCOPE_VERSION = "0.1.0"

_TOKEN_USAGE_ATTR_KEYS = frozenset(
    {
        "gen_ai.usage.input_tokens",
        "gen_ai.usage.output_tokens",
        "gen_ai.usage.prompt_tokens",
        "gen_ai.usage.completion_tokens",
        "failuremode.token_count",
    }
)
_HEX32_RE = re.compile(r"^[0-9a-fA-F]{32}$")
_HEX16_RE = re.compile(r"^[0-9a-fA-F]{16}$")


def _sha256_hex(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def run_id_to_trace_id(run_id: str) -> str:
    """Derives a 32-hex OTLP traceId matching `fm-core::otlp::trace_id_to_uuid`."""
    compact = run_id.strip().replace("-", "")
    if _HEX32_RE.match(compact):
        return compact.lower()
    return _sha256_hex(run_id)[:32]


def _span_id_to_hex16(span_id: str) -> str:
    compact = span_id.strip().replace("-", "")
    if _HEX16_RE.match(compact):
        return compact.lower()
    return _sha256_hex(span_id)[:16]


def iso_to_unix_nano_string(iso: str) -> str:
    """Converts an ISO-8601 UTC timestamp string into a decimal Unix-nanosecond string."""
    raw = iso.strip()
    if raw.endswith("Z"):
        raw = raw[:-1] + "+00:00"
    try:
        dt = datetime.fromisoformat(raw)
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=timezone.utc)
        epoch_ns = int(dt.timestamp() * 1_000_000_000)
        return str(epoch_ns)
    except ValueError:
        return str(int(datetime.now(timezone.utc).timestamp() * 1_000_000_000))


def _to_otlp_any_value(value: Any) -> Dict[str, Any]:
    if value is None:
        return {}
    if isinstance(value, bool):
        return {"boolValue": value}
    if isinstance(value, int):
        return {"intValue": str(value)}
    if isinstance(value, float):
        return {"doubleValue": value}
    if isinstance(value, str):
        return {"stringValue": value}
    if isinstance(value, (list, tuple)):
        return {"arrayValue": {"values": [_to_otlp_any_value(v) for v in value]}}
    if isinstance(value, dict):
        return {
            "kvlistValue": {
                "values": [
                    {"key": str(k), "value": _to_otlp_any_value(v)}
                    for k, v in value.items()
                    if v is not None
                ]
            }
        }
    return {"stringValue": str(value)}


def _to_payload_attr(value: Any) -> Dict[str, Any]:
    if value is None:
        return {}
    if isinstance(value, str):
        return {"stringValue": value}
    return {"stringValue": json.dumps(value, separators=(",", ":"), default=str)}


def _kv(key: str, value: Any) -> Dict[str, Any]:
    return {"key": key, "value": _to_otlp_any_value(value)}


def _span_kind_to_otlp(kind: str) -> int:
    if kind in ("tool", "http", "llm"):
        return 3  # SPAN_KIND_CLIENT
    return 1  # SPAN_KIND_INTERNAL


def encode_run_to_otlp(run: Dict[str, Any]) -> Dict[str, Any]:
    """Encodes a FailureMode run dict into an OTLP/HTTP JSON `ExportTraceServiceRequest`."""
    run_id = str(run.get("id") or "")
    trace_id = run_id_to_trace_id(run_id)
    identity = run.get("identity") or {}

    resource_attrs: List[Dict[str, Any]] = [
        _kv("service.name", identity.get("agent_id", "unknown-agent")),
        _kv("service.namespace", identity.get("department_id", "local")),
        _kv("failuremode.department_id", identity.get("department_id", "local")),
        _kv("failuremode.user_id", identity.get("user_id", "local-user")),
        _kv("failuremode.host_id", identity.get("host_id", "local-host")),
        _kv("failuremode.agent_id", identity.get("agent_id", "unknown-agent")),
        _kv("failuremode.deployment_mode", identity.get("deployment_mode", "local")),
    ]
    if identity.get("agent_version"):
        resource_attrs.append(_kv("service.version", identity["agent_version"]))
    if identity.get("model"):
        resource_attrs.append(_kv("gen_ai.request.model", identity["model"]))

    run_attrs = run.get("attributes") or {}
    for k, v in run_attrs.items():
        if k == "failuremode.edge_redaction" and isinstance(v, dict):
            resource_attrs.append(_kv(k, v))
        elif v is not None:
            resource_attrs.append(_kv(k, v))

    root_span_id = _span_id_to_hex16(f"root-{run_id}")
    root_attrs: List[Dict[str, Any]] = [
        _kv("gen_ai.operation.name", "invoke_agent"),
        _kv("failuremode.run_status", run.get("status", "ok")),
    ]
    if identity.get("model"):
        root_attrs.append(_kv("gen_ai.request.model", identity["model"]))
    if run.get("mission_override"):
        root_attrs.append(_kv("failuremode.mission", run["mission_override"]))
    if run.get("final_output") is not None:
        root_attrs.append(
            {"key": "failuremode.final_output", "value": _to_payload_attr(run["final_output"])}
        )
    if run.get("output_item_count") is not None:
        root_attrs.append(_kv("failuremode.output_item_count", int(run["output_item_count"])))

    child_spans = run.get("spans") or []
    any_child_tokens = any(
        any(tk in (sp.get("attributes") or {}) for tk in _TOKEN_USAGE_ATTR_KEYS)
        for sp in child_spans
    )
    if not any_child_tokens and run.get("token_count") is not None:
        root_attrs.append(_kv("gen_ai.usage.output_tokens", int(run["token_count"])))

    run_status = run.get("status", "ok")
    otlp_spans: List[Dict[str, Any]] = [
        {
            "traceId": trace_id,
            "spanId": root_span_id,
            "name": f"agent.{identity.get('agent_id', 'run')}",
            "kind": 1,
            "startTimeUnixNano": iso_to_unix_nano_string(str(run.get("started_at", ""))),
            "endTimeUnixNano": iso_to_unix_nano_string(str(run.get("ended_at", ""))),
            "attributes": root_attrs,
            "status": {"code": 2 if run_status != "ok" else 1},
        }
    ]

    for sp in child_spans:
        sp_id = _span_id_to_hex16(str(sp.get("id", "")))
        parent_raw = sp.get("parent_id")
        parent_id = _span_id_to_hex16(str(parent_raw)) if parent_raw else root_span_id
        sp_kind = str(sp.get("kind", "internal"))

        attrs_list: List[Dict[str, Any]] = []
        raw_attrs: Dict[str, Any] = dict(sp.get("attributes") or {})
        if sp_kind == "tool" and "gen_ai.tool.name" not in raw_attrs:
            attrs_list.append(_kv("gen_ai.tool.name", sp.get("name", "tool")))
        for k, v in raw_attrs.items():
            if v is not None:
                attrs_list.append(_kv(k, v))

        if sp.get("input") is not None:
            key = "gen_ai.tool.call.arguments" if sp_kind == "tool" else "failuremode.input"
            attrs_list.append({"key": key, "value": _to_payload_attr(sp["input"])})
        if sp.get("output") is not None:
            key = "gen_ai.tool.call.result" if sp_kind == "tool" else "failuremode.output"
            attrs_list.append({"key": key, "value": _to_payload_attr(sp["output"])})

        err: Optional[Dict[str, Any]] = sp.get("error")
        if err:
            if err.get("http_status") is not None:
                attrs_list.append(_kv("http.response.status_code", int(err["http_status"])))
            if err.get("code"):
                attrs_list.append(_kv("error.code", str(err["code"])))

        sp_status = sp.get("status", "ok")
        status_obj: Dict[str, Any]
        if sp_status == "error" or err:
            status_obj = {"code": 2}
            if err and err.get("message"):
                status_obj["message"] = str(err["message"])
        else:
            status_obj = {"code": 1}

        otlp_spans.append(
            {
                "traceId": trace_id,
                "spanId": sp_id,
                "parentSpanId": parent_id,
                "name": str(sp.get("name", "span")),
                "kind": _span_kind_to_otlp(sp_kind),
                "startTimeUnixNano": iso_to_unix_nano_string(str(sp.get("started_at", ""))),
                "endTimeUnixNano": iso_to_unix_nano_string(str(sp.get("ended_at", ""))),
                "attributes": attrs_list,
                "status": status_obj,
            }
        )

    return {
        "resourceSpans": [
            {
                "resource": {"attributes": resource_attrs},
                "scopeSpans": [
                    {
                        "scope": {
                            "name": SDK_SCOPE_NAME,
                            "version": SDK_SCOPE_VERSION,
                        },
                        "spans": otlp_spans,
                    }
                ],
            }
        ]
    }
