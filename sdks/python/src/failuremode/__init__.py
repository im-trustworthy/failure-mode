"""FailureMode Python SDK: silent failure detection for AI agents, with edge redaction and no dependencies."""

from .bip39 import BIP39_ENGLISH_WORDS, PLACEHOLDER_SEED_PHRASE, redact_bip39_phrases
from .caveat import format_operator_caveat
from .client import (
    FailureModeClient,
    FailureModeError,
    RunTracker,
    SpanHandle,
    resolve_target,
)
from .langchain import FailureModeLangChainCallback
from .otlp import encode_run_to_otlp, iso_to_unix_nano_string, run_id_to_trace_id
from .redactor import (
    DEFAULT_SENSITIVE_FIELD_NAMES,
    PLACEHOLDER_API_KEY,
    PLACEHOLDER_BEARER_TOKEN,
    PLACEHOLDER_BTC_WIF_KEY,
    PLACEHOLDER_CREDIT_CARD,
    PLACEHOLDER_EMAIL,
    PLACEHOLDER_EVM_PRIVKEY,
    PLACEHOLDER_JWT,
    PLACEHOLDER_PEM_PRIVKEY,
    PLACEHOLDER_RPC_KEY,
    PLACEHOLDER_SENSITIVE_FIELD,
    PLACEHOLDER_SOLANA_PRIVKEY,
    PLACEHOLDER_SSN,
    PLACEHOLDER_URL_CREDENTIALS,
    CustomRedactionRule,
    EdgeRedactor,
)

__version__ = "0.1.0"

__all__ = [
    "__version__",
    "BIP39_ENGLISH_WORDS",
    "CustomRedactionRule",
    "DEFAULT_SENSITIVE_FIELD_NAMES",
    "EdgeRedactor",
    "FailureModeClient",
    "FailureModeError",
    "FailureModeLangChainCallback",
    "PLACEHOLDER_API_KEY",
    "PLACEHOLDER_BEARER_TOKEN",
    "PLACEHOLDER_BTC_WIF_KEY",
    "PLACEHOLDER_CREDIT_CARD",
    "PLACEHOLDER_EMAIL",
    "PLACEHOLDER_EVM_PRIVKEY",
    "PLACEHOLDER_JWT",
    "PLACEHOLDER_PEM_PRIVKEY",
    "PLACEHOLDER_RPC_KEY",
    "PLACEHOLDER_SEED_PHRASE",
    "PLACEHOLDER_SENSITIVE_FIELD",
    "PLACEHOLDER_SOLANA_PRIVKEY",
    "PLACEHOLDER_SSN",
    "PLACEHOLDER_URL_CREDENTIALS",
    "RunTracker",
    "SpanHandle",
    "encode_run_to_otlp",
    "format_operator_caveat",
    "iso_to_unix_nano_string",
    "redact_bip39_phrases",
    "resolve_target",
    "run_id_to_trace_id",
]
