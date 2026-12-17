# Use FailureMode with a local model

Ollama, LM Studio, vLLM, and llama.cpp's OpenAI server all speak `/v1/chat/completions`. FailureMode sits in front of that server. The model stays on your machine. The companion stores a scrubbed run.

## 1. Start the local server

Ollama:

```bash
ollama serve
ollama pull llama3.2
```

Ollama's OpenAI API is `http://127.0.0.1:11434/v1`. LM Studio's local server is usually `http://127.0.0.1:1234/v1`. vLLM is whatever `--port` you gave it.

## 2. Start the companion and the proxy

`--upstream` is the origin only. The client already puts `/v1/...` in the path, and the proxy appends that path to the upstream.

```bash
failuremode local --port 4318
failuremode proxy \
  --provider openai \
  --upstream http://127.0.0.1:11434 \
  --port 4324 \
  --agent-id local-llm \
  --server http://127.0.0.1:4318
```

For LM Studio, change the upstream to `http://127.0.0.1:1234`.

## 3. Point the agent at the proxy

```bash
export OPENAI_BASE_URL=http://127.0.0.1:4324/v1
export OPENAI_API_KEY=local   # any non-empty placeholder the local server accepts
```

Grok can use the same server as a named model:

```toml
[model.local-llama]
model = "llama3.2"
base_url = "http://127.0.0.1:4324/v1"
name = "Local Llama via FailureMode"
```

A one-line check:

```bash
curl -sS http://127.0.0.1:4324/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{"model":"llama3.2","messages":[{"role":"user","content":"Say ok"}]}'
```

Run health shows a `local-llm` run when the local server answers. It is marked **Nothing to check**, because a plain model call has no outside tool result to inspect.

![A local-llm run on the Run health page, marked Nothing to check](images/operator-local-llm.png)

Tool silent failures are unchanged from the OpenAI guide: wrap the tools with `FailureModeClient` or the TypeScript `wrapAgent`. A local chat completion that returns "done" can still hide a truncated tool result, and the proxy only sees the model call.
