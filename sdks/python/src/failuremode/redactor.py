"""Edge Pre-Redaction engine (`EdgeRedactor`) for the FailureMode Python SDK.

Scrubs crypto private keys, BIP-39 seed phrases, URL credentials, tokens, API keys, values under
secret-sounding field names, and personal data BEFORE payloads leave the Python process
(`stage = "edge"`).

The rules are a port of the Rust scrubber (`fm-redact`), so a value scrubbed here comes out the
same as it would from the FailureMode server. `sdks/fixtures/redaction_parity.json` holds the
cases all three scrubbers must agree on.
"""

from __future__ import annotations

import copy
import re
from dataclasses import dataclass
from typing import Any, Dict, Iterable, List, Optional, Sequence, Set, Tuple

from ._scrub_core import (
    PLACEHOLDER_ADDRESS,
    PLACEHOLDER_API_KEY,
    PLACEHOLDER_BASIC_AUTH,
    PLACEHOLDER_BEARER_TOKEN,
    PLACEHOLDER_BTC_WIF_KEY,
    PLACEHOLDER_CREDIT_CARD,
    PLACEHOLDER_EMAIL,
    PLACEHOLDER_ENCODED_SECRET,
    PLACEHOLDER_EVM_PRIVKEY,
    PLACEHOLDER_HD_WALLET_KEY,
    PLACEHOLDER_IBAN,
    PLACEHOLDER_JWT,
    PLACEHOLDER_PEM_PRIVKEY,
    PLACEHOLDER_PHONE,
    PLACEHOLDER_RPC_KEY,
    PLACEHOLDER_SENSITIVE_FIELD,
    PLACEHOLDER_SOLANA_PRIVKEY,
    PLACEHOLDER_SSN,
    PLACEHOLDER_URL_CREDENTIALS,
    PLACEHOLDER_USER,
    Summary,
)
from ._scrub_engine import DEFAULT_SENSITIVE_FIELD_NAMES, Engine, JsonPathRule
from .bip39 import PLACEHOLDER_SEED_PHRASE

__all__ = [
    "DEFAULT_SENSITIVE_FIELD_NAMES",
    "CustomRedactionRule",
    "EdgeRedactor",
    "PLACEHOLDER_ADDRESS",
    "PLACEHOLDER_API_KEY",
    "PLACEHOLDER_BASIC_AUTH",
    "PLACEHOLDER_BEARER_TOKEN",
    "PLACEHOLDER_BTC_WIF_KEY",
    "PLACEHOLDER_CREDIT_CARD",
    "PLACEHOLDER_EMAIL",
    "PLACEHOLDER_ENCODED_SECRET",
    "PLACEHOLDER_EVM_PRIVKEY",
    "PLACEHOLDER_HD_WALLET_KEY",
    "PLACEHOLDER_IBAN",
    "PLACEHOLDER_JWT",
    "PLACEHOLDER_PEM_PRIVKEY",
    "PLACEHOLDER_PHONE",
    "PLACEHOLDER_RPC_KEY",
    "PLACEHOLDER_SEED_PHRASE",
    "PLACEHOLDER_SENSITIVE_FIELD",
    "PLACEHOLDER_SOLANA_PRIVKEY",
    "PLACEHOLDER_SSN",
    "PLACEHOLDER_URL_CREDENTIALS",
    "PLACEHOLDER_USER",
]

# The run identity fields that hold free text, in the order the Rust scrubber reads them.
_IDENTITY_USERINFO_RE = re.compile(
    r"^([^\s:@/]+):([^\s@]+)@([A-Za-z0-9.-]+(?::\d+)?(?:/\S*)?)$", re.ASCII
)
_IDENTITY_FIELDS = ("department_id", "user_id", "host_id", "agent_id", "agent_version", "model")


@dataclass(frozen=True)
class CustomRedactionRule:
    """User-supplied regex redaction rule. Every match is replaced with `placeholder`
    (by default `[REDACTED:<NAME>]`) and counted under `name`."""

    name: str
    pattern: str
    placeholder: Optional[str] = None


class EdgeRedactor:
    """Scrubs secrets and PII at the Python capture edge before leaving the process."""

    def __init__(
        self,
        *,
        stage: str = "edge",
        sensitive_field_names: Optional[Iterable[str]] = None,
        custom_rules: Optional[Sequence[CustomRedactionRule]] = None,
        json_path_rules: Optional[Sequence[Tuple[str, str]]] = None,
    ) -> None:
        """`sensitive_field_names` are added to the built-in list: a value under one of these
        names is always scrubbed. `json_path_rules` are `(path, placeholder)` pairs such as
        `("wallet.seed", "[REDACTED:SEED]")`; `*` stands for one segment and `**` for any
        number of them."""
        self.stage = stage
        names: List[str] = list(DEFAULT_SENSITIVE_FIELD_NAMES)
        names.extend(sensitive_field_names or ())
        compiled: List[Tuple[str, "re.Pattern[str]", str]] = []
        for rule in custom_rules or ():
            placeholder = rule.placeholder or f"[REDACTED:{rule.name.upper()}]"
            compiled.append((rule.name, re.compile(rule.pattern), placeholder))
        paths = [JsonPathRule(path, placeholder) for path, placeholder in json_path_rules or ()]
        self._engine = Engine(names, compiled, paths)

    def scrub_str(
        self,
        text: str,
        *,
        key_hint: Optional[str] = None,
    ) -> Tuple[str, int, Set[str]]:
        """Scrubs secrets from a string, returning `(scrubbed_text, count, categories)`.

        With `key_hint`, the string is scrubbed as the value of a JSON field of that name, so the
        name counts too (`password`, `api_key`, ...)."""
        if not isinstance(text, str) or not text:
            return text, 0, set()
        scrubbed, count, categories = self.scrub_value(text, key_hint=key_hint)
        return scrubbed, count, categories

    def scrub_value(
        self,
        value: Any,
        *,
        key_hint: Optional[str] = None,
        depth: int = 0,
    ) -> Tuple[Any, int, Set[str]]:
        """Recursively scrubs dicts, lists, strings, and values under secret field names,
        returning `(scrubbed_value, count, categories)`. The input is not changed."""
        summary = Summary()
        engine = self._engine
        if key_hint is not None:
            scrubbed = engine.scrub_json_value({key_hint: value}, [], summary, depth)
            result = next(iter(scrubbed.values()))
        else:
            result = engine.scrub_json_value(value, [], summary, depth)
        return result, summary.count, set(summary.categories)

    def scrub_run(self, run: Dict[str, Any]) -> Tuple[Dict[str, Any], Dict[str, Any]]:
        """Deep-copies and scrubs a FailureMode run dict, attaching `failuremode.edge_redaction`.

        Every field a user or an agent can fill goes through the same pass, as in the Rust
        `Redactor::scrub`: the identity fields, each span's name, input, output, attributes and
        error, the final output, the run attributes and the mission override."""
        cloned = copy.deepcopy(run)
        engine = self._engine
        summary = Summary()

        def text(value: Any) -> Any:
            return engine.scrub_text(value, summary) if isinstance(value, str) else value

        def attributes(value: Any) -> Any:
            if isinstance(value, dict):
                return engine.scrub_json_value(value, [], summary)
            return value

        def identity_text(value: Any) -> Any:
            # A value that is only who someone is (an email address or a phone number used as
            # a user id) is kept, because the hub attributes runs by it. A credential in an
            # identity field is still scrubbed.
            if not isinstance(value, str):
                return value
            # `user:password@host` with no scheme in front reads to the general pass as a
            # name and an email address, so it is handled here.
            userinfo = _IDENTITY_USERINFO_RE.match(value)
            if userinfo and any(
                c.isdigit() or not (c.isalpha() or c in "._-+") for c in userinfo.group(2)
            ):
                summary.hit("URL_CREDENTIALS", 1)
                return f"{userinfo.group(1)}:[REDACTED:URL_CREDENTIALS]@{userinfo.group(3)}"
            found = Summary()
            scrubbed = engine.scrub_text(value, found)
            if found.count == 0 or all(c in ("EMAIL", "PHONE") for c in found.categories):
                return value
            for category in found.categories:
                summary.hit(category, 0)
                if category not in summary.categories:
                    summary.categories.append(category)
            summary.count += found.count
            return scrubbed

        identity = cloned.get("identity")
        if isinstance(identity, dict):
            for field in _IDENTITY_FIELDS:
                if field in identity:
                    identity[field] = identity_text(identity[field])

        scrubbed_spans = []
        for span in cloned.get("spans") or []:
            if isinstance(span, dict):
                if "name" in span:
                    span["name"] = text(span["name"])
                for field in ("input", "output"):
                    if span.get(field) is not None:
                        span[field] = engine.scrub_json_value(span[field], [], summary)
                if "attributes" in span:
                    span["attributes"] = attributes(span["attributes"])
                error = span.get("error")
                if isinstance(error, dict):
                    if "message" in error:
                        error["message"] = text(error["message"])
                    if "code" in error:
                        error["code"] = text(error["code"])
            scrubbed_spans.append(span)
        cloned["spans"] = scrubbed_spans

        if cloned.get("final_output") is not None:
            cloned["final_output"] = engine.scrub_json_value(cloned["final_output"], [], summary)

        if isinstance(cloned.get("attributes"), dict):
            cloned["attributes"] = attributes(cloned["attributes"])
        else:
            cloned["attributes"] = {}

        if "mission_override" in cloned:
            cloned["mission_override"] = text(cloned["mission_override"])

        result = {
            "secrets_scrubbed": summary.count,
            "categories": list(summary.categories),
            "stages": [self.stage] if self.stage else [],
        }
        cloned["attributes"]["failuremode.edge_redaction"] = result
        return cloned, result
