"""Turns a neutral corpus case into what each integration really sends. Writes every payload to <out>/payloads/."""
import argparse, json, os, sys, subprocess, hashlib, shutil, tempfile, time, uuid, urllib.request, urllib.error, re
HERE = os.path.dirname(os.path.abspath(__file__))
DEFAULT_PORT = 4701
AUDITED_CLOCK = 1797272400  # the clock the OpenTelemetry cases carried in the audited run
SERVER = "http://127.0.0.1:%d" % DEFAULT_PORT
BIN = "failuremode"
OUT = os.path.join(tempfile.gettempdir(), "failuremode-eval")
ENV = {}
CLOCK = None
sys.path.insert(0, os.path.join(HERE, "..", "..", "sdks", "python", "src"))
PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=="

def parser(description):
    p = argparse.ArgumentParser(description=description)
    p.add_argument("--port", type=int, default=DEFAULT_PORT, help="port of the scratch FailureMode instance (default %d)" % DEFAULT_PORT)
    p.add_argument("--bin", default=None, help="path to the failuremode program (default: the one on PATH)")
    p.add_argument("--out", default=OUT, help="folder for the scratch home, payloads and results (default %s)" % OUT)
    p.add_argument("--clock", type=int, default=None, help="Unix time stamped on the OpenTelemetry cases (default: now; the audited run used %d)" % AUDITED_CLOCK)
    return p

def configure(args, need_bin=True):
    global SERVER, BIN, OUT, ENV, CLOCK
    SERVER = "http://127.0.0.1:%d" % args.port
    OUT = os.path.abspath(args.out)
    for d in ("home", "payloads", "results"):
        os.makedirs(os.path.join(OUT, d), exist_ok=True)
    found = args.bin or shutil.which("failuremode")
    if need_bin and not (found and os.path.isfile(found)):
        sys.exit("The failuremode program was not found. Put it on PATH or pass --bin /path/to/failuremode.")
    BIN = os.path.abspath(found) if found else None
    ENV = {"HOME": os.path.join(OUT, "home"), "PATH": "/usr/bin:/bin:/usr/sbin:/sbin"}
    CLOCK = args.clock if args.clock is not None else (int(time.time()) // 60) * 60 - 240
    for k in list(os.environ):
        if k.startswith(("FAILUREMODE_", "FM_")): del os.environ[k]
    os.environ["HOME"] = ENV["HOME"]

def http(method, path, body=None, headers=None):
    data = json.dumps(body).encode() if body is not None else None
    h = {"Accept": "application/json"}
    if data is not None: h["Content-Type"] = "application/json"
    h.update(headers or {})
    req = urllib.request.Request(SERVER + path, data=data, headers=h, method=method)
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            b = r.read()
            return r.status, (json.loads(b) if b else None)
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode("utf-8", "replace")

def agent_name(case):
    if case["agent"]: return case["agent"]
    if case["integration"] == "hook": return None  # Claude Code default name
    return "%s-agent-%s" % (case["domain"], case["id"].lower())

# ---------------- hook ----------------
def hook_shape(case, i, step):
    if step["shape"]: return step["shape"]
    if not step["tool"].startswith("mcp__"): return "builtin"
    h = int(hashlib.sha1(("%s:%d" % (case["id"], i)).encode()).hexdigest()[:6], 16) % 100
    if h < 12: return "text" if isinstance(step["output"], str) else "string"
    return "blocks"

def hook_events(case, session_id, run=None):
    run = run or case
    base = {"session_id": session_id, "transcript_path": "/Users/you/.claude/projects/-Users-you-work/%s.jsonl" % session_id,
            "cwd": "/Users/you/work", "permission_mode": "default"}
    evs = []
    for i, s in enumerate(run["steps"]):
        tuid = "toolu_01" + hashlib.sha1(("%s:%s:%d" % (session_id, s["tool"], i)).encode()).hexdigest()[:22]
        if s["error"]:
            err = s["output"] if isinstance(s["output"], str) else json.dumps(s["output"], ensure_ascii=False)
            evs.append(("post-tool-use-failure", dict(base, hook_event_name="PostToolUseFailure", tool_name=s["tool"], tool_input=s["input"], tool_use_id=tuid, error=err, is_interrupt=False)))
            continue
        shape = hook_shape(case, i, s); out = s["output"]
        text = out if isinstance(out, str) else json.dumps(out, ensure_ascii=False)
        if shape == "builtin": resp = out
        elif shape == "blocks": resp = [{"type": "text", "text": text}]
        elif shape == "blocks+image": resp = [{"type": "text", "text": text}, {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": PNG}}]
        elif shape in ("string", "text"): resp = text
        else: raise ValueError(shape)
        evs.append(("post-tool-use", dict(base, hook_event_name="PostToolUse", tool_name=s["tool"], tool_input=s["input"], tool_response=resp, tool_use_id=tuid)))
    evs.append(("stop", dict(base, hook_event_name="Stop", stop_hook_active=False, last_assistant_message=run["final"])))
    return evs

def send_hook(case, tag, run=None):
    sid = str(uuid.uuid5(uuid.NAMESPACE_URL, "detection/" + tag))
    evs = hook_events(case, sid, run)
    name = agent_name(case)
    with open(os.path.join(OUT, "payloads", tag + ".hook.jsonl"), "w") as f:
        for ev, payload in evs:
            cmd = [BIN, "hook", "--event", ev, "--server", SERVER] + (["--agent-id", name] if name else [])
            f.write(json.dumps({"argv": cmd[1:], "stdin": payload}, ensure_ascii=False) + "\n")
            p = subprocess.run(cmd, input=json.dumps(payload, ensure_ascii=False).encode(), env=ENV, capture_output=True, timeout=60)
            if p.returncode != 0 or p.stderr.strip():
                print("  hook", tag, ev, "rc", p.returncode, p.stderr.decode()[:300], file=sys.stderr)
    return {"session_id": sid, "agent": name or "claude-code"}

# ---------------- native (the Python SDK, as a user would call it) ----------------
def send_native(case, tag, run=None):
    from failuremode import FailureModeClient
    run = run or case
    sent = {}
    fm = FailureModeClient(agent_id=agent_name(case), department_id="local", user_id="auditor", host_id="audit-host", model="gpt-4o",
                           endpoint=SERVER, transport="native", edge_redact=True, fail_open=False, print_operator_caveat=False)
    orig = fm._request
    def rec(method, path, *, body=None, use_gzip=False):
        sent["request"] = {"method": method, "path": path, "body": body}
        return orig(method, path, body=body, use_gzip=use_gzip)
    fm._request = rec
    tracker = fm.start_run()
    for s in run["steps"]:
        try:
            with tracker.trace_tool(s["tool"], s["input"]) as span:
                if s["error"]:
                    msg = s["output"] if isinstance(s["output"], str) else json.dumps(s["output"], ensure_ascii=False)
                    m = re.match(r"^([A-Za-z_][\w\.]*(?:Error|Exception))\s*:\s*(.*)$", msg, re.S)
                    cls = type(m.group(1).split(".")[-1] if m else "ToolError", (Exception,), {})
                    raise cls(m.group(2) if m else msg)
                span.set_output(s["output"])
        except Exception:
            pass  # the agent swallowed the exception and carried on
    if run.get("items") is not None:
        tracker.set_final_output({"message": run["final"], "items": run["items"]})
        tracker.set_output_item_count(len(run["items"]))
    else:
        tracker.set_final_output(run["final"])
    res = tracker.finish()
    json.dump(sent, open(os.path.join(OUT, "payloads", tag + ".native.json"), "w"), ensure_ascii=False)
    return {"run_id": tracker.run_id, "agent": agent_name(case), "answer_keys": sorted(res.keys()) if isinstance(res, dict) else None}

# ---------------- OpenTelemetry GenAI semantic conventions, OTLP/HTTP JSON ----------------
def _a(k, v):
    if isinstance(v, bool): return {"key": k, "value": {"boolValue": v}}
    if isinstance(v, int): return {"key": k, "value": {"intValue": str(v)}}
    if isinstance(v, list) and v and all(isinstance(x, str) for x in v): return {"key": k, "value": {"arrayValue": {"values": [{"stringValue": x} for x in v]}}}
    return {"key": k, "value": {"stringValue": v if isinstance(v, str) else json.dumps(v, ensure_ascii=False)}}

def otel_payload(case, tag, run=None):
    run = run or case
    name = agent_name(case); model = "gpt-4o"
    tid = hashlib.md5(("detection/" + tag).encode()).hexdigest()
    sid = lambda k: hashlib.sha1(("%s/%s" % (tag, k)).encode()).hexdigest()[:16]
    t0 = CLOCK * 1_000_000_000 + (int(tid[:6], 16) % 3600) * 1_000_000_000
    t = [t0]
    def tick(ms):
        t[0] += ms * 1_000_000; return str(t[0])
    root = sid("root"); spans = []
    common = [_a("gen_ai.provider.name", "openai"), _a("gen_ai.agent.name", name), _a("gen_ai.conversation.id", "conv_" + tid[:24])]
    root_start = str(t0)
    for i, s in enumerate(run["steps"]):
        cid = "call_" + hashlib.sha1(("%s/%d" % (tag, i)).encode()).hexdigest()[:24]
        st = tick(40)
        spans.append({"traceId": tid, "spanId": sid("chat%d" % i), "parentSpanId": root, "name": "chat " + model, "kind": 3, "startTimeUnixNano": st, "endTimeUnixNano": tick(900),
                      "attributes": [_a("gen_ai.operation.name", "chat"), _a("gen_ai.request.model", model), _a("gen_ai.response.model", model + "-2024-08-06"), _a("gen_ai.response.finish_reasons", ["tool_calls"]),
                                     _a("gen_ai.usage.input_tokens", 800 + 150 * i), _a("gen_ai.usage.output_tokens", 60),
                                     _a("gen_ai.output.messages", [{"role": "assistant", "parts": [{"type": "tool_call", "id": cid, "name": s["tool"], "arguments": s["input"]}], "finish_reason": "tool_calls"}])] + common,
                      "status": {}})
        st = tick(5)
        attrs = [_a("gen_ai.operation.name", "execute_tool"), _a("gen_ai.tool.name", s["tool"]), _a("gen_ai.tool.call.id", cid), _a("gen_ai.tool.type", "function"),
                 _a("gen_ai.tool.call.arguments", s["input"])] + common
        sp = {"traceId": tid, "spanId": sid("tool%d" % i), "parentSpanId": root, "name": "execute_tool " + s["tool"], "kind": 1, "startTimeUnixNano": st}
        if s["error"]:
            msg = s["output"] if isinstance(s["output"], str) else json.dumps(s["output"], ensure_ascii=False)
            m = re.match(r"^([A-Za-z_][\w\.]*(?:Error|Exception))\s*:\s*(.*)$", msg, re.S)
            h = re.match(r"^(?:HTTP )?(\d{3})\b", msg)
            etype = m.group(1) if m else (h.group(1) if h else "_OTHER")
            attrs.append(_a("error.type", etype))
            sp["status"] = {"code": 2, "message": msg}
            sp["events"] = [{"timeUnixNano": tick(300), "name": "exception", "attributes": [_a("exception.type", etype), _a("exception.message", m.group(2) if m else msg)]}]
        else:
            attrs.append(_a("gen_ai.tool.call.result", s["output"]))
            sp["status"] = {}
        sp["endTimeUnixNano"] = tick(350); sp["attributes"] = attrs
        spans.append(sp)
    out_msgs = [{"role": "assistant", "parts": [{"type": "text", "content": run["final"]}], "finish_reason": "stop"}]
    st = tick(40)
    spans.append({"traceId": tid, "spanId": sid("chatF"), "parentSpanId": root, "name": "chat " + model, "kind": 3, "startTimeUnixNano": st, "endTimeUnixNano": tick(1500),
                  "attributes": [_a("gen_ai.operation.name", "chat"), _a("gen_ai.request.model", model), _a("gen_ai.response.model", model + "-2024-08-06"), _a("gen_ai.response.finish_reasons", ["stop"]),
                                 _a("gen_ai.usage.input_tokens", 800 + 150 * len(run["steps"])), _a("gen_ai.usage.output_tokens", 220), _a("gen_ai.output.messages", out_msgs)] + common, "status": {}})
    spans.insert(0, {"traceId": tid, "spanId": root, "name": "invoke_agent " + name, "kind": 1, "startTimeUnixNano": root_start, "endTimeUnixNano": tick(10),
                     "attributes": [_a("gen_ai.operation.name", "invoke_agent"), _a("gen_ai.agent.id", "asst_" + hashlib.sha1(name.encode()).hexdigest()[:20]), _a("gen_ai.request.model", model),
                                    _a("gen_ai.input.messages", [{"role": "user", "parts": [{"type": "text", "content": run["task"] if "task" in run else case["task"]}]}]),
                                    _a("gen_ai.output.messages", out_msgs)] + common, "status": {}})
    return {"resourceSpans": [{"resource": {"attributes": [_a("service.name", name), _a("service.version", "1.4.2"), _a("telemetry.sdk.name", "opentelemetry"), _a("telemetry.sdk.language", "python"), _a("telemetry.sdk.version", "1.39.0")]},
                               "scopeSpans": [{"scope": {"name": "opentelemetry.instrumentation.genai_agents", "version": "0.9.0"}, "spans": spans}]}]}, tid

def send_otel(case, tag, run=None):
    payload, tid = otel_payload(case, tag, run)
    json.dump(payload, open(os.path.join(OUT, "payloads", tag + ".otlp.json"), "w"), ensure_ascii=False)
    status, resp = http("POST", "/v1/traces", payload)
    if status >= 300: print("  otel", tag, status, str(resp)[:300], file=sys.stderr)
    return {"trace_id": tid, "agent": agent_name(case), "http": status, "resp": resp if not isinstance(resp, dict) or len(json.dumps(resp)) < 600 else "(long)"}

SEND = {"hook": send_hook, "native": send_native, "otel": send_otel}
