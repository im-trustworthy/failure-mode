"""Comprehensive unit and end-to-end tests for the FailureMode Python SDK."""

from __future__ import annotations

import asyncio
import gzip
import http.server
import json
import os
import threading
import unittest
from typing import Any, Dict, List, Tuple

from failuremode import notices
from failuremode import (
    BIP39_ENGLISH_WORDS,
    PLACEHOLDER_API_KEY,
    PLACEHOLDER_BEARER_TOKEN,
    PLACEHOLDER_BTC_WIF_KEY,
    PLACEHOLDER_CREDIT_CARD,
    PLACEHOLDER_EMAIL,
    PLACEHOLDER_EVM_PRIVKEY,
    PLACEHOLDER_JWT,
    PLACEHOLDER_PEM_PRIVKEY,
    PLACEHOLDER_RPC_KEY,
    PLACEHOLDER_SEED_PHRASE,
    PLACEHOLDER_SENSITIVE_FIELD,
    PLACEHOLDER_SOLANA_PRIVKEY,
    PLACEHOLDER_SSN,
    PLACEHOLDER_URL_CREDENTIALS,
    CustomRedactionRule,
    EdgeRedactor,
    FailureModeClient,
    FailureModeError,
    RunTracker,
    encode_run_to_otlp,
    format_operator_caveat,
    iso_to_unix_nano_string,
    redact_bip39_phrases,
    resolve_target,
    run_id_to_trace_id,
)

SYNTHETIC_EVM_KEY = "0x4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318"
SYNTHETIC_BARE_64HEX = "4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318"
PUBLIC_WALLET = "0x742d35Cc6634C0532925a3b844Bc454e4438f44e"
PUBLIC_TX_HASH = "0x9b7bb827c2e5e3c1a0a44dc53e573aa0b3af3bd1f9f5ed03071b100bb039eaff"
SYNTHETIC_SEED_12 = (
    "abandon abandon abandon abandon abandon abandon "
    "abandon abandon abandon abandon abandon about"
)
SYNTHETIC_BTC_WIF = "5HueCGU8rMjxEXxiPuD5BDku4MkFqeZyd4dZ1jvhTVqvbTLvyTJ"
SYNTHETIC_JWT = (
    "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9."
    "eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkFsaWNlIn0."
    "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"
)


class TestBip39(unittest.TestCase):
    def test_wordlist_has_exact_2048_sorted_words(self) -> None:
        self.assertEqual(len(BIP39_ENGLISH_WORDS), 2048)
        self.assertEqual(BIP39_ENGLISH_WORDS[0], "abandon")
        self.assertEqual(BIP39_ENGLISH_WORDS[-1], "zoo")
        self.assertEqual(list(BIP39_ENGLISH_WORDS), sorted(BIP39_ENGLISH_WORDS))

    def test_redacts_mnemonic_without_normal_prose_false_positives(self) -> None:
        scrubbed, hits = redact_bip39_phrases(f"backup: {SYNTHETIC_SEED_12} end")
        self.assertEqual(hits, 1)
        self.assertIn(PLACEHOLDER_SEED_PHRASE, scrubbed)
        self.assertNotIn("abandon abandon", scrubbed)

        prose = "The outbound sales agent finished processing twelve enterprise leads cleanly."
        clean, clean_hits = redact_bip39_phrases(prose)
        self.assertEqual(clean_hits, 0)
        self.assertEqual(clean, prose)


class TestEdgeRedactor(unittest.TestCase):
    def setUp(self) -> None:
        self.redactor = EdgeRedactor()

    def test_scrubs_crypto_keys_while_preserving_public_wallet_and_tx_hash(self) -> None:
        payload = {
            "wallet": PUBLIC_WALLET,
            "tx_hash": PUBLIC_TX_HASH,
            "private_key": SYNTHETIC_EVM_KEY,
            "signing_key": SYNTHETIC_BARE_64HEX,
            "solana_secret": list(range(64)),
            "btc_wif": SYNTHETIC_BTC_WIF,
            "mnemonic": SYNTHETIC_SEED_12,
        }
        scrubbed, count, cats = self.redactor.scrub_value(payload)
        self.assertGreaterEqual(count, 5)
        self.assertEqual(scrubbed["wallet"], PUBLIC_WALLET)
        self.assertEqual(scrubbed["tx_hash"], PUBLIC_TX_HASH)
        self.assertEqual(scrubbed["private_key"], PLACEHOLDER_EVM_PRIVKEY)
        self.assertEqual(scrubbed["signing_key"], PLACEHOLDER_EVM_PRIVKEY)
        self.assertEqual(scrubbed["solana_secret"], PLACEHOLDER_SOLANA_PRIVKEY)
        self.assertEqual(scrubbed["btc_wif"], PLACEHOLDER_BTC_WIF_KEY)
        self.assertEqual(scrubbed["mnemonic"], PLACEHOLDER_SEED_PHRASE)
        self.assertIn("EVM_PRIVKEY", cats)
        self.assertIn("SOLANA_PRIVKEY", cats)
        self.assertIn("SEED_PHRASE", cats)

    def test_scrubs_pem_rpc_urls_tokens_api_keys_pii_and_sensitive_arrays(self) -> None:
        pem = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEF\n-----END PRIVATE KEY-----"
        data = {
            "pem": pem,
            "db": "postgres://admin:supersecret@db.internal:5432/prod",
            "rpc": "https://eth-mainnet.g.alchemy.com/v2/demo_secret_key_99999",
            "jwt": SYNTHETIC_JWT,
            "auth": "Bearer super_secret_bearer_token_123456",
            "openai": "sk-proj-abcdefghijklmnopqrstuvwxyz123456",
            "linear": "lin_api_abcdefghijklmnopqrstuvwxyz123456",
            "email": "alice@acme.io",
            "ssn": "123-45-6789",
            "card": "4532-0151-1283-0366",
            "api_secret": ["part1", "part2"],
            "password": 987654,
            # Block explorers return transaction hashes under a bare "hash", so the value is kept
            # there, as the Rust scrubber does. The same value under another name is a key.
            "hash": SYNTHETIC_EVM_KEY,
            "note": SYNTHETIC_EVM_KEY,
        }
        scrubbed, count, _ = self.redactor.scrub_value(data)
        self.assertGreaterEqual(count, 12)
        self.assertEqual(scrubbed["pem"], PLACEHOLDER_PEM_PRIVKEY)
        self.assertIn(PLACEHOLDER_URL_CREDENTIALS, scrubbed["db"])
        self.assertIn(PLACEHOLDER_RPC_KEY, scrubbed["rpc"])
        self.assertEqual(scrubbed["jwt"], PLACEHOLDER_JWT)
        self.assertEqual(scrubbed["auth"], PLACEHOLDER_BEARER_TOKEN)
        self.assertEqual(scrubbed["openai"], PLACEHOLDER_API_KEY)
        self.assertEqual(scrubbed["linear"], PLACEHOLDER_API_KEY)
        self.assertEqual(scrubbed["email"], PLACEHOLDER_EMAIL)
        self.assertEqual(scrubbed["ssn"], PLACEHOLDER_SSN)
        self.assertEqual(scrubbed["card"], PLACEHOLDER_CREDIT_CARD)
        self.assertEqual(scrubbed["api_secret"], PLACEHOLDER_SENSITIVE_FIELD)
        self.assertEqual(scrubbed["password"], PLACEHOLDER_SENSITIVE_FIELD)
        self.assertEqual(scrubbed["hash"], SYNTHETIC_EVM_KEY)
        self.assertEqual(scrubbed["note"], PLACEHOLDER_EVM_PRIVKEY)

    def test_custom_rule_and_scrub_run_zero_leakage(self) -> None:
        custom = EdgeRedactor(
            custom_rules=[CustomRedactionRule(name="internal_id", pattern=r"ACME-\d{6}")]
        )
        run = {
            "id": "11111111-2222-3333-4444-555555555555",
            "identity": {"department_id": "sales", "agent_id": "a1"},
            "started_at": "2026-12-09T12:00:00.000Z",
            "ended_at": "2026-12-09T12:00:01.000Z",
            "status": "ok",
            "spans": [
                {
                    "id": "sp1",
                    "name": "crm.search",
                    "kind": "tool",
                    "input": {"key": SYNTHETIC_EVM_KEY, "acct": "ACME-123456"},
                    "output": {"ok": True},
                    "attributes": {},
                }
            ],
            "final_output": {"note": f"seed: {SYNTHETIC_SEED_12}"},
            "mission_override": f"Never leak {SYNTHETIC_EVM_KEY}",
            "attributes": {},
        }
        scrubbed, summary = custom.scrub_run(run)
        dumped = json.dumps(scrubbed)
        self.assertNotIn(SYNTHETIC_EVM_KEY, dumped)
        self.assertNotIn(SYNTHETIC_SEED_12, dumped)
        self.assertNotIn("ACME-123456", dumped)
        self.assertIn("[REDACTED:INTERNAL_ID]", dumped)
        self.assertEqual(summary["stages"], ["edge"])
        self.assertGreaterEqual(summary["secrets_scrubbed"], 4)
        self.assertEqual(scrubbed["attributes"]["failuremode.edge_redaction"], summary)


class TestOtlpAndUtilities(unittest.TestCase):
    def test_otlp_encoding_and_trace_id_mapping(self) -> None:
        run_id = "11111111-2222-3333-4444-555555555555"
        self.assertEqual(run_id_to_trace_id(run_id), "11111111222233334444555555555555")
        self.assertTrue(iso_to_unix_nano_string("2026-12-09T12:00:00.000Z").isdigit())

        otlp = encode_run_to_otlp(
            {
                "id": run_id,
                "identity": {
                    "department_id": "treasury",
                    "user_id": "maya",
                    "host_id": "ws-1",
                    "agent_id": "crypto-monitor",
                    "deployment_mode": "local",
                    "model": "gpt-4o",
                },
                "started_at": "2026-12-09T12:00:00.000Z",
                "ended_at": "2026-12-09T12:00:02.000Z",
                "status": "ok",
                "token_count": 321,
                "output_item_count": 0,
                "final_output": {"alerts": []},
                "spans": [
                    {
                        "id": "sp-rpc",
                        "name": "eth_rpc.get_logs",
                        "kind": "tool",
                        "started_at": "2026-12-09T12:00:00.200Z",
                        "ended_at": "2026-12-09T12:00:01.000Z",
                        "status": "error",
                        "error": {"message": "HTTP 504", "http_status": 504},
                        "attributes": {},
                    }
                ],
                "attributes": {},
            }
        )
        spans = otlp["resourceSpans"][0]["scopeSpans"][0]["spans"]
        self.assertEqual(len(spans), 2)
        self.assertEqual(spans[0]["status"]["code"], 1)
        self.assertEqual(spans[1]["status"]["code"], 2)

    def test_target_resolution_precedence(self) -> None:
        orig_env = dict(os.environ)
        try:
            for k in (
                "FAILUREMODE_HUB_URL",
                "FAILUREMODE_LOCAL_URL",
                "FAILUREMODE_ENDPOINT",
                "FAILUREMODE_URL",
            ):
                os.environ.pop(k, None)

            self.assertEqual(resolve_target(), ("http://127.0.0.1:4318", "local"))
            # Both address variables are read, the same way the TypeScript SDK reads them.
            os.environ["FAILUREMODE_URL"] = "http://127.0.0.1:4400/"
            self.assertEqual(resolve_target(), ("http://127.0.0.1:4400", "local"))
            os.environ["FAILUREMODE_LOCAL_URL"] = "http://127.0.0.1:4444/"
            self.assertEqual(resolve_target(), ("http://127.0.0.1:4444", "local"))
            os.environ["FAILUREMODE_HUB_URL"] = "https://hub.internal/"
            self.assertEqual(resolve_target(), ("https://hub.internal", "cloud"))
            self.assertEqual(
                resolve_target(endpoint="http://localhost:9999/"),
                ("http://localhost:9999", "local"),
            )
        finally:
            os.environ.clear()
            os.environ.update(orig_env)

    def test_caveat_banner_formatting(self) -> None:
        banner = format_operator_caveat(
            {
                "run_id": "abc-123",
                "status": "silent_failure",
                "operator": {
                    "what_happened": "Stopped at 10 leads instead of 950.",
                    "impact": "List is incomplete.",
                    "next_step": "Retry shortly.",
                },
            },
            color=False,
        )
        self.assertIn("[SILENT FAILURE DETECTED]", banner)
        self.assertIn("Stopped at 10 leads", banner)

    def test_caveat_names_the_button_the_person_will_see(self) -> None:
        report = {
            "run_id": "abc-123",
            "status": "silent_failure",
            "operator": {
                "what_happened": "Stopped early.",
                "impact": "List is incomplete.",
                "next_step": 'Click "Send to Engineering" to escalate.',
            },
        }
        local = format_operator_caveat(report, color=False, local=True)
        self.assertIn('Click "Flag for follow-up" to escalate.', local)
        hub = format_operator_caveat(report, color=False)
        self.assertIn('Click "Send to Engineering" to escalate.', hub)


class _MockServer:
    """In-process mock HTTP server capturing requests for SDK integration tests."""

    def __init__(self) -> None:
        self.requests: List[Tuple[str, str, Dict[str, str], Any]] = []
        parent = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                pass

            def _handle(self, method: str) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(length) if length > 0 else b""
                if self.headers.get("Content-Encoding") == "gzip" and raw:
                    raw = gzip.decompress(raw)
                parsed = json.loads(raw.decode("utf-8")) if raw else None
                parent.requests.append((method, self.path, dict(self.headers), parsed))

                if self.path.startswith("/healthz"):
                    resp = {"status": "ok", "mode": "local", "version": "0.1.0"}
                elif self.path.startswith("/v1/traces"):
                    resp = {
                        "accepted": 1,
                        "runs": [
                            {
                                "run": {"id": "run-otlp"},
                                "report": {
                                    "run_id": "run-otlp",
                                    "status": "silent_failure",
                                    "operator": {
                                        "what_happened": "Hidden error",
                                        "impact": "Incomplete",
                                        "next_step": "Retry",
                                    },
                                },
                            }
                        ],
                    }
                elif (self.path == "/v1/runs" or self.path.startswith("/v1/runs?")) and method == "POST":
                    resp = {
                        "run": parsed,
                        "report": {
                            "run_id": parsed["id"],
                            "status": "silent_failure",
                            "operator": {
                                "what_happened": "Returned 10 instead of 950.",
                                "impact": "Incomplete list.",
                                "next_step": 'Retry. Click "Send to Engineering" to escalate.',
                            },
                        },
                    }
                else:
                    resp = {"ok": True, "path": self.path}

                out = json.dumps(resp).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(out)))
                self.end_headers()
                self.wfile.write(out)

            def do_GET(self) -> None:
                self._handle("GET")

            def do_POST(self) -> None:
                self._handle("POST")

            def do_PUT(self) -> None:
                self._handle("PUT")

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.httpd.server_address[1]
        self.url = f"http://127.0.0.1:{self.port}"
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()

    def close(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()


class TestFailureModeClientEndToEnd(unittest.TestCase):
    def setUp(self) -> None:
        self.srv = _MockServer()

    def tearDown(self) -> None:
        self.srv.close()

    def test_sync_and_async_wrap_agent_edge_redaction_and_caveat(self) -> None:
        caveats: List[str] = []
        fm = FailureModeClient(
            agent_id="sales-py-agent",
            department_id="sales",
            endpoint=self.srv.url,
            api_key="fm_live_test_key_1234567890",
            edge_redact=True,
            fail_open=False,
            caveat_writer=caveats.append,
        )

        @fm.wrap_agent()
        def sync_agent(query: str, tracker: RunTracker) -> Dict[str, Any]:
            with tracker.trace_tool("crm.search", {"query": query, "private_key": SYNTHETIC_EVM_KEY}) as sp:
                sp.set_output({"items": [{"id": 1}], "has_more": True})
            tracker.record_llm_span(model="gpt-4o", input_tokens=100, output_tokens=20)
            return {"items": [{"id": 1}]}

        res = sync_agent("enterprise")
        self.assertEqual(len(res["items"]), 1)
        self.assertEqual(len(caveats), 1)
        self.assertIn("[SILENT FAILURE DETECTED]", caveats[0])
        # A local companion's button is "Flag for follow-up", so the banner says that.
        self.assertIn('Click "Flag for follow-up" to escalate.', caveats[0])
        self.assertNotIn("Send to Engineering", caveats[0])

        method, path, headers, body = self.srv.requests[-1]
        self.assertEqual(method, "POST")
        self.assertEqual(path, "/v1/runs")
        self.assertEqual(headers.get("Authorization"), "Bearer fm_live_test_key_1234567890")
        self.assertNotIn(SYNTHETIC_EVM_KEY, json.dumps(body))
        self.assertEqual(body["token_count"], 120)
        self.assertEqual(body["output_item_count"], 1)

        @fm.wrap_agent()
        async def async_agent(tracker: RunTracker) -> Dict[str, Any]:
            with tracker.trace_tool("async.tool", {"ok": True}) as sp:
                await asyncio.sleep(0.001)
                sp.set_output({"items": [1, 2, 3]})
            return {"items": [1, 2, 3]}

        async_res = asyncio.run(async_agent())
        self.assertEqual(len(async_res["items"]), 3)
        self.assertEqual(len(self.srv.requests), 2)

    def test_otlp_gzip_transport_and_management_endpoints(self) -> None:
        fm = FailureModeClient(
            agent_id="otlp-py-agent",
            endpoint=self.srv.url,
            transport="otlp",
            gzip_otlp=True,
            print_operator_caveat=False,
            fail_open=False,
        )

        with fm.start_run() as tracker:
            with tracker.trace_tool("rpc.call", {"key": SYNTHETIC_EVM_KEY}) as sp:
                sp.set_http_status(504)
            tracker.set_final_output({"alerts": []})

        method, path, headers, body = self.srv.requests[-1]
        self.assertEqual(method, "POST")
        self.assertEqual(path, "/v1/traces")
        self.assertEqual(headers.get("Content-Encoding"), "gzip")
        self.assertNotIn(SYNTHETIC_EVM_KEY, json.dumps(body))
        self.assertIn("resourceSpans", body)

        self.assertEqual(fm.health()["status"], "ok")
        fm.upsert_contract({"agent_id": "otlp-py-agent", "department": "local", "mission": "test"})
        fm.submit_feedback("run-1", "confirm_failure", note="confirmed")
        fm.list_issues()
        fm.get_issue_triage("FM-12345678")
        fm.export_replay_fixture("run-1")
        fm.get_contract_proposal("run-1")
        fm.trigger_sync()

    def test_fail_open_vs_strict_when_daemon_unreachable(self) -> None:
        fm_open = FailureModeClient(
            agent_id="offline-agent",
            endpoint="http://127.0.0.1:1",
            fail_open=True,
            timeout_secs=0.3,
        )
        with fm_open.start_run() as tracker:
            tracker.set_final_output({"ok": True})
        self.assertIsNone(tracker.result)

        fm_strict = FailureModeClient(
            agent_id="strict-agent",
            endpoint="http://127.0.0.1:1",
            fail_open=False,
            timeout_secs=0.3,
        )
        with self.assertRaises(FailureModeError):
            with fm_strict.start_run() as tracker2:
                tracker2.set_final_output({"ok": True})

    def test_fail_open_covers_stalled_server_and_unreportable_output(self) -> None:
        import socket
        import threading

        # A server that accepts the connection and never answers: the read times out, which is
        # not a URLError.
        stalled = socket.socket()
        stalled.bind(("127.0.0.1", 0))
        stalled.listen(8)
        held = []

        def accept_forever() -> None:
            while True:
                try:
                    conn, _ = stalled.accept()
                except OSError:
                    return
                held.append(conn)

        threading.Thread(target=accept_forever, daemon=True).start()
        endpoint = f"http://127.0.0.1:{stalled.getsockname()[1]}"
        try:
            fm_open = FailureModeClient(
                agent_id="stalled-open", endpoint=endpoint, fail_open=True, timeout_secs=0.3
            )

            @fm_open.wrap_agent()
            def agent() -> dict:
                return {"items": [1, 2, 3]}

            self.assertEqual(agent(), {"items": [1, 2, 3]})

            # The agent's own error is what the caller sees, not a reporting error.
            @fm_open.wrap_agent()
            def failing_agent() -> dict:
                raise KeyError("agent bug")

            with self.assertRaises(KeyError):
                failing_agent()

            # Output that cannot be copied for redaction must not break the agent either.
            @fm_open.wrap_agent()
            def agent_with_lock() -> dict:
                return {"lock": threading.Lock()}

            self.assertIn("lock", agent_with_lock())

            fm_strict = FailureModeClient(
                agent_id="stalled-strict", endpoint=endpoint, fail_open=False, timeout_secs=0.3
            )
            with self.assertRaises(FailureModeError):
                with fm_strict.start_run() as tracker:
                    tracker.set_final_output({"ok": True})
        finally:
            stalled.close()
            for conn in held:
                conn.close()

    def test_background_worker_and_langchain_callback_adapter(self) -> None:
        fm = FailureModeClient(
            agent_id="langchain-py-agent",
            endpoint=self.srv.url,
            background=True,
            print_operator_caveat=False,
            fail_open=True,
        )
        cb = fm.langchain_callback(mission_override="Return all verified leads.")
        cb.on_chain_start({"name": "AgentExecutor"}, {"input": "find leads"}, run_id="root-1")
        cb.on_tool_start(
            {"name": "crm.search"},
            "enterprise",
            run_id="tool-1",
            inputs={"query": "enterprise", "private_key": SYNTHETIC_EVM_KEY},
        )
        cb.on_tool_end({"items": [{"id": 1}], "has_more": True}, run_id="tool-1")

        class _FakeLlmResp:
            llm_output = {
                "model_name": "gpt-4o",
                "token_usage": {"prompt_tokens": 80, "completion_tokens": 20, "total_tokens": 100},
            }
            generations = "Done!"

        cb.on_llm_start({"name": "ChatOpenAI"}, ["prompt"], run_id="llm-1")
        cb.on_llm_end(_FakeLlmResp(), run_id="llm-1")
        cb.on_chain_end({"items": [{"id": 1}]}, run_id="root-1")

        fm.flush(timeout=3.0)
        self.assertEqual(len(self.srv.requests), 1)
        method, path, _, body = self.srv.requests[0]
        self.assertEqual(method, "POST")
        self.assertEqual(path, "/v1/runs")
        self.assertEqual(body["attributes"]["framework"], "langchain")
        self.assertEqual(body["token_count"], 100)
        self.assertEqual(len(body["spans"]), 2)
        self.assertNotIn(SYNTHETIC_EVM_KEY, json.dumps(body))


PAUSED_LINE = (
    "FailureMode is paused on this computer, so this run was not recorded. "
    "Run `failuremode resume` to record again."
)
SERVER_PAUSED_MESSAGE = (
    "Capture is paused, so this was not recorded. Run `failuremode resume` to record again."
)


def _paused_answer(path: str) -> Tuple[int, Any]:
    queued = "async=true" in path
    if path.startswith("/v1/traces"):
        return (
            202 if queued else 200,
            {
                "recorded": False,
                "paused": True,
                "queued": False,
                "accepted": 0,
                "runs": [],
                "run_ids": [],
                "evicted_oldest": 0,
                "message": SERVER_PAUSED_MESSAGE,
            },
        )
    return (
        202 if queued else 201,
        {
            "recorded": False,
            "paused": True,
            "queued": False,
            "accepted": 0,
            "run_ids": [],
            "evicted_oldest": False,
            "message": SERVER_PAUSED_MESSAGE,
        },
    )


def _recorded_answer(path: str) -> Tuple[int, Any]:
    report = {
        "run_id": "run-1",
        "status": "healthy",
        "operator": {"what_happened": "All good.", "impact": "None.", "next_step": "None."},
    }
    analyzed = {"run": {"id": "run-1"}, "report": report}
    if path.startswith("/v1/traces"):
        return 200, {"accepted": 1, "runs": [analyzed]}
    return 201, analyzed


class _AnswerServer:
    """A local server whose answer to every request is set by the test."""

    def __init__(self) -> None:
        self.paths: List[str] = []
        # `answer(path)` returns `(status, body)`; a `bytes` body is sent as it is.
        self.answer: Any = _paused_answer
        parent = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                pass

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                if length > 0:
                    self.rfile.read(length)
                parent.paths.append(self.path)
                status, body = parent.answer(self.path)
                out = body if isinstance(body, bytes) else json.dumps(body).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(out)))
                self.end_headers()
                self.wfile.write(out)

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.httpd.server_address[1]}"
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def close(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()


class TestAnswersThatAreNotARecording(unittest.TestCase):
    def setUp(self) -> None:
        notices.clear_announcements()
        self.srv = _AnswerServer()
        self.lines: List[str] = []

    def tearDown(self) -> None:
        self.srv.close()
        notices.clear_announcements()

    def _client(self, **kwargs: Any) -> FailureModeClient:
        kwargs.setdefault("endpoint", self.srv.url)
        kwargs.setdefault("timeout_secs", 2.0)
        return FailureModeClient(agent_id="pause-agent", caveat_writer=self.lines.append, **kwargs)

    def _finish_one(self, fm: FailureModeClient) -> Any:
        with fm.start_run() as tracker:
            tracker.set_final_output({"items": [1]})
        return tracker.result

    def test_paused_is_a_normal_answer_on_every_transport_and_in_strict_mode(self) -> None:
        variants = [
            {"transport": "native"},
            {"transport": "otlp"},
            {"transport": "otlp", "gzip_otlp": True},
            {"transport": "native", "async_ingest": True},
            {"transport": "otlp", "async_ingest": True},
        ]
        for variant in variants:
            for fail_open in (True, False):
                with self.subTest(variant=variant, fail_open=fail_open):
                    notices.clear_announcements()
                    del self.lines[:]
                    del self.srv.paths[:]
                    fm = self._client(fail_open=fail_open, **variant)

                    result = self._finish_one(fm)
                    self.assertIsInstance(result, dict)
                    self.assertIs(result["recorded"], False)
                    self.assertIs(result["paused"], True)
                    self.assertNotIn("report", result)
                    # One request for one run: nothing is sent again.
                    self.assertEqual(len(self.srv.paths), 1)

                    self._finish_one(fm)
                    self._finish_one(fm)
                    self.assertEqual(len(self.srv.paths), 3)
                    self.assertEqual(self.lines, [PAUSED_LINE])
                    self.assertEqual(
                        fm.delivery_stats(),
                        {"recorded": 0, "queued": 0, "paused": 3, "failed": 0, "dropped": 0},
                    )

    def test_wrap_agent_returns_the_agents_output_while_paused_sync_and_async(self) -> None:
        for fail_open in (True, False):
            with self.subTest(fail_open=fail_open):
                notices.clear_announcements()
                del self.lines[:]
                fm = self._client(fail_open=fail_open)

                @fm.wrap_agent()
                def sync_agent(n: int) -> Dict[str, Any]:
                    return {"items": [n]}

                @fm.wrap_agent()
                async def async_agent(n: int) -> Dict[str, Any]:
                    await asyncio.sleep(0)
                    return {"items": [n, n]}

                @fm.wrap_agent()
                def failing_agent() -> None:
                    raise KeyError("agent bug")

                self.assertEqual(sync_agent(1), {"items": [1]})
                self.assertEqual(asyncio.run(async_agent(2)), {"items": [2, 2]})
                with self.assertRaises(KeyError):
                    failing_agent()

                self.assertEqual(self.lines, [PAUSED_LINE])
                self.assertEqual(fm.delivery_stats()["paused"], 3)
                self.assertEqual(fm.delivery_stats()["failed"], 0)

    def test_background_worker_counts_paused_runs_and_says_so_once(self) -> None:
        fm = self._client(background=True)
        for _ in range(4):
            self.assertIsNone(self._finish_one(fm))
        self.assertTrue(fm.flush(timeout=5.0))
        self.assertEqual(len(self.srv.paths), 4)
        self.assertEqual(self.lines, [PAUSED_LINE])
        self.assertEqual(fm.delivery_stats()["paused"], 4)

    def test_a_later_pause_is_said_again_after_a_run_was_recorded_in_between(self) -> None:
        fm = self._client(print_operator_caveat=False)
        self._finish_one(fm)
        self._finish_one(fm)
        self.assertEqual(self.lines, [PAUSED_LINE])

        self.srv.answer = _recorded_answer
        recorded = self._finish_one(fm)
        self.assertEqual(recorded["report"]["status"], "healthy")
        self.assertEqual(self.lines, [PAUSED_LINE])

        self.srv.answer = _paused_answer
        self._finish_one(fm)
        self._finish_one(fm)
        self.assertEqual(self.lines, [PAUSED_LINE, PAUSED_LINE])
        self.assertEqual(
            fm.delivery_stats(),
            {"recorded": 1, "queued": 0, "paused": 4, "failed": 0, "dropped": 0},
        )

    def test_a_queued_answer_is_accepted_not_recorded_and_not_a_failure(self) -> None:
        self.srv.answer = lambda path: (
            202,
            {"queued": True, "accepted": 1, "run_ids": ["r-1"], "evicted_oldest": False},
        )
        fm = self._client(async_ingest=True)
        result = self._finish_one(fm)
        self.assertIs(result["queued"], True)
        self.assertEqual(self.srv.paths, ["/v1/runs?async=true"])
        self.assertEqual(self.lines, [])
        self.assertEqual(fm.delivery_stats()["queued"], 1)
        self.assertEqual(fm.delivery_stats()["failed"], 0)

    def test_fail_open_says_once_what_went_wrong_and_never_reports_a_recording(self) -> None:
        # The test server is not on the default address, so the command names it.
        doctor = f"failuremode doctor --server {self.srv.url.rstrip('/')}"
        cases = [
            ("401", lambda path: (401, {"error": "unauthorized"}), False,
             "FailureMode refused this run (HTTP 401), so it was not recorded. "
             "Your agent was not affected. Check the FailureMode API key."),
            ("422", lambda path: (422, {"error": "bad run"}), False,
             "FailureMode refused this run (HTTP 422), so it was not recorded. "
             f"Your agent was not affected. Run `{doctor}` to see why."),
            ("503", lambda path: (503, b"upstream exploded"), False,
             "FailureMode had a problem of its own (HTTP 503), so this run was not recorded. "
             f"Your agent was not affected. Run `{doctor}` to see why."),
            ("not JSON", lambda path: (200, b"<html>proxy login</html>"), True, None),
            ("empty body", lambda path: (200, b""), True, None),
            ("JSON without a report", lambda path: (201, {}), True, None),
            ("a JSON list", lambda path: (200, []), True, None),
            ("OTLP answer with no runs", lambda path: (200, {"accepted": 0, "runs": []}), True, None),
        ]
        unreadable_line = (
            "FailureMode sent an answer the SDK could not read, so this run may not have been "
            f"recorded. Your agent was not affected. Run `{doctor}` to check it."
        )
        for name, answer, unreadable, expected in cases:
            with self.subTest(case=name):
                notices.clear_announcements()
                del self.lines[:]
                del self.srv.paths[:]
                self.srv.answer = answer
                fm = self._client()

                @fm.wrap_agent()
                def agent() -> Dict[str, Any]:
                    return {"items": [1, 2]}

                self.assertEqual(agent(), {"items": [1, 2]})
                self.assertIsNone(self._finish_one(fm))
                self.assertIsNone(self._finish_one(fm))
                # One request for each run, and one line for all three.
                self.assertEqual(len(self.srv.paths), 3)
                self.assertEqual(self.lines, [unreadable_line if unreadable else expected])
                self.assertEqual(
                    fm.delivery_stats(),
                    {"recorded": 0, "queued": 0, "paused": 0, "failed": 3, "dropped": 0},
                )

                strict = self._client(fail_open=False)
                with self.assertRaises(FailureModeError) as caught:
                    self._finish_one(strict)
                self.assertIs(caught.exception.unreadable, unreadable)
                self.assertEqual(strict.delivery_stats()["failed"], 1)
                self.assertEqual(strict.delivery_stats()["recorded"], 0)

    def test_an_unreachable_server_is_said_once_in_fail_open_mode(self) -> None:
        fm = self._client(endpoint="http://127.0.0.1:1", timeout_secs=0.5)
        self.assertIsNone(self._finish_one(fm))
        self.assertIsNone(self._finish_one(fm))
        self.assertEqual(
            self.lines,
            [
                "FailureMode could not be reached at http://127.0.0.1:1, so this run was not "
                "recorded. Your agent was not affected. Run "
                "`failuremode status --server http://127.0.0.1:1` to check it."
            ],
        )
        self.assertEqual(fm.delivery_stats()["failed"], 2)

    def test_background_failures_are_said_even_when_nobody_waits_for_the_result(self) -> None:
        self.srv.answer = lambda path: (500, {"error": "boom"})
        for fail_open in (True, False):
            with self.subTest(fail_open=fail_open):
                notices.clear_announcements()
                del self.lines[:]
                fm = self._client(background=True, fail_open=fail_open)
                self._finish_one(fm)
                self._finish_one(fm)
                self.assertTrue(fm.flush(timeout=5.0))
                self.assertEqual(len(self.lines), 1)
                self.assertIn("(HTTP 500)", self.lines[0])
                self.assertEqual(fm.delivery_stats()["failed"], 2)

    def test_a_full_background_queue_and_a_flush_that_gives_up_are_both_said(self) -> None:
        fm = self._client(background=True, background_queue_size=1)
        entered = threading.Event()
        release = threading.Event()
        sent: List[str] = []

        def slow_submit(run: Dict[str, Any], **_: Any) -> None:
            entered.set()
            release.wait(timeout=10)
            sent.append(run["id"])

        fm._submit_run_strict = slow_submit  # type: ignore[method-assign]
        try:
            fm.submit_run({"id": "first"})
            self.assertTrue(entered.wait(timeout=5))
            fm.submit_run({"id": "second"})
            fm.submit_run({"id": "third"})
            fm.submit_run({"id": "fourth"})

            self.assertEqual(fm.delivery_stats()["dropped"], 2)
            self.assertEqual(len(self.lines), 1)
            self.assertIn("a waiting run was dropped and not recorded", self.lines[0])

            self.assertFalse(fm.flush(timeout=0.2))
            self.assertEqual(len(self.lines), 2)
            self.assertIn("2 runs were still not sent", self.lines[1])
        finally:
            release.set()
        self.assertTrue(fm.flush(timeout=5.0))
        self.assertEqual(sent, ["first", "fourth"])

    def test_a_broken_notice_writer_never_breaks_the_agent(self) -> None:
        def broken(_: str) -> None:
            raise OSError("stderr is closed")

        fm = FailureModeClient(agent_id="pause-agent", endpoint=self.srv.url, caveat_writer=broken)

        @fm.wrap_agent()
        def agent() -> str:
            return "still fine"

        self.assertEqual(agent(), "still fine")
        self.assertEqual(fm.delivery_stats()["paused"], 1)

    def test_notices_never_show_credentials_from_the_address(self) -> None:
        shown = notices.display_endpoint("https://ingest:s3cr3t-pass@hub.example.com:8443/base/?token=abc123")
        self.assertEqual(shown, "https://hub.example.com:8443/base")
        kind, line = notices.describe_reporting_failure(
            FailureModeError(0, "connection refused"),
            "https://ingest:s3cr3t-pass@hub.example.com:8443/base/?token=abc123",
        )
        self.assertEqual(kind, "unreachable")
        self.assertIn("https://hub.example.com:8443/base", line)
        self.assertNotIn("s3cr3t-pass", line)
        self.assertNotIn("abc123", line)
        self.assertNotIn("\n", line)

        kind, line = notices.describe_reporting_failure(FailureModeError(0, "timed out"), self.srv.url)
        self.assertEqual(kind, "unreachable")
        self.assertIn("did not answer in time", line)

        kind, line = notices.describe_reporting_failure(TypeError("cannot pickle"), self.srv.url)
        self.assertEqual(kind, "sdk")
        self.assertIn("(TypeError)", line)

    def test_the_next_command_checks_the_address_the_sdk_used(self) -> None:
        refused = FailureModeError(0, "connection refused")
        _, line = notices.describe_reporting_failure(refused, "http://127.0.0.1:4318")
        self.assertTrue(line.endswith("Run `failuremode status` to check it."), line)
        _, line = notices.describe_reporting_failure(refused, "http://127.0.0.1:4400/")
        self.assertTrue(
            line.endswith("Run `failuremode status --server http://127.0.0.1:4400` to check it."), line
        )
        _, line = notices.describe_reporting_failure(FailureModeError(503, "boom"), "http://127.0.0.1:4400")
        self.assertTrue(
            line.endswith("Run `failuremode doctor --server http://127.0.0.1:4400` to see why."), line
        )


if __name__ == "__main__":
    unittest.main()
