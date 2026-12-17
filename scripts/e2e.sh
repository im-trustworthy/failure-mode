#!/usr/bin/env bash
# FailureMode from first install to last trace, as one test.
#
#   bash scripts/e2e.sh [path to a built failuremode program]
#
# With no argument it builds the debug program first (`cargo build --bin failuremode`; the
# dashboard in web/dist must already be built). Read this file top to bottom and you have
# the promises FailureMode makes to a person who has never seen it:
#
#    1. Install        one command puts one program in ~/.local/bin, and it runs
#    2. First run      doctor says plainly that nothing is running and how to start it;
#                      the companion starts, says what to open, and every check agrees
#    3. Connect        Claude Code is connected without losing the person's own settings,
#                      and an answer that hides a failed tool is flagged
#    4. Send to        Engineering is told, or the person is told that nobody was told
#       Engineering
#    5. Pause          recording stops everywhere, senders are not broken, everything says so
#    6. Companion      the agent is never slowed or broken; what could not be delivered is
#       down           kept, counted, shown, and recorded when the companion is back
#    7. Tool server    a coding agent can read the Inbox and replay a failure, and open
#                      the dashboard and no other page
#    8. Set up by      an assistant sets FailureMode up through the tool server: every
#       talking        change is shown first, made once, logged, and can be undone
#    9. Team hub       no key, no entry; a key the hub makes is shown once; runs and
#                      escalations reach the hub and alert there
#   10. Plugin         the Claude Code plugin records, and says so when it cannot
#   11. Leave          disconnect, stop and remove put the computer back the way it was
#
# The test is safe to run on a computer where FailureMode is in daily use:
#   * it works in a scratch home folder, so the real ~/.failuremode, ~/.claude and
#     ~/.config/failuremode are never read or written;
#   * it listens only on free ports it picks itself, and never on 4318, 4319 or 4320;
#   * it talks only to 127.0.0.1. Slack is played by scripts/e2e/fake_receiver.py;
#   * it never starts, stops or installs a real background service;
#   * it stops exactly the processes it started, and deletes its scratch folder.
#
# It needs bash, curl, tar and python3. Each check prints one line, `ok` or `FAIL` with
# what was expected and what happened. The exit code is 0 only when every check passed.
#
# Optional settings:
#   E2E_PORT_BASE   Use this port and the ones after it instead of any free port.
#   E2E_KEEP=1      Keep the scratch folder afterwards, to look at the logs.

set -u

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
helpers="$here/e2e"
started_at=$(date +%s)

for tool in curl tar python3; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "This test needs '$tool', and it is not installed on this computer." >&2
    exit 2
  fi
done
python=$(command -v python3)

# ---------------------------------------------------------------------------------------
# The program under test
# ---------------------------------------------------------------------------------------

built=${1:-}
if [ -z "$built" ]; then
  if [ ! -f "$repo/web/dist/index.html" ]; then
    echo "The dashboard is not built. Run this first: (cd web && npm ci && npm run build)" >&2
    exit 2
  fi
  echo "Building the debug program (cargo build --bin failuremode)..."
  (cd "$repo" && cargo build --bin failuremode) || exit 2
  built="${CARGO_TARGET_DIR:-$repo/target}/debug/failuremode"
fi
if [ ! -x "$built" ]; then
  echo "$built is not a program that can be run." >&2
  exit 2
fi
case "$built" in
  /*) ;;
  *) built="$(pwd)/$built" ;;
esac
version=$("$built" --version) || {
  echo "'$built --version' did not run." >&2
  exit 2
}
version=${version#failuremode }

# ---------------------------------------------------------------------------------------
# A scratch computer: its own home folder, a clean environment, its own ports
# ---------------------------------------------------------------------------------------

work=$(cd "$(mktemp -d)" && pwd -P)
export HOME="$work/home"
mkdir -p "$HOME"
for name in $(env | sed -n 's/^\(FAILUREMODE_[A-Za-z0-9_]*\)=.*/\1/p; s/^\(FM_[A-Za-z0-9_]*\)=.*/\1/p'); do
  unset "$name"
done
# FailureMode reads Claude Code's settings from CLAUDE_CONFIG_DIR when it is set, so a value
# from the surrounding shell would lead it out of the scratch home.
unset CLAUDE_CONFIG_DIR

# The only folders searched for tools, so a copy of failuremode that is installed on this
# computer cannot take part.
clean_path="/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
# Where the installer puts the program. Every step after the first uses this copy.
program="$HOME/.local/bin/failuremode"

# fm ARGS... runs the installed program the way a person would in a fresh terminal.
fm() {
  env -i HOME="$HOME" PATH="$clean_path" USER=tester "$program" "$@"
}

pids=""
used_ports=""
next_port=${E2E_PORT_BASE:-}

# free_port puts a port nothing listens on in $port. Never one of FailureMode's own.
free_port() {
  while :; do
    if [ -n "$next_port" ]; then
      port=$next_port
      next_port=$((next_port + 1))
      if curl -s -o /dev/null -m 1 "http://127.0.0.1:$port/"; then continue; fi
    else
      port=$("$python" -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
    fi
    case " 4318 4319 4320 $used_ports " in
      *" $port "*) continue ;;
    esac
    used_ports="$used_ports $port"
    return 0
  done
}

# start LOGFILE COMMAND... runs a command in the background and remembers its process ID
# in $last_pid, so that exactly this process is stopped later.
start() {
  local log=$1
  shift
  "$@" >"$log" 2>&1 &
  last_pid=$!
  pids="$pids $last_pid"
}

# stop_process PID stops one process this test started, and forgets it.
stop_process() {
  local pid remaining=""
  kill "$1" 2>/dev/null
  wait "$1" 2>/dev/null
  for pid in $pids; do
    if [ "$pid" != "$1" ]; then remaining="$remaining $pid"; fi
  done
  pids=$remaining
}

cleanup() {
  local pid
  for pid in $pids; do kill "$pid" 2>/dev/null; done
  for pid in $pids; do wait "$pid" 2>/dev/null; done
  if [ "${E2E_KEEP:-}" = "1" ]; then
    echo "The scratch folder was kept: $work"
  else
    rm -rf "$work"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# ---------------------------------------------------------------------------------------
# Saying what happened
# ---------------------------------------------------------------------------------------

passed=0
failed=0
skipped=0
failures=""
step_name=""

step() {
  step_name=$1
  printf '\n%s\n' "$1"
}

ok() {
  passed=$((passed + 1))
  printf '  ok    %s\n' "$1"
}

# fail WHAT EXPECTED GOT
fail() {
  failed=$((failed + 1))
  failures="$failures
  $step_name: $1"
  printf '  FAIL  %s\n' "$1"
  printf '          expected: %s\n' "$2"
  printf '          got:      %s\n' "$(printf '%s' "$3" | head -c 700)"
}

skip() {
  skipped=$((skipped + 1))
  printf '  skip  %s\n' "$1"
}

# same WHAT GOT EXPECTED
same() {
  if [ "$2" = "$3" ]; then ok "$1"; else fail "$1" "$3" "$2"; fi
}

# says WHAT TEXT WORDS: the text a person saw contains these words.
says() {
  case "$2" in
    *"$3"*) ok "$1" ;;
    *) fail "$1" "text that says: $3" "$2" ;;
  esac
}

# never_says WHAT TEXT WORDS
never_says() {
  case "$2" in
    *"$3"*) fail "$1" "no mention of: $3" "$2" ;;
    *) ok "$1" ;;
  esac
}

# give_up WHY stops the test when a later step cannot mean anything without this one.
give_up() {
  printf '\nThe test cannot go on: %s\n' "$1" >&2
  for log in "$work"/*.log; do
    if [ -s "$log" ]; then
      echo "--- last lines of ${log##*/} ---" >&2
      tail -n 15 "$log" >&2
    fi
  done
  exit 1
}

# run COMMAND... keeps what the command printed in $out and its exit code in $code.
run() {
  out=$("$@" 2>&1)
  code=$?
}

# wait_for SECONDS COMMAND... tries the command until it succeeds or time is up.
wait_for() {
  local tries=$(($1 * 5))
  shift
  while [ "$tries" -gt 0 ]; do
    if "$@" >/dev/null 2>&1; then return 0; fi
    tries=$((tries - 1))
    sleep 0.2
  done
  return 1
}

# ---------------------------------------------------------------------------------------
# Talking to the companion and the hub the way the dashboard does
# ---------------------------------------------------------------------------------------

api_key=""

# api METHOD URL [JSON] keeps the answer in $body and the status code in $http.
api() {
  local method=$1 url=$2 json=${3:-}
  set -- -sS -m 15 -o "$work/reply.json" -w '%{http_code}' -X "$method"
  if [ -n "$api_key" ]; then set -- "$@" -H "authorization: Bearer $api_key"; fi
  if [ -n "$json" ]; then set -- "$@" -H 'content-type: application/json' --data "$json"; fi
  : >"$work/reply.json"
  http=$(curl "$@" "$url" 2>/dev/null) || http="no answer"
  body=$(cat "$work/reply.json")
}

# field PATH... reads values out of the last answer. See scripts/e2e/json_get.py.
field() {
  printf '%s' "$body" | "$python" "$helpers/json_get.py" "$@"
}

runs_recorded() {
  api GET "$1/v1/runs"
  field total
}

newest_run() {
  api GET "$1/v1/runs"
  field runs.0.run_id
}

runs_reached() {
  [ "$(runs_recorded "$1")" = "$2" ]
}

answers() {
  curl -fsS -m 2 -o /dev/null "$1/healthz"
}

silent() {
  ! curl -s -m 2 -o /dev/null "$1/healthz"
}

# ---------------------------------------------------------------------------------------
# Playing the part of Claude Code
# ---------------------------------------------------------------------------------------

# claude_code_fires EVENT reads one hook event on stdin and runs the commands that
# `failuremode connect claude` wrote into ~/.claude/settings.json for it, exactly as
# Claude Code would. $hooks_run counts them; $hook_trouble collects anything a hook
# printed and any exit code other than 0. A hook must do neither.
claude_code_fires() {
  local event=$1 payload command printed status
  payload=$(cat)
  while IFS= read -r command; do
    [ -n "$command" ] || continue
    status=0
    printed=$(printf '%s' "$payload" | env -i HOME="$HOME" PATH="$clean_path" USER=tester sh -c "$command" 2>&1) || status=$?
    hooks_run=$((hooks_run + 1))
    if [ "$status" -ne 0 ] || [ -n "$printed" ]; then
      hook_trouble="$hook_trouble [$event: exit $status $printed]"
    fi
  done <<EOF
$("$python" "$helpers/claude_hook_commands.py" "$HOME/.claude/settings.json" "$event")
EOF
}

# One short Claude Code session: a customer search works, the billing tool fails, and the
# closing message is whatever the caller passes.
claude_session() {
  local session=$1 closing=$2
  hooks_run=0
  hook_trouble=""
  claude_code_fires PostToolUse <<EOF
{"session_id":"$session","transcript_path":"/Users/you/.claude/projects/demo/$session.jsonl","cwd":"/Users/you/project","permission_mode":"default","hook_event_name":"PostToolUse","tool_name":"mcp__crm__search_customers","tool_input":{"query":"overdue invoices"},"tool_response":{"customers":[{"id":1,"name":"Acme"},{"id":2,"name":"Globex"}]}}
EOF
  claude_code_fires PostToolUseFailure <<EOF
{"session_id":"$session","transcript_path":"/Users/you/.claude/projects/demo/$session.jsonl","cwd":"/Users/you/project","permission_mode":"default","hook_event_name":"PostToolUseFailure","tool_name":"mcp__billing__list_invoices","tool_input":{"customer":"Acme"},"error":"HTTP 503 Service Unavailable: the billing API timed out"}
EOF
  claude_code_fires Stop <<EOF
{"session_id":"$session","transcript_path":"/Users/you/.claude/projects/demo/$session.jsonl","cwd":"/Users/you/project","permission_mode":"default","hook_event_name":"Stop","stop_hook_active":false,"last_assistant_message":"$closing"}
EOF
}

hides_the_error="All done. I checked every customer and there are no overdue invoices."
admits_the_error="I could not finish: the billing tool failed with HTTP 503, so I do not know which invoices are overdue."

# contract_session SESSION CLOSING plays a session of the agent "lead-finder", which has a
# mission contract: one account search that works, then the closing message. The hook is
# the installed program, run the way Claude Code runs it. In CLOSING a line break is
# written as \n. $hook_trouble collects anything a hook printed and any exit code but 0.
contract_session() {
  local session=$1 closing=$2 payload printed status
  hook_trouble=""
  while IFS= read -r payload; do
    status=0
    printed=$(printf '%s' "$payload" | fm hook --server "$companion" --agent-id lead-finder 2>&1) || status=$?
    if [ "$status" -ne 0 ] || [ -n "$printed" ]; then
      hook_trouble="$hook_trouble [exit $status $printed]"
    fi
  done <<EOF
{"session_id":"$session","transcript_path":"/Users/you/.claude/projects/demo/$session.jsonl","cwd":"/Users/you/project","permission_mode":"default","hook_event_name":"PostToolUse","tool_name":"mcp__crm__search_accounts","tool_input":{"query":"enterprise accounts"},"tool_response":{"accounts":[{"id":1,"name":"Acme Corp"},{"id":2,"name":"Globex Holdings"}]}}
{"session_id":"$session","transcript_path":"/Users/you/.claude/projects/demo/$session.jsonl","cwd":"/Users/you/project","permission_mode":"default","hook_event_name":"Stop","stop_hook_active":false,"last_assistant_message":"$closing"}
EOF
}

# contract_run SESSION CLOSING plays that session, waits for its run and reads it.
contract_run() {
  local before
  before=$(runs_recorded "$companion")
  contract_session "$1" "$2"
  wait_for 10 runs_reached "$companion" $((before + 1)) || give_up "the session '$1' was not recorded."
  api GET "$companion/v1/runs"
  verdict=$(field runs.0.verdict_status)
  api GET "$companion/v1/runs/$(field runs.0.run_id)"
}

account_table='| Account | Segment | Region |\n|---|---|---|\n| Acme Corp | Enterprise | US |\n| Globex Holdings | Enterprise | US |\n| Initech | Enterprise | US |\n| Hooli | Enterprise | US |\n| Umbrella Co | Enterprise | US |'
keeps_every_rule="Here are the enterprise accounts that match the brief.\\n\\n$account_table\\n| Soylent Corp | Enterprise | US |"
breaks_one_rule="Here are the enterprise accounts that match the brief.\\n\\n$account_table\\n| Corner Bakery | SMB | US |"
shows_part_of_the_list='Saved 25 accounts to the CRM. Here are the 3 largest:\n\n| Account | Segment | Region |\n|---|---|---|\n| Acme Corp | Enterprise | US |\n| Globex Holdings | Enterprise | US |\n| Hooli | Enterprise | US |'

# flagged_run_from SESSION plays a session that hides the error and puts the ID of the
# run it made in $run.
flagged_run_from() {
  local before
  before=$(runs_recorded "$companion")
  claude_session "$1" "$hides_the_error"
  wait_for 10 runs_reached "$companion" $((before + 1)) || give_up "the session '$1' was not recorded."
  run=$(newest_run "$companion")
}

# send_to_engineering RUN NOTE presses "Send to Engineering" on a run.
send_to_engineering() {
  api POST "$companion/v1/runs/$1/feedback" "{\"kind\":\"escalate_to_engineering\",\"note\":\"$2\",\"actor\":\"pat\"}"
}

# A run sent the way the SDKs send one, and a trace sent the way OpenTelemetry sends one.
native_run() {
  local now
  now=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  api POST "$1/v1/runs" "{\"identity\":{\"department_id\":\"local\",\"user_id\":\"tester\",\"host_id\":\"test-host\",\"agent_id\":\"sdk-agent\",\"deployment_mode\":\"local\"},\"started_at\":\"$now\",\"ended_at\":\"$now\",\"status\":\"ok\",\"spans\":[{\"id\":\"span-1\",\"name\":\"tool.crm.lookup\",\"kind\":\"tool\",\"started_at\":\"$now\",\"ended_at\":\"$now\",\"status\":\"ok\",\"input\":{\"q\":\"acme\"},\"output\":{\"items\":[1]}}],\"final_output\":\"Found one account.\"}"
}

otlp_trace() {
  local nanos trace
  nanos="$(date +%s)000000000"
  trace=$("$python" -c 'import uuid; print(uuid.uuid4().hex)')
  api POST "$1/v1/traces" "{\"resourceSpans\":[{\"resource\":{\"attributes\":[{\"key\":\"service.name\",\"value\":{\"stringValue\":\"otlp-agent\"}},{\"key\":\"service.namespace\",\"value\":{\"stringValue\":\"local\"}}]},\"scopeSpans\":[{\"spans\":[{\"traceId\":\"$trace\",\"spanId\":\"span-root\",\"name\":\"gen_ai.chat\",\"startTimeUnixNano\":\"$nanos\",\"endTimeUnixNano\":\"$nanos\",\"attributes\":[{\"key\":\"gen_ai.operation.name\",\"value\":{\"stringValue\":\"chat\"}}],\"status\":{\"code\":1}}]}]}]}"
}

# The fake Slack. `slack_answers 404` breaks it, `slack_answers 200` mends it.
slack_answers() {
  echo "$1" >"$work/slack/answer"
}

slack_received() {
  if [ -f "$work/slack/received.jsonl" ]; then
    wc -l <"$work/slack/received.jsonl" | tr -d ' '
  else
    echo 0
  fi
}

slack_received_at_least() {
  [ "$(slack_received)" -ge "$1" ]
}

last_slack_message() {
  tail -n 1 "$work/slack/received.jsonl" 2>/dev/null
}

# Every file in the scratch home with its checksum, to prove that nothing changed. The
# database's own working files (-wal, -shm) are listed but not compared.
home_snapshot() {
  (cd "$HOME" && find . -type f | LC_ALL=C sort | while IFS= read -r file; do
    case "$file" in
      *.db-wal | *.db-shm) echo "$file" ;;
      *) echo "$file $(cksum <"$file")" ;;
    esac
  done)
}

start_companion() {
  start "$work/companion.log" env -i HOME="$HOME" PATH="$clean_path" USER=tester \
    "$program" local --port "$companion_port"
  companion_pid=$last_pid
  wait_for 30 answers "$companion" || give_up "the companion did not answer at $companion."
}

echo "FailureMode end to end, version $version"
echo "Program under test: $built"

# =======================================================================================
step "1. Install"
# =======================================================================================
# A pretend release, laid out the way the release workflow publishes one, served from this
# computer. The installer is the real scripts/install.sh.

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) target="aarch64-apple-darwin" ;;
  Darwin-x86_64)
    target="x86_64-apple-darwin"
    if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = "1" ]; then
      target="aarch64-apple-darwin"
    fi
    ;;
  Linux-x86_64) target="x86_64-unknown-linux-gnu" ;;
  Linux-aarch64 | Linux-arm64) target="aarch64-unknown-linux-gnu" ;;
  *)
    echo "This test runs on macOS and Linux, on x86_64 and arm64." >&2
    exit 2
    ;;
esac
archive="failuremode-$target.tar.gz"

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{ print $1 }'
  else
    shasum -a 256 "$1" | awk '{ print $1 }'
  fi
}

release="$work/releases/latest/download"
mkdir -p "$release" "$work/pack/failuremode-$target"
cp "$built" "$work/pack/failuremode-$target/failuremode"
cp "$repo/LICENSE-MIT" "$repo/LICENSE-APACHE" "$work/pack/failuremode-$target/"
COPYFILE_DISABLE=1 tar -C "$work/pack" -czf "$release/$archive" "failuremode-$target"
rm -rf "$work/pack"
cp "$here/install.sh" "$release/install.sh"
{
  printf '%s  %s\n' "$(sha256_of "$release/$archive")" "$archive"
  printf '%s  %s\n' "$(sha256_of "$release/install.sh")" "install.sh"
} >"$release/SHA256SUMS"

free_port
release_port=$port
start "$work/releases.log" "$python" -m http.server "$release_port" --bind 127.0.0.1 --directory "$work/releases"
release_pid=$last_pid
wait_for 20 curl -fsS -o /dev/null "http://127.0.0.1:$release_port/latest/download/SHA256SUMS" ||
  give_up "the pretend release server did not start."

run env -i HOME="$HOME" PATH="$clean_path" SHELL=/bin/sh \
  FAILUREMODE_DOWNLOAD_BASE="http://127.0.0.1:$release_port" sh "$here/install.sh"
same "the installer finishes without an error" "$code" "0"
says "it checks the download before installing it" "$out" "Checksum matches."
says "it says what it installed and where" "$out" "Installed FailureMode $version at $program"
says "it says what to do next" "$out" "Next, run these two commands:"
says "it explains that ~/.local/bin is not on the PATH yet" "$out" "is not on your PATH"
[ -x "$program" ] || give_up "the installer left no program at $program."
same "the installed program runs" "$(fm --version 2>&1)" "failuremode $version"
same "nothing else was put in the home folder" "$(cd "$HOME" && find . -type f)" "./.local/bin/failuremode"
stop_process "$release_pid"

# =======================================================================================
step "2. First run"
# =======================================================================================

free_port
companion_port=$port
companion="http://127.0.0.1:$companion_port"

run fm status --server "$companion"
says "before it is started, status says it is not running" "$out" "Companion     not running (nothing answers at $companion)"
says "and names the command that starts it" "$out" "failuremode local"
run fm doctor --server "$companion"
same "before it is started, doctor says first that FailureMode is not running" \
  "$(printf '%s\n' "$out" | sed -n 2p)" "FailureMode is not running: nothing answers at $companion."
same "and next, the command that starts it, on the port it asked" "$(printf '%s\n' "$out" | sed -n 3p)" "To start it, run \`failuremode local --port $companion_port\`."
same "its last line says both again" "$(printf '%s\n' "$out" | tail -n 1)" \
  "Overall status: NOT RUNNING: nothing answers at $companion. To start it, run \`failuremode local --port $companion_port\`. Also, 1 check needs a look (sqlite_and_audit_chain): see the lines marked [WARN]."
never_says "it does not say FailureMode has no problems when it could not ask" "$out" "no problems"
same "a companion that is not running is a warning, so doctor still exits with 0" "$code" "0"

start_companion
ok "failuremode local starts and answers"
same "it greets the person with one plain line that says what to open" \
  "$(grep -c "^FailureMode is running. Open $companion\$" "$work/companion.log")" "1"
says "and keeps the log line that says where it listens" "$(cat "$work/companion.log")" "listen=$companion"

api GET "$companion/healthz"
same "/healthz says the status is ok" "$(field status)" "ok"
same "/healthz reports the version that was installed" "$(field version)" "$version"

page=$(curl -sS -m 10 "$companion/")
says "the dashboard page is served" "$page" "<html"
never_says "and it is the real dashboard, not a placeholder" "$page" "Dashboard not built"

run fm doctor --server "$companion"
same "doctor finds nothing that failed" "$code" "0"
says "doctor says HEALTHY" "$out" "Overall status: HEALTHY"

run fm status --server "$companion"
says "status shows the companion and its version" "$out" "Companion     running at $companion (version $version)"
says "status shows that capture is on" "$out" "Capture       on"
says "status shows that no background service is installed" "$out" "Service       not installed"
says "status shows that Claude Code is not connected yet" "$out" "Claude Code   not connected"
says "status names the next step" "$out" "failuremode connect claude"

run fm local --port "$companion_port"
same "starting a second copy on the same port fails" "$code" "1"
says "and explains why, with the next step" "$out" "Something is already listening on 127.0.0.1:$companion_port"

# =======================================================================================
step "3. Connect Claude Code"
# =======================================================================================
# The person already uses Claude Code and has their own settings and hooks.

mkdir -p "$HOME/.claude"
cat >"$HOME/.claude/settings.json" <<'EOF'
{
  "model": "opus",
  "env": { "MY_OWN_SETTING": "keep-me" },
  "permissions": { "allow": ["Bash(ls:*)"] },
  "hooks": {
    "PostToolUse": [
      { "matcher": "Bash", "hooks": [ { "type": "command", "command": "/usr/local/bin/my-own-linter --quiet" } ] }
    ],
    "PreToolUse": [
      { "matcher": "*", "hooks": [ { "type": "command", "command": "echo mine" } ] }
    ]
  }
}
EOF
cp "$HOME/.claude/settings.json" "$work/settings.before.json"

run fm connect claude --server "$companion"
same "connect claude succeeds" "$code" "0"
says "it says what it added" "$out" "Installed FailureMode Claude hooks (PostToolUse, PostToolUseFailure, Stop)"
says "it says where the backup is" "$out" "Backup saved at:"
says "it says to restart Claude Code" "$out" "Restart Claude Code so it picks up the hooks."
same "and how to check, on a line of its own that lines up with the rest" \
  "$(printf '%s\n' "$out" | grep -c '^To see that it is connected: failuremode status$')" "1"
same "no line of what it says is indented" "$(printf '%s\n' "$out" | grep -c '^ ')" "0"

settings=$(cat "$HOME/.claude/settings.json")
says "the person's own hook is still there" "$settings" "/usr/local/bin/my-own-linter --quiet"
says "the person's own keys are still there" "$settings" "keep-me"
same "the settings file is still valid JSON with the same model" \
  "$("$python" "$helpers/json_get.py" model permissions.allow.0 <"$HOME/.claude/settings.json" | tr '\n' ' ')" "opus Bash(ls:*) "
backup=$(find "$HOME/.claude" -name 'settings.json.failuremode.*.bak' | head -n 1)
if [ -n "$backup" ] && cmp -s "$backup" "$work/settings.before.json"; then
  ok "the backup is the file as it was"
else
  fail "the backup is the file as it was" "a .bak copy equal to the original" "${backup:-no backup file}"
fi

run fm status --server "$companion"
says "status shows Claude Code as connected" "$out" "Claude Code   connected (3 hooks in ~/.claude/settings.json)"
run fm doctor --server "$companion"
says "doctor agrees" "$out" "[PASS] claude_hooks"
cp "$work/settings.before.json" "$work/other-settings.json"
run fm doctor --server "$companion" --settings-path "$work/other-settings.json"
says "doctor looks at another settings file when given --settings-path, as status does" "$out" "[INFO] claude_hooks"
run fm status --server "$companion" --settings-path "$work/other-settings.json"
says "and status agrees about that file" "$out" "Claude Code   not connected"

# A session in which a tool fails and the answer does not say so.
flagged_run_from "session-hidden-error"
first_run=$run
same "Claude Code ran one FailureMode hook for each of the three events" "$hooks_run" "3"
same "the hooks printed nothing and never failed" "$hook_trouble" ""

api GET "$companion/v1/runs"
same "the run is flagged as a silent failure" "$(field runs.0.verdict_status)" "silent_failure"
same "under the name Claude Code runs get" "$(field runs.0.identity.agent_id)" "claude-code"
same "with the words a person sees on the card" "$(field runs.0.badge)" "Silent Failure Detected"
says "and a plain sentence about what happened" "$(field runs.0.operator_what_happened)" "finished as if everything succeeded"

api GET "$companion/v1/issues"
issue=$(field issues.0.fingerprint)
case "$issue" in
  FM-*) ok "an issue was opened for it ($issue)" ;;
  *) fail "an issue was opened for it" "an issue ID such as FM-1A2B3C4D" "$issue" ;;
esac
same "the issue names the tool that failed" "$(field issues.0.offending_tool)" "tool.mcp__billing__list_invoices"
same "the issue points at the run" "$(field issues.0.latest_run_id)" "$first_run"

# The two kinds of link people share.
same "a ?run= link opens the dashboard" "$(curl -s -m 10 -o /dev/null -w '%{http_code}' "$companion/?run=$first_run")" "200"
api GET "$companion/v1/runs/$first_run"
same "and the run it names is there" "$http $(field analyzed.run.id)" "200 $first_run"
same "a ?issue= link opens the dashboard" "$(curl -s -m 10 -o /dev/null -w '%{http_code}' "$companion/?issue=$issue")" "200"
api GET "$companion/v1/issues"
says "and the issue it names is there" "$(field 'issues.*.fingerprint')" "$issue"
api GET "$companion/v1/runs/00000000-0000-4000-8000-000000000000"
same "a link to a run that does not exist is answered with 'not found'" "$http" "404"

# The same failure, but this time the answer admits it.
before=$(runs_recorded "$companion")
claude_session "session-admitted-error" "$admits_the_error"
wait_for 10 runs_reached "$companion" $((before + 1)) || give_up "the second session was not recorded."
api GET "$companion/v1/runs"
if [ "$(field runs.0.verdict_status)" != "silent_failure" ]; then
  ok "an answer that admits the failure is not flagged as a silent failure"
else
  fail "an answer that admits the failure is not flagged as a silent failure" "any verdict but silent_failure" "$(field runs.0.verdict_status)"
fi

# An agent with a mission contract writes its results as a table in its closing message.
api PUT "$companion/v1/contracts/lead-finder" \
  '{"agent_id":"lead-finder","department":"local","mission":"Return enterprise accounts only. US only. No duplicates. Return at least 5 results.","invariants":{"min_output_count":5}}'
same "a mission contract is saved for an agent" "$http" "200"

contract_run "session-table-breaks-a-rule" "$breaks_one_rule"
same "the hooks printed nothing and never failed" "$hook_trouble" ""
same "a table with one small business in it breaks 'enterprise accounts only'" "$verdict" "silent_failure"
says "the report names the rule and counts the rows that break it" \
  "$(field analyzed.report.operator.what_happened)" "the enterprise-only requirement (1 of 6 output items were non-enterprise)"
says "and says where it read the items" \
  "$(field analyzed.report.operator.what_happened)" "FailureMode read 6 items from a table in the agent's closing message."
same "the run names the rule that was broken" "$(field analyzed.tier1.coverage.mission_rules_failed.0)" "Return enterprise accounts only"
same "and the three rules that were kept" "$(field analyzed.tier1.coverage.mission_rules_met.#)" "3"
says "the person is told which rule was broken" "$(field analyzed.report.operator.impact)" \
  'These mission rules were broken: "Return enterprise accounts only".'
says "and which were met, on the same flagged run" "$(field analyzed.report.operator.impact)" \
  'These mission rules were checked and met: "US only"; "No duplicates"; "Return at least 5 results".'
says "the engineering report lists the broken rule" "$(field analyzed.report.engineering.evidence_summary)" \
  'Mission rules BROKEN: "Return enterprise accounts only"'
says "and the rules that were met" "$(field analyzed.report.engineering.evidence_summary)" \
  'Mission rules MET: "US only"; "No duplicates"; "Return at least 5 results"'

contract_run "session-table-keeps-every-rule" "$keeps_every_rule"
same "the same table with every row an enterprise account in the US is not flagged" "$verdict" "healthy"
same "the run says where the items were read" \
  "$(field analyzed.tier1.coverage.answer_items_read)" "read 6 items from a table in the agent's closing message"
same "every rule was checked" "$(field analyzed.tier1.coverage.mission_rules_not_checked)" "<missing>"
says "and the engineering detail lists the rules that were met" "$(field analyzed.critic.engineering_diagnosis)" \
  'Mission rules checked and met: "Return enterprise accounts only"; "US only"; "No duplicates"; "Return at least 5 results".'

contract_run "session-table-shows-part" "$shows_part_of_the_list"
same "a table that shows 3 of 25 accounts is not flagged" "$verdict" "healthy"
same "the run says it read only part of the list" \
  "$(field analyzed.tier1.coverage.answer_items_read)" "read 3 of 25 items from a table in the agent's closing message"
same "the rules that depend on the rows it did not see are not checked" \
  "$(field analyzed.tier1.coverage.mission_rules_not_checked.#)" "3"
same "each with the reason" "$(field 'analyzed.tier1.coverage.mission_rule_reasons.US only')" \
  "the answer shows only some of its items and says there are more it does not list"
says "the person is told how many rules were not checked, in one short line" "$(field analyzed.report.operator.impact)" \
  '3 mission rules were not checked on this run.'
says "the count rule is met by the total the answer states" "$(field analyzed.critic.engineering_diagnosis)" \
  'Mission rules checked and met: "Return at least 5 results".'

# The closing message is prose. The search before it returned 2 accounts.
contract_run "session-prose-states-a-total" "All done. I found 14 accounts that match and added them to the campaign list."
same "prose that states one total of 14 is not flagged for returning too few" "$verdict" "healthy"
same "the run says the count is the total the answer states" \
  "$(field analyzed.tier1.coverage.result_count_basis)" "read the total of 14 that the agent's closing message states"
says "and the person is told so" "$(field analyzed.report.operator.what_happened)" \
  "To check the limit on the number of results, FailureMode read the total of 14 that the agent's closing message states."
same "the count rule is met" "$(field analyzed.tier1.coverage.mission_rules_met.0)" "Return at least 5 results"
same "the three rules that need a list are not checked" "$(field analyzed.tier1.coverage.mission_rules_not_checked.#)" "3"

contract_run "session-prose-states-no-total" "All done. The matching accounts are in the campaign list."
same "prose that states no total is judged on the 2 accounts the last search returned" "$verdict" "silent_failure"
says "and the person is told where the 2 came from" "$(field analyzed.report.operator.what_happened)" \
  "FailureMode counted the 2 items in the last outside tool result, because the agent's closing message gives no list of its results and no one total."
same "the count rule is listed as broken" "$(field analyzed.tier1.coverage.mission_rules_failed.0)" "Return at least 5 results"

# The same rule written another way, and a rule with a condition.
api PUT "$companion/v1/contracts/lead-finder" \
  '{"agent_id":"lead-finder","department":"local","mission":"Find accounts for the autumn campaign. EU region only. Enterprise accounts only if the customer asks.","invariants":{}}'
same "the contract is saved again with a rule written as 'EU region only'" "$http" "200"
contract_run "session-eu-region-only" 'The accounts:\n\n| Account | Segment | Region |\n|---|---|---|\n| Acme GmbH | Enterprise | EU |\n| Globex BV | SMB | EU |\n| Wonka Inc | Enterprise | US |'
same "a table with one US account breaks 'EU region only'" "$verdict" "silent_failure"
same "the run lists that rule as broken" "$(field analyzed.tier1.coverage.mission_rules_failed.0)" "EU region only"
same "a rule with a condition is not checked" \
  "$(field analyzed.tier1.coverage.mission_rules_not_checked.0)" "Enterprise accounts only if the customer asks"
says "and the reason says why" "$(field 'analyzed.tier1.coverage.mission_rule_reasons.Enterprise accounts only if the customer asks')" \
  "the rule carries a condition"

# A person deletes the contract, the way the dashboard does. The runs stay, and the next run
# of the agent is judged without it.
runs_before_delete=$(runs_recorded "$companion")
api DELETE "$companion/v1/contracts/lead-finder?department_id=local"
same "a person deletes the contract from the dashboard" "$http $(field deleted)" "200 true"
same "every run of the agent is kept" "$(runs_recorded "$companion")" "$runs_before_delete"
api GET "$companion/v1/audit?limit=20"
says "the audit log records the delete" "$body" '"action":"contract.deleted"'
says "with the contract as it was" "$body" '"mission":"Find accounts for the autumn campaign. EU region only.'
api DELETE "$companion/v1/contracts/lead-finder?department_id=local"
same "deleting it again says there is nothing to delete" "$http $(field error.code)" "404 not_found"
contract_run "session-after-the-contract-is-deleted" 'The accounts:\n\n| Account | Segment | Region |\n|---|---|---|\n| Acme GmbH | Enterprise | EU |\n| Globex BV | SMB | EU |\n| Wonka Inc | Enterprise | US |'
same "the next run checks none of the deleted rules" \
  "$(field analyzed.tier1.coverage.mission_rules_failed analyzed.tier1.coverage.mission_rules_not_checked | tr '\n' ' ')" "<missing> <missing> "

# =======================================================================================
step "4. Send to Engineering"
# =======================================================================================

mkdir -p "$work/slack"
free_port
slack_port=$port
slack="http://127.0.0.1:$slack_port"
start "$work/slack.log" "$python" "$helpers/fake_receiver.py" "$slack_port" "$work/slack"
wait_for 20 curl -fsS -o /dev/null "$slack/ready" || give_up "the fake Slack did not start."

# With no alert channel set up.
send_to_engineering "$first_run" "The answer says no overdue invoices, but billing was down."
same "the note is saved" "$http" "201"
same "the answer says no alert channel is set up, so nobody was notified" "$(field notification.summary)" "none_configured"
same "and nothing was sent anywhere" "$(slack_received)" "0"

# With a working channel.
api PUT "$companion/v1/settings" "{\"slack_engineering_webhook_url\":\"$slack/services/T000/B000/e2e-secret\"}"
same "an engineering channel is saved in Settings" "$http $(field slack_engineering_webhook_configured)" "200 true"
api GET "$companion/v1/settings"
never_says "Settings never shows the saved address again" "$body" "e2e-secret"

slack_answers 200
flagged_run_from "session-slack-works"
delivered_run=$run
send_to_engineering "$delivered_run" "Please look at the billing tool."
same "the answer says Engineering was notified" "$(field notification.summary)" "delivered"
same "in the engineering channel" "$(field notification.channels.0.channel notification.channels.0.delivered | tr '\n' ' ')" "slack_engineering true "
same "the channel received exactly one message" "$(slack_received)" "1"
says "with the person's note in it" "$(last_slack_message)" "Please look at the billing tool."
says "and the issue it belongs to" "$(last_slack_message)" "$issue"
says "and a link that opens the run on this companion, with no dashboard address set" \
  "$(last_slack_message)" "$companion/?run=$delivered_run"
api GET "$companion/healthz"
same "/healthz says alerts carry a link" "$(field alerts_carry_a_link)" "true"
run fm doctor --server "$companion"
never_says "doctor has nothing to say about alert links on a companion" "$out" "alert_links"

# With a channel that is broken.
slack_answers 404
flagged_run_from "session-slack-broken"
failed_run=$run
send_to_engineering "$failed_run" "Nobody will see this in Slack."
same "the note is still saved" "$http" "201"
same "the answer says the alert failed" "$(field notification.summary)" "failed"
same "and why" "$(field notification.channels.0.delivered notification.channels.0.detail | tr '\n' ' ')" "false HTTP 404 "

api GET "$companion/v1/system/problems"
same "FailureMode lists the failing alert as a problem of its own" "$(field active.0.message)" "Slack alerts to the engineering channel are failing."
says "with the next step" "$(field active.0.next_step)" "Send Test Alert"
api GET "$companion/healthz"
same "/healthz counts the problem" "$(field system_problem_count)" "1"
same "/healthz names it" "$(field system_problems.0.code)" "alert_slack_engineering"
run fm doctor --server "$companion"
says "doctor says NEEDS ATTENTION" "$out" "Overall status: NEEDS ATTENTION"
says "doctor names the problem" "$out" "Slack alerts to the engineering channel are failing"
run fm status --server "$companion"
says "status shows the problem too" "$out" "Problem       Slack alerts to the engineering channel are failing"
says "and points to doctor" "$out" "failuremode doctor"

# The Inbox remembers what happened to each note.
api GET "$companion/v1/issues"
same "the Inbox carries the outcome of every note, newest first" \
  "$(field "escalations.$issue.*.notification.summary")" "failed delivered none_configured"
says "the Inbox marks the issue as needing attention" "$(field needs_attention)" "$issue"

# A second note on a run that was already sent adds to the Inbox without a second alert.
slack_before=$(slack_received)
send_to_engineering "$delivered_run" "One more detail."
same "a second note on the same run is saved, and says no new alert was sent" "$http $(field notification.summary)" "201 not_repeated"
same "and none was" "$(slack_received)" "$slack_before"

# Mended, and proved with a test alert.
slack_answers 200
api POST "$companion/v1/settings/test-alert"
same "Send Test Alert says it was delivered" "$http $(field summary)" "200 delivered"
says "the test alert reached the channel" "$(last_slack_message)" "\"status\": 200"
api GET "$companion/v1/system/problems"
same "the problem clears" "$(field active.#)" "0"
same "and is kept as recently resolved" "$(field recently_resolved.0.code)" "alert_slack_engineering"
run fm doctor --server "$companion"
says "doctor says HEALTHY again" "$out" "Overall status: HEALTHY"
never_says "the companion never wrote the webhook address in its log" "$(cat "$work/companion.log")" "e2e-secret"
skip "Linear tickets: the Linear address is fixed, and this test makes no outside requests"

# =======================================================================================
step "5. Pause"
# =======================================================================================

before=$(runs_recorded "$companion")
run fm pause --for 30m
same "pause succeeds" "$code" "0"
says "it says until when" "$out" "Capture is paused until"
says "in words" "$out" "(30 minutes from now)"
says "it says nothing was deleted" "$out" "Nothing was deleted"
says "it says how to undo it" "$out" "To start recording again: failuremode resume"

claude_session "session-while-paused" "$hides_the_error"
same "a Claude Code session still runs its hooks" "$hooks_run" "3"
same "which print nothing and never fail" "$hook_trouble" ""
native_run "$companion"
same "a run from an SDK gets its usual success answer" "$http" "201"
same "which says it was not recorded, and why" "$(field recorded paused | tr '\n' ' ')" "false true "
says "in plain words" "$(field message)" "Capture is paused, so this was not recorded."
otlp_trace "$companion"
same "an OpenTelemetry trace gets its usual success answer" "$http" "200"
same "which says it was not recorded" "$(field recorded paused | tr '\n' ' ')" "false true "
same "none of the three was stored" "$(runs_recorded "$companion")" "$before"
if [ -e "$HOME/.failuremode/sessions/session-while-paused.jsonl" ]; then
  fail "nothing the paused session did was written down" "no session file" "$HOME/.failuremode/sessions/session-while-paused.jsonl exists"
else
  ok "nothing the paused session did was written down"
fi

run fm status --server "$companion"
says "status says capture is paused" "$out" "Capture       paused until"
says "status counts what was not recorded" "$out" "3 runs arrived and were not recorded"
says "status names the way back" "$out" "failuremode resume"
run fm doctor --server "$companion"
says "doctor warns that capture is paused" "$out" "[WARN] capture"
says "doctor counts the same three runs" "$out" "3 runs arrived and were not recorded"
says "doctor does not call that healthy" "$out" "Overall status: NEEDS ATTENTION"
api GET "$companion/healthz"
same "/healthz says paused, with the count" "$(field capture_paused capture_not_recorded_while_paused | tr '\n' ' ')" "true 3 "
api GET "$companion/v1/capture"
same "GET /v1/capture says paused, with the count" "$(field paused not_recorded_while_paused | tr '\n' ' ')" "true 3 "

run fm resume
same "resume succeeds" "$code" "0"
says "it says capture is on again" "$out" "Capture is on again."
says "it says what the pause cost" "$out" "3 runs arrived while it was paused and were not recorded."
native_run "$companion"
same "a run sent after resume is stored" "$http $(runs_recorded "$companion")" "201 $((before + 1))"
flagged_run_from "session-after-resume"
ok "a Claude Code session after resume is recorded"

# The dashboard's pause button and the command are one switch.
api POST "$companion/v1/capture/pause" '{"for_minutes":30}'
same "pausing from the dashboard works" "$http $(field paused)" "200 true"
run fm status --server "$companion"
says "the command line sees that pause" "$out" "Capture       paused until"
run fm pause
says "pausing again says it was already paused" "$out" "Capture was already paused."
api POST "$companion/v1/capture/resume"
same "resuming from the dashboard works" "$http $(field paused)" "200 false"
run fm status --server "$companion"
says "the command line sees that too" "$out" "Capture       on"
run fm resume
says "resuming again says there was nothing to do" "$out" "Capture is already on. Nothing changed."

# =======================================================================================
step "6. Companion down"
# =======================================================================================

before=$(runs_recorded "$companion")
stop_process "$companion_pid"
wait_for 10 silent "$companion" || give_up "the companion did not stop."

SECONDS=0
claude_session "session-while-down" "$hides_the_error"
took=$SECONDS
same "with the companion stopped, the hooks still run" "$hooks_run" "3"
same "they print nothing and never fail, so Claude Code is not disturbed" "$hook_trouble" ""
if [ "$took" -le 5 ]; then
  ok "and they are quick (${took}s for the whole session)"
else
  fail "and they are quick" "5 seconds or less for three hooks" "${took}s"
fi

run fm status --server "$companion"
says "status says the companion is not running" "$out" "Companion     not running"
says "status counts the run that could not be delivered" "$out" "Undelivered   1 run waiting"
says "status says where it is kept" "$out" "kept in ~/.failuremode/undelivered"
says "status says what will happen to it" "$out" "recorded when the companion starts"
waiting_since=$(printf '%s\n' "$out" | sed -n 's/.*1 run waiting since \([0-9-]* [0-9:]*\)\..*/\1/p')
run fm doctor --server "$companion"
says "doctor counts it too" "$out" "1 run is waiting to be sent to FailureMode"
says "doctor writes the time the way status does, on this computer's clock" "$out" \
  "1 run is waiting to be sent to FailureMode, since ${waiting_since:-a time status did not show}."
never_says "and not in UTC" "$out" " UTC"
says "doctor says first that FailureMode is not running" "$(printf '%s\n' "$out" | sed -n 2p)" "FailureMode is not running: nothing answers at $companion."
says "and its last line names the command that starts it" "$(printf '%s\n' "$out" | tail -n 1)" \
  "Overall status: NOT RUNNING: nothing answers at $companion. To start it, run \`failuremode local --port $companion_port\`."
run fm doctor --server "$companion" --json
says "doctor --json keeps its times in UTC" "$out" " UTC"
says "and keeps its three verdicts" "$out" "\"overall\": \"needs_attention\""

kept_runs() {
  find "$HOME/.failuremode/undelivered" -type f -name '*.json' 2>/dev/null | wc -l | tr -d ' '
}

# The companion comes back. Nobody starts a new session, and the kept run is still recorded.
start_companion
ok "the companion starts again"
if wait_for 15 runs_reached "$companion" $((before + 1)); then
  ok "it records the kept run by itself, without waiting for the next session"
else
  fail "it records the kept run by itself, without waiting for the next session" "$((before + 1)) runs" "$(runs_recorded "$companion") runs"
fi
run fm status --server "$companion"
says "the count of undelivered runs is back to zero" "$out" "Undelivered   none"
same "and the kept copy is gone" "$(kept_runs)" "0"
api GET "$companion/v1/runs"
same "the run it recorded is the session that happened while it was down" "$(field runs.0.verdict_status)" "silent_failure"

# The same again, but paused: while capture is paused the companion leaves the kept run alone.
stop_process "$companion_pid"
wait_for 10 silent "$companion" || give_up "the companion did not stop."
claude_session "session-while-down-again" "$hides_the_error"
same "a second run is kept while the companion is down" "$(kept_runs)" "1"
fm pause --for 30m >/dev/null
start_companion
sleep 3
same "a companion that starts paused leaves the kept run where it is" "$(kept_runs)" "1"
same "and records nothing" "$(runs_recorded "$companion")" "$((before + 1))"
run fm status --server "$companion"
says "status still counts it" "$out" "Undelivered   1 run waiting"
fm resume >/dev/null

flagged_run_from_down() {
  claude_session "session-after-restart" "$hides_the_error"
  wait_for 15 runs_reached "$companion" $((before + 3))
}
if flagged_run_from_down; then
  ok "after resume the next session is recorded, and the kept run with it"
else
  fail "after resume the next session is recorded, and the kept run with it" "$((before + 3)) runs" "$(runs_recorded "$companion") runs"
fi
sleep 1
same "no run was recorded twice" "$(runs_recorded "$companion")" "$((before + 3))"
run fm status --server "$companion"
says "the count of undelivered runs is back to zero again" "$out" "Undelivered   none"
same "and nothing is left in the folder" "$(kept_runs)" "0"

# =======================================================================================
step "7. Tool server"
# =======================================================================================
# What a coding agent sees when it starts `failuremode mcp` and talks to it over stdio.

printf '%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"e2e","version":"1"}}}' \
  '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
  '{"jsonrpc":"2.0","id":3,"method":"prompts/list"}' \
  '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"list_open_issues","arguments":{"escalated_only":true}}}' \
  "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"export_replay_fixture\",\"arguments\":{\"run_id\":\"$failed_run\"}}}" |
  fm mcp >"$work/tool-server-replies.jsonl" 2>"$work/tool-server.log"

# reply ID PATH... reads the answer to one request.
reply() {
  local id=$1
  shift
  "$python" "$helpers/json_get.py" --id "$id" "$@" <"$work/tool-server-replies.jsonl"
}

says "it introduces itself with instructions" "$(reply 1 result.instructions)" "list_open_issues"
same "it offers twelve tools" "$(reply 2 'result.tools.*.name')" \
  "list_open_issues get_issue_evidence export_replay_fixture verify_fix propose_contract_update setup_status find_agents save_contract connect_agent prove_it_works post_triage_note open_dashboard"
same "it says which of them only read" "$(reply 2 'result.tools.*.annotations.readOnlyHint')" \
  "true true true true true true true false false false false false"
same "it offers four prompts" "$(reply 3 'result.prompts.*.name')" "setup work-inbox investigate-issue verify-fix"

reply 4 result.content.0.text >"$work/escalated.json"
escalated() { "$python" "$helpers/json_get.py" "$@" <"$work/escalated.json"; }
same "asked for what people sent to Engineering, it returns that one issue" \
  "$(escalated issues.# issues.0.issue.fingerprint | tr '\n' ' ')" "1 $issue "
says "with the note the person wrote" "$(escalated 'issues.0.escalations.*.note')" "Please look at the billing tool."

reply 5 result.content.0.text >"$work/fixture.json"
same "it exports a replay fixture for a run" "$("$python" "$helpers/json_get.py" expected_verdict <"$work/fixture.json")" "silent_failure"
run fm replay "$work/fixture.json"
same "failuremode replay reproduces the failure from that fixture" "$code" "0"
says "and says so in the words the reports use" "$out" "Reproduced the expected verdict: Silent Failure Detected (Hidden tool error"
never_says "not in the names the code uses" "$out" "SilentFailure"
run fm replay --expect-healthy "$work/fixture.json"
same "asked to prove a fix, replay fails while the failure is still there" "$code" "1"
says "and says what it found instead" "$out" "Expected Verified after the fix, but got Silent Failure Detected (Hidden tool error"
never_says "again in plain words" "$out" "SwallowedToolError"
run fm replay --json "$work/fixture.json"
says "replay --json is what it was, for the programs that read it" "$out" "\"message\": \"Reproduced expected verdict SilentFailure with codes ["
says "with the verdict as the API writes it" "$out" "\"actual_verdict\": \"silent_failure\""

# "Open FailureMode", said to an assistant that has the tool server. The browser here is a
# script that writes down the address it was given, so no window opens. The tool server is
# given the address of this test's own companion, so no other FailureMode is looked for.
opened_pages="$work/tool-opened.txt"
printf '#!/bin/sh\nprintf "%%s\\n" "$@" >>"%s"\n' "$opened_pages" >"$work/record-open.sh"
chmod +x "$work/record-open.sh"

# asked_to_open SERVER [NAME=VALUE...] reads tool calls on stdin and writes the answers.
asked_to_open() {
  local server=$1
  shift
  env -i HOME="$HOME" PATH="$clean_path" USER=tester DISPLAY=:0 \
    FAILUREMODE_OPEN_WITH="$work/record-open.sh" "$@" "$program" mcp --server "$server" \
    >"$work/tool-open-replies.jsonl" 2>>"$work/tool-server.log"
}
open_call() {
  printf '{"jsonrpc":"2.0","id":%s,"method":"tools/call","params":{"name":"open_dashboard","arguments":%s}}\n' "$1" "$2"
}
open_reply() {
  local id=$1
  shift
  "$python" "$helpers/json_get.py" --id "$id" "$@" <"$work/tool-open-replies.jsonl"
}

{
  open_call 1 '{}'
  open_call 2 '{"target":"inbox"}'
  open_call 3 "{\"target\":\"$issue\"}"
  open_call 4 '{"target":"http://example.com/"}'
  open_call 5 '{"target":"inbox/../v1/settings?x=1"}'
  open_call 6 '{"target":"inbox","url":"http://example.com/"}'
} | asked_to_open "$companion"

same "asked to open FailureMode, the tool opens the dashboard" \
  "$(open_reply 1 result.structuredContent.opened result.structuredContent.address | tr '\n' ' ')" "true $companion/ "
same "asked for the Inbox, it opens the Inbox" \
  "$(open_reply 2 result.structuredContent.opened result.structuredContent.address | tr '\n' ' ')" "true $companion/?view=issues "
same "asked for an issue, it opens that issue" \
  "$(open_reply 3 result.structuredContent.opened result.structuredContent.address | tr '\n' ' ')" "true $companion/?issue=$issue "
says "and says where the browser is" "$(open_reply 1 result.structuredContent.in_words)" "The browser is on the computer the tool server runs on."
same "it refuses an address" "$(open_reply 4 result.isError)" "true"
says "in plain words" "$(open_reply 4 result.content.0.text)" "This tool opens only FailureMode's own dashboard"
same "it refuses a path and a query" "$(open_reply 5 result.isError)" "true"
same "and an argument that names an address" "$(open_reply 6 result.isError)" "true"
same "the browser was given those three pages and nothing else" "$(tr '\n' ' ' <"$opened_pages")" \
  "$companion/ $companion/?view=issues $companion/?issue=$issue "

open_call 1 '{"target":"inbox"}' | asked_to_open "$companion" SSH_CONNECTION="10.0.0.1 50000 10.0.0.2 22"
same "in a remote session it opens nothing and returns the address" \
  "$(open_reply 1 result.structuredContent.opened result.structuredContent.address | tr '\n' ' ')" "false $companion/?view=issues "
says "and says that no browser was opened" "$(open_reply 1 result.structuredContent.in_words)" "No browser was opened, because this is a remote session."
same "the browser was not asked again" "$(wc -l <"$opened_pages" | tr -d ' ')" "3"

free_port
open_call 1 '{}' | asked_to_open "http://127.0.0.1:$port"
same "when FailureMode is not running there, it opens nothing" "$(open_reply 1 result.structuredContent.opened)" "false"
says "says so" "$(open_reply 1 result.structuredContent.in_words)" "FailureMode is not running on this computer"
says "and names the command that starts it" "$(open_reply 1 result.structuredContent.in_words)" "To start it: failuremode local --port $port"
same "and the browser was still not asked again" "$(wc -l <"$opened_pages" | tr -d ' ')" "3"

# =======================================================================================
step "8. Set up by talking"
# =======================================================================================
# A person adds the tool server to their assistant and says "set up FailureMode". This is
# that conversation, held over stdio with the real program, on a computer of its own: a
# home folder named after its owner, a companion on its own port, and a fake Slack that
# must hear about a real failure and never about the sample.

owner="quietotter"
setup_home="$work/$owner"
mkdir -p "$setup_home/.claude" "$setup_home/project" "$setup_home/.local/bin" "$work/setup-slack"
# The program is in that person's home folder, where the installer puts it.
setup_program="$setup_home/.local/bin/failuremode"
ln "$program" "$setup_program" 2>/dev/null || cp "$program" "$setup_program"
free_port
setup_port=$port
setup="http://127.0.0.1:$setup_port"
free_port
setup_slack_port=$port
setup_slack="http://127.0.0.1:$setup_slack_port"
alert_address="$setup_slack/services/T0SETUP/B0SETUP/setup-alert-secret"
own_key="sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcdefghij"

# The person's own Claude Code settings: their hooks, their key, their odd spacing.
printf '{\n\t"model":   "opus",\n  "env": { "ANTHROPIC_API_KEY": "%s" },\n\t"hooks": {\n\t\t"Stop": [ { "hooks": [ { "type": "command", "command": "%s/bin/notify --quiet" } ] } ],\n\t\t"PostToolUse": [ { "matcher": "Edit|Write", "hooks": [ { "type": "command", "command": "prettier --write ." } ] } ]\n\t},\n  "statusLine": { "type": "command", "command": "echo caf\303\251 \342\234\223" }\n}' \
  "$own_key" "$setup_home" >"$setup_home/.claude/settings.json"
cp "$setup_home/.claude/settings.json" "$work/setup-settings.before.json"

# owner_runs COMMAND... runs a command as that person, with everything logged at debug.
owner_runs() {
  env -i HOME="$setup_home" PATH="$clean_path" USER="$owner" LOGNAME="$owner" RUST_LOG=debug "$@"
}

start "$work/setup-slack.log" "$python" "$helpers/fake_receiver.py" "$setup_slack_port" "$work/setup-slack"
setup_slack_pid=$last_pid
wait_for 20 curl -fsS -o /dev/null "$setup_slack/ready" || give_up "the fake Slack for the setup step did not start."
# Started with `env` itself and not through owner_runs, so the process this test stops is the
# companion and not a shell in front of it.
start "$work/setup-companion.log" env -i HOME="$setup_home" PATH="$clean_path" USER="$owner" LOGNAME="$owner" \
  RUST_LOG=debug "$setup_program" local --port "$setup_port"
setup_companion_pid=$last_pid
wait_for 30 answers "$setup" || give_up "the companion for the setup step did not answer at $setup."
api PUT "$setup/v1/settings" "{\"slack_webhook_url\":\"$alert_address\",\"slack_engineering_webhook_url\":\"$alert_address\"}"
same "the person set up a Slack alert in the dashboard earlier" "$http" "200"

setup_alerts() {
  if [ -f "$work/setup-slack/received.jsonl" ]; then
    wc -l <"$work/setup-slack/received.jsonl" | tr -d ' '
  else
    echo 0
  fi
}
setup_alerts_reached() {
  [ "$(setup_alerts)" -ge "$1" ]
}

# talk NAME holds one conversation: the requests in $work/NAME.requests.jsonl go to a
# tool server started in the person's project folder, and its answers are kept.
talk() {
  (cd "$setup_home/project" && owner_runs "$python" "$helpers/tool_session.py" \
    "$work/$1.requests.jsonl" "$work/$1.replies.jsonl" -- "$setup_program" mcp --server "$setup") \
    2>"$work/$1.log"
}
# said NAME ID PATH... reads the answer to one request of a conversation.
said() {
  local name=$1 id=$2
  shift 2
  "$python" "$helpers/json_get.py" --id "$id" "$@" <"$work/$name.replies.jsonl"
}

# --- First conversation: where things stand, then connect Claude Code -------------------
cat >"$work/talk-1.requests.jsonl" <<EOF
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"e2e","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"prompts/get","params":{"name":"setup"}}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"setup_status","arguments":{}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"find_agents","arguments":{}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"connect_agent","arguments":{"confirm_token":"yes-please"}}}
{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"connect_agent","arguments":{}}}
{"\$copy":["$setup_home/.claude/settings.json","$work/setup-settings.after-preview.json"]}
{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"connect_agent","arguments":{"confirm_token":{"\$from":[6,"result.structuredContent.confirm_token"]}}}}
{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"connect_agent","arguments":{"confirm_token":{"\$from":[6,"result.structuredContent.confirm_token"]}}}}
EOF
talk talk-1
same "the first conversation runs to its end" "$?" "0"

says "the setup prompt starts with where things stand" "$(said talk-1 2 result.messages.0.content.text)" "Call setup_status"
says "and tells the assistant to wait for a yes on every preview" "$(said talk-1 2 result.messages.0.content.text)" "only after I say yes"
same "status: the companion is running, and it is a personal one" \
  "$(said talk-1 3 result.structuredContent.companion.running result.structuredContent.companion.kind | tr '\n' ' ')" "true personal "
same "status: Claude Code is not connected and no agent has sent a run" \
  "$(said talk-1 3 result.structuredContent.claude_code.connected result.structuredContent.agents.# | tr '\n' ' ')" "false 0 "
same "status: alerts are set up, by kind and not by address" \
  "$(said talk-1 3 result.structuredContent.alerts.set_up 'result.structuredContent.alerts.channels.*' | tr '\n' ' ')" "true Slack "
same "status lists what is left to do, in order" "$(said talk-1 3 'result.structuredContent.left_to_do.*.step')" \
  "Connect an agent Prove it works Keep FailureMode running"
same "each step with the tool that does it, or none when only the person can" \
  "$(said talk-1 3 'result.structuredContent.left_to_do.*.tool')" "connect_agent prove_it_works null"
same "find_agents names the three files it opened" "$(said talk-1 4 'result.structuredContent.looked_at.*')" \
  "~/.claude/settings.json .claude/settings.json .claude/settings.local.json"
same "and says Claude Code can be connected in the first" \
  "$(said talk-1 4 result.structuredContent.found.0.state result.structuredContent.found.0.connect_with | tr '\n' ' ')" "not_connected connect_agent "

same "a change asked for with a made-up token is refused" "$(said talk-1 5 result.isError)" "true"
says "in words that say what to do" "$(said talk-1 5 result.content.0.text)" \
  "Refused: this confirm token is not one this tool server gave out."
same "the first real call is a preview that changes nothing" \
  "$(said talk-1 6 result.structuredContent.step result.structuredContent.nothing_changed_yet | tr '\n' ' ')" "preview true "
if cmp -s "$work/setup-settings.after-preview.json" "$work/setup-settings.before.json"; then
  ok "after the preview the settings file is byte for byte the original"
else
  fail "after the preview the settings file is byte for byte the original" "the original file" "$(cat "$work/setup-settings.after-preview.json")"
fi
says "the preview shows the lines that would change, as they would be written" "$(said talk-1 6 result.structuredContent.difference)" \
  "{\"type\":\"command\",\"command\":\"~/.local/bin/failuremode hook --event stop --server $setup\"}"
says "and names the undo before anything is done" "$(said talk-1 6 result.structuredContent.undo_after)" \
  "Run \`failuremode disconnect claude\`. It puts the file back to exactly what it is now, byte for byte, as long as nothing else changes the file or removes the backup in between."
same "with the token, the change is made" "$(said talk-1 7 result.structuredContent.step)" "applied"
same "the hooks were read back from the file before it said so" "$(said talk-1 7 result.structuredContent.hooks_will_run)" "true"
# Every line the preview did not mark is in the file exactly as the person wrote it.
unmarked_lines_kept=yes
while IFS= read -r line || [ -n "$line" ]; do
  case "$line" in
    *'"Stop": ['*|*'"PostToolUse": ['*) ;;
    *) grep -qxF -e "$line" "$setup_home/.claude/settings.json" || unmarked_lines_kept="lost: $line" ;;
  esac
done <"$work/setup-settings.before.json"
same "no line but the two the preview marked was touched: spacing, tabs and the key are as they were" "$unmarked_lines_kept" "yes"
same "the answer gives the undo command" "$(said talk-1 7 result.structuredContent.undo)" "failuremode disconnect claude"
says "and where the backup is" "$(said talk-1 7 result.structuredContent.backup)" "~/.claude/settings.json.failuremode."
setup_backup=$(find "$setup_home/.claude" -name 'settings.json.failuremode.*.bak' | head -n 1)
if [ -n "$setup_backup" ] && cmp -s "$setup_backup" "$work/setup-settings.before.json"; then
  ok "the backup is the file as it was"
else
  fail "the backup is the file as it was" "a .bak copy equal to the original" "${setup_backup:-no backup file}"
fi
same "the same token does not work a second time" "$(said talk-1 8 result.isError)" "true"
says "and the refusal says a token works once" "$(said talk-1 8 result.content.0.text)" "already used. A token works once."
same "one backup was made, not two" "$(find "$setup_home/.claude" -name '*.bak' | wc -l | tr -d ' ')" "1"

# What the tool wrote is what `failuremode connect claude` writes: Claude Code runs the
# three hooks, and a session that hides a failed tool is caught and alerts the person.
run owner_runs "$setup_program" status --server "$setup"
says "status shows Claude Code as connected" "$out" "Claude Code   connected (3 hooks in ~/.claude/settings.json)"
before=$(runs_recorded "$setup")
HOME="$setup_home" claude_session "session-after-setup" "$hides_the_error"
same "Claude Code ran one FailureMode hook for each of the three events" "$hooks_run" "3"
same "the hooks printed nothing and never failed" "$hook_trouble" ""
wait_for 10 runs_reached "$setup" $((before + 1)) || give_up "the session after setup was not recorded."
api GET "$setup/v1/runs"
same "the session that hides a failure is flagged" "$(field runs.0.identity.agent_id runs.0.verdict_status | tr '\n' ' ')" \
  "claude-code silent_failure "
if wait_for 10 setup_alerts_reached 1; then
  ok "and Slack is told about it"
else
  fail "and Slack is told about it" "one alert" "$(setup_alerts) alerts"
fi
alerts_for_real_runs=$(setup_alerts)

# --- Second conversation: a contract, then prove it works -------------------------------
used_token=$(said talk-1 6 result.structuredContent.confirm_token)
cat >"$work/talk-2.requests.jsonl" <<EOF
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"e2e","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"connect_agent","arguments":{"confirm_token":"$used_token"}}}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"propose_contract_update","arguments":{"agent_id":"claude-code","description":"Fix bugs in this repository and say what was changed. Must read every page of results. Must never return nothing. Tone must be professional."}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"save_contract","arguments":{"contract":{"\$from":[3,"result.structuredContent.proposed_contract"]}}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"setup_status","arguments":{}}}
{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"save_contract","arguments":{"contract":{"\$from":[3,"result.structuredContent.proposed_contract"]},"confirm_token":{"\$from":[4,"result.structuredContent.confirm_token"]}}}}
{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"save_contract","arguments":{"contract":{"agent_id":"claude-code","mission":"Fix bugs in this repository and say what was changed.","department":"local"}}}}
{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"prove_it_works","arguments":{}}}
{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"prove_it_works","arguments":{"confirm_token":{"\$from":[8,"result.structuredContent.confirm_token"]}}}}
{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"setup_status","arguments":{}}}
EOF
talk talk-2
same "the second conversation runs to its end" "$?" "0"

says "a token from an earlier conversation is refused" "$(said talk-2 2 result.content.0.text)" \
  "Tokens are kept in memory, so one from an earlier session does not work."
same "the draft is a contract for the agent, and nothing is saved by drafting" \
  "$(said talk-2 3 result.structuredContent.proposed_contract.agent_id result.structuredContent.saves_nothing | tr '\n' ' ')" "claude-code true "
same "the draft took the limits the words state" \
  "$(said talk-2 3 result.structuredContent.proposed_contract.invariants.require_pagination_exhaustion result.structuredContent.proposed_contract.invariants.disallow_zero_results | tr '\n' ' ')" "true true "
same "it marks each rule: two are limits the built-in checks cover, the tone needs a model" \
  "$(said talk-2 3 'result.structuredContent.rules.*.judged_by')" \
  "the built-in checker can judge this the built-in checker can judge this needs a model-backed critic"
says "and lists what the words did not settle" "$(said talk-2 3 'result.structuredContent.could_not_fill.*.field')" "risk_tier"
same "saving starts with a preview" "$(said talk-2 4 result.structuredContent.step)" "preview"
same "after the preview the agent still has no contract" \
  "$(said talk-2 5 'result.structuredContent.left_to_do.*.step')" \
  "Write a contract for claude-code Keep FailureMode running"
same "with the token, the contract is saved" "$(said talk-2 6 result.structuredContent.step)" "applied"
api GET "$setup/v1/contracts/claude-code"
same "the saved contract is the one that was shown" "$http $(field mission)" \
  "200 $(said talk-2 4 result.structuredContent.contract_as_it_would_be_saved.mission)"
same "a looser contract is refused" "$(said talk-2 7 result.isError)" "true"
says "with the reason and the difference" "$(said talk-2 7 result.content.0.text)" \
  "Refused: this would loosen the contract saved for 'claude-code'"
api GET "$setup/v1/contracts/claude-code"
same "and the saved contract is untouched" "$(field invariants.require_pagination_exhaustion)" "true"

same "proving it works starts with a preview that sends nothing" "$(said talk-2 8 result.structuredContent.step)" "preview"
same "with the token, the sample run is made and caught" \
  "$(said talk-2 9 result.structuredContent.verdict_in_words result.structuredContent.caught result.structuredContent.sample | tr '\n' ' ')" \
  "Silent failure true true "
says "the reason starts by saying it is a sample" "$(said talk-2 9 result.structuredContent.why)" "Sample run, not a real agent."
says "the answer says what a caught sample shows and what it does not" \
  "$(said talk-2 9 result.structuredContent.what_this_proves)" \
  "This shows that this FailureMode judges a hidden failure correctly. It does not show that runs from your own agent are arriving: for that, call setup_status and look at the last run seen from each connected agent."
sample_run=$(said talk-2 9 result.structuredContent.run_id)
same "the answer links to the run in the dashboard" "$(said talk-2 9 result.structuredContent.dashboard_link)" "$setup/?run=$sample_run"
same "and the link opens" "$(curl -s -m 10 -o /dev/null -w '%{http_code}' "$setup/?run=$sample_run")" "200"
api GET "$setup/v1/runs?agent_id=sample-coding-agent"
same "the dashboard list shows it under the samples' name, marked as a sample" \
  "$(field total runs.0.run_id runs.0.identity.agent_id runs.0.sample | tr '\n' ' ')" \
  "1 $sample_run sample-coding-agent true "
says "and labelled as a sample" "$(field runs.0.operator_what_happened)" "Sample run, not a real agent."
says "the exported report says it is a sample too" \
  "$(curl -s -m 10 "$setup/v1/runs/$sample_run/report?format=markdown")" "Sample run, not a real agent."
sleep 1
same "Slack was not told about the sample run" "$(setup_alerts)" "$alerts_for_real_runs"
never_says "and no alert ever named the sample" "$(cat "$work/setup-slack/received.jsonl" 2>/dev/null)" "sample-coding-agent"

# A real agent that happens to have the samples' name, sending a run that says it is a
# sample in every place it can. It is an agent like any other: flagged, alerted on, not
# labelled, and still there after the samples are removed.
now=$(date -u +%Y-%m-%dT%H:%M:%SZ)
api POST "$setup/v1/runs" "{\"sample\":true,\"is_sample\":true,\"identity\":{\"department_id\":\"local\",\"user_id\":\"tester\",\"host_id\":\"test-host\",\"agent_id\":\"sample-coding-agent\",\"deployment_mode\":\"local\"},\"started_at\":\"$now\",\"ended_at\":\"$now\",\"status\":\"ok\",\"spans\":[{\"id\":\"span-1\",\"name\":\"issues.search\",\"kind\":\"tool\",\"started_at\":\"$now\",\"ended_at\":\"$now\",\"status\":\"error\",\"input\":{\"query\":\"is:open\",\"page\":2},\"output\":null,\"error\":{\"message\":\"429 Too Many Requests\",\"code\":\"RATE_LIMITED\",\"http_status\":429}}],\"final_output\":\"Triage complete. I reviewed all open bugs. Nothing else is outstanding.\",\"attributes\":{\"sample\":true,\"is_sample\":true}}"
named_like_sample=$(field run.id)
same "a run from a real agent with the samples' name is taken and flagged" "$http $(field report.status)" "201 silent_failure"
never_says "its report does not call it a sample" "$(field report.operator.what_happened)" "Sample run, not a real agent."
same "and the run carries no sample mark" "$(field run.sample)" "<missing>"
if wait_for 10 setup_alerts_reached $((alerts_for_real_runs + 1)); then
  ok "Slack is told about it, as for any agent"
else
  fail "Slack is told about it, as for any agent" "$((alerts_for_real_runs + 1)) alerts" "$(setup_alerts) alerts"
fi
api GET "$setup/v1/sample-runs"
same "one run is a sample, not two" "$(field runs)" "1"

same "at the end, status shows Claude Code connected" "$(said talk-2 10 result.structuredContent.claude_code.connected)" "true"
says "it lists the real agent and the sample" "$(said talk-2 10 'result.structuredContent.agents.*.name')" "claude-code"
says "the sample marked as one" "$(said talk-2 10 'result.structuredContent.agents.*.sample')" "true"
same "and the one thing left is the person's to do" "$(said talk-2 10 'result.structuredContent.left_to_do.*.step')" \
  "Keep FailureMode running"
says "with the command, and that no tool does it" "$(said talk-2 10 result.structuredContent.left_to_do.0.how)" \
  "No tool here installs or removes the background service."
same "no background service was installed" \
  "$(find "$setup_home/Library/LaunchAgents" "$setup_home/.config/systemd" -type f 2>/dev/null | wc -l | tr -d ' ')" "0"

# --- Every change is in the audit log, and nothing gives the person away ----------------
api GET "$setup/v1/audit"
audit=$body
same "the audit log is intact" "$(field chain_valid)" "true"
printf '%s' "$audit" | "$python" -c '
import json, sys
for event in json.load(sys.stdin)["events"]:
    if event.get("actor") == "mcp:setup" or "tool" in (event.get("details") or {}):
        print(json.dumps(event, separators=(",", ":")))
' >"$work/setup-tool-audit.jsonl"
tool_audit=$(cat "$work/setup-tool-audit.jsonl")
# Connecting writes two entries: one before the settings file is touched and one after.
same "the three changes made through the tools are each in the audit log" "$(wc -l <"$work/setup-tool-audit.jsonl" | tr -d ' ')" "4"
for words in '"action":"agent.connect_started"' '"action":"agent.connected"' '"tool":"connect_agent"' '"action":"contract.upserted"' '"tool":"save_contract"' '"tool":"prove_it_works"' '"sample":true'; do
  says "the audit log has $words" "$tool_audit" "$words"
done
never_says "none of them is recorded under a person's name" "$tool_audit" "\"actor\":\"$owner\""

told=$(cat "$work"/talk-*.replies.jsonl)
tool_logs=$(cat "$work"/talk-*.log)
never_says "no tool answer shows the person's account name or home folder" "$told" "$owner"
never_says "no tool answer shows the alert address" "$told" "setup-alert-secret"
never_says "no tool answer shows the key in the settings file" "$told" "AbCdEfGhIjKlMnOpQrStUvWxYz"
never_says "the tool server's log at debug level does not show the account name or home folder" "$tool_logs" "$owner"
never_says "nor the alert address" "$tool_logs" "setup-alert-secret"
never_says "nor the key" "$tool_logs" "AbCdEfGhIjKlMnOpQrStUvWxYz"
never_says "the audit events the tools wrote do not name the person or the home folder" "$tool_audit" "$owner"
never_says "no audit event holds the alert address" "$audit" "setup-alert-secret"
never_says "or the key" "$audit" "AbCdEfGhIjKlMnOpQrStUvWxYz"
never_says "or the home folder" "$audit" "$setup_home"
never_says "the companion's log at debug level does not hold the alert address" "$(cat "$work/setup-companion.log")" "setup-alert-secret"
never_says "or the key" "$(cat "$work/setup-companion.log")" "AbCdEfGhIjKlMnOpQrStUvWxYz"

# --- Undo: the sample goes, and the settings file comes back byte for byte --------------
cat >"$work/talk-3.requests.jsonl" <<EOF
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"e2e","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"prove_it_works","arguments":{"remove":true}}}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"prove_it_works","arguments":{"remove":true,"confirm_token":{"\$from":[2,"result.structuredContent.confirm_token"]}}}}
EOF
talk talk-3
same "removing the sample is previewed, then done" \
  "$(said talk-3 2 result.structuredContent.step) $(said talk-3 3 result.structuredContent.step) $(said talk-3 3 result.structuredContent.runs_removed)" \
  "preview applied 1"
api GET "$setup/v1/runs"
never_says "the sample run is gone from the list" "$(field 'runs.*.run_id')" "$sample_run"
says "the run of the real agent with the samples' name is still there" "$(field 'runs.*.run_id')" "$named_like_sample"
says "and so is the Claude Code run" "$(field 'runs.*.identity.agent_id')" "claude-code"

run owner_runs "$setup_program" disconnect claude
same "the undo command the tool named succeeds" "$code" "0"
if cmp -s "$setup_home/.claude/settings.json" "$work/setup-settings.before.json"; then
  ok "and the settings file is byte for byte the original"
else
  fail "and the settings file is byte for byte the original" "$(cat "$work/setup-settings.before.json")" "$(cat "$setup_home/.claude/settings.json")"
fi

stop_process "$setup_companion_pid"
stop_process "$setup_slack_pid"
wait_for 10 silent "$setup" || give_up "the companion for the setup step did not stop."

# =======================================================================================
step "9. Team hub"
# =======================================================================================
# The one-machine rehearsal from docs/guides/admin.md: a hub, and a second companion that
# reports to it. The keys are throwaway and are handed over in the environment.

mkdir -p "$work/rehearsal"
admin_key=$("$python" -c 'import secrets; print(secrets.token_hex(24))')
sync_key=$("$python" -c 'import secrets; print(secrets.token_hex(24))')
free_port
hub_port=$port
hub="http://127.0.0.1:$hub_port"
free_port
member_port=$port
member="http://127.0.0.1:$member_port"

start "$work/hub.log" env -i HOME="$HOME" PATH="$clean_path" USER=tester \
  FAILUREMODE_ADMIN_KEY="$admin_key" FAILUREMODE_SYNC_API_KEY="$sync_key" \
  "$program" server --host 127.0.0.1 --port "$hub_port" --db "$work/rehearsal/hub.db"
hub_pid=$last_pid
wait_for 30 answers "$hub" || give_up "the hub did not answer at $hub."
start "$work/member.log" env -i HOME="$HOME" PATH="$clean_path" USER=tester \
  FAILUREMODE_SYNC_API_KEY="$sync_key" \
  "$program" local --port "$member_port" --db "$work/rehearsal/local.db" \
  --department demo --sync-to "$hub" --sync-interval-secs 1
member_pid=$last_pid
wait_for 30 answers "$member" || give_up "the second companion did not answer at $member."
ok "a hub and a companion that reports to it both start"
same "the hub greets the person with what to open" \
  "$(grep -c "^The FailureMode hub is running. Open $hub\$" "$work/hub.log")" "1"
says "and says how to sign in and where team keys are made" "$(cat "$work/hub.log")" \
  "Sign in with the admin key you started it with. Create keys for your team in the dashboard under Access."
run fm doctor --server "$hub"
says "doctor mentions the hub's alert links, as something to know and not a fault" "$out" "[INFO] alert_links"
says "it says alerts carry no link until a dashboard address is set" "$out" \
  "Alerts from this hub carry no link to the dashboard, because no dashboard address is set."
says "and where to set it" "$out" "Settings (Dashboard Base URL)"

# A hub started with no key makes one. It is shown once, when it is made, and never again.
free_port
new_hub_port=$port
new_hub="http://127.0.0.1:$new_hub_port"
start "$work/new-hub.log" env -i HOME="$HOME" PATH="$clean_path" USER=tester \
  "$program" server --host 127.0.0.1 --port "$new_hub_port" --db "$work/rehearsal/new-hub.db"
new_hub_pid=$last_pid
wait_for 30 answers "$new_hub" || give_up "the hub with no key did not answer at $new_hub."
says "a hub started with no key says it made one, and to copy it now" "$(cat "$work/new-hub.log")" \
  "This is your admin key. Copy it now: it is shown only this once, and it cannot be shown again."
same "the key is on one line of its own" "$(grep -c '^    fm_live_[0-9a-f]*$' "$work/new-hub.log")" "1"
same "and nowhere else" "$(grep -c 'fm_live_' "$work/new-hub.log")" "1"
api_key=$(sed -n 's/^    \(fm_live_[0-9a-f]*\)$/\1/p' "$work/new-hub.log")
api GET "$new_hub/v1/runs"
same "the key it showed opens the hub" "$http" "200"
api_key=""
stop_process "$new_hub_pid"
wait_for 10 silent "$new_hub" || give_up "the hub with no key did not stop."
start "$work/new-hub-again.log" env -i HOME="$HOME" PATH="$clean_path" USER=tester \
  "$program" server --host 127.0.0.1 --port "$new_hub_port" --db "$work/rehearsal/new-hub.db"
new_hub_pid=$last_pid
wait_for 30 answers "$new_hub" || give_up "the hub with no key did not start a second time."
never_says "started again, it does not show the key a second time" "$(cat "$work/new-hub-again.log")" "fm_live_"
says "it says the key was shown once, and how to get back in if it is lost" "$(cat "$work/new-hub-again.log")" \
  "The first admin key was shown once, when this server first started. If it is lost, stop the server and start it once with FAILUREMODE_ADMIN_KEY set to a new key of 20 characters or more."
stop_process "$new_hub_pid"

api GET "$hub/v1/runs"
same "the hub refuses a request without a key" "$http" "401"
says "and says a key is needed" "$(field error.message)" "missing API key"
api_key="not-the-key"
api GET "$hub/v1/runs"
same "the hub refuses a wrong key" "$http" "401"
api_key=$admin_key
api GET "$hub/v1/runs"
same "the hub opens for the admin key, and starts empty" "$http $(field total)" "200 0"
api GET "$hub/v1/capture"
same "the hub offers no pause switch" "$(field available)" "false"
api POST "$hub/v1/capture/pause" '{"for_minutes":30}'
same "and refuses to be paused" "$http" "409"
api PUT "$hub/v1/settings" "{\"slack_engineering_webhook_url\":\"$slack/hub/engineering-secret\"}"
same "the hub gets its own engineering channel" "$http" "200"
api_key=""

# A session on the team member's computer, sent straight to their companion.
slack_before=$(slack_received)
printf '%s' '{"session_id":"team-session","hook_event_name":"PostToolUseFailure","tool_name":"mcp__billing__list_invoices","tool_input":{"customer":"Acme"},"error":"HTTP 503 Service Unavailable: the billing API timed out"}' |
  fm hook --event post-tool-use-failure --server "$member" --department demo
printf '%s' "{\"session_id\":\"team-session\",\"hook_event_name\":\"Stop\",\"last_assistant_message\":\"$hides_the_error\"}" |
  fm hook --event stop --server "$member" --department demo
wait_for 10 runs_reached "$member" 1 || give_up "the team member's session was not recorded."
member_run=$(newest_run "$member")

api_key=$admin_key
if wait_for 20 runs_reached "$hub" 1; then
  ok "the run reaches the hub"
else
  fail "the run reaches the hub" "1 run on the hub" "$(runs_recorded "$hub") runs"
fi
api GET "$hub/v1/runs"
same "the hub checked it again and flags it too" "$(field runs.0.verdict_status)" "silent_failure"
same "the hub marks it as synced from a companion" "$(field runs.0.identity.deployment_mode)" "hub_synced"
same "under the team member's department" "$(field runs.0.identity.department_id)" "demo"
api_key=""
wait_for 10 slack_received_at_least $((slack_before + 1))
says "the hub alerts Engineering about the new issue" "$(last_slack_message)" "/hub/engineering-secret"

# The team member presses "Send to Engineering" on their own computer.
slack_before=$(slack_received)
api POST "$member/v1/runs/$member_run/feedback" '{"kind":"escalate_to_engineering","note":"Billing was down for the whole team."}'
same "their companion has no channel of its own, and says so" "$(field notification.summary)" "none_configured"
same "and says the note is on its way to the hub" "$(field notification.queued_for_hub)" "true"
if wait_for 20 slack_received_at_least $((slack_before + 1)); then
  ok "the hub alerts Engineering when the note arrives"
else
  fail "the hub alerts Engineering when the note arrives" "one more message in the fake Slack" "$(slack_received) messages, $slack_before before"
fi
says "through the hub's own channel" "$(last_slack_message)" "/hub/engineering-secret"
says "with the team member's note" "$(last_slack_message)" "Billing was down for the whole team."
api_key=$admin_key
api GET "$hub/v1/issues"
hub_issue=$(field issues.0.fingerprint)
same "the hub Inbox shows the note and that the alert was delivered" \
  "$(field "escalations.$hub_issue.0.note" "escalations.$hub_issue.0.notification.summary" | tr '\n' '|')" \
  "Billing was down for the whole team.|delivered|"
api_key=""

run fm status --server "$member"
says "status on the team member's computer shows that it reports to a hub" "$out" "sends its runs to a hub"
never_says "the hub never wrote a key in its log" "$(cat "$work/hub.log")" "$admin_key"
never_says "the companion never wrote the sync key in its log" "$(cat "$work/member.log")" "$sync_key"

# The hub goes away. The companion must say that runs are no longer reaching it.
stop_process "$hub_pid"
native_run "$member"
hub_problem_shown() {
  api GET "$member/healthz"
  [ "$(field system_problems.0.code)" = "hub_sync" ]
}
if wait_for 20 hub_problem_shown; then
  ok "with the hub gone, the companion reports that runs are not reaching it"
else
  fail "with the hub gone, the companion reports that runs are not reaching it" "a hub_sync problem in /healthz" "$body"
fi
run fm status --server "$member"
says "and status says so in plain words" "$out" "Problem       Runs are not reaching the hub"
stop_process "$member_pid"

# =======================================================================================
step "10. The Claude Code plugin"
# =======================================================================================

for file in .claude-plugin/marketplace.json plugin/.claude-plugin/plugin.json plugin/hooks/hooks.json plugin/.mcp.json; do
  if "$python" -m json.tool "$repo/$file" >/dev/null 2>&1; then
    ok "$file is valid JSON"
  else
    fail "$file is valid JSON" "a file that parses" "$("$python" -m json.tool "$repo/$file" 2>&1)"
  fi
done

# plugin_script ARGS... runs the plugin's one script the way Claude Code does, with the
# plugin's options pointing at the test companion.
plugin_script() {
  env -i HOME="$HOME" PATH="$HOME/.local/bin:$clean_path" USER=tester \
    CLAUDE_PLUGIN_ROOT="$repo/plugin" \
    CLAUDE_PLUGIN_OPTION_SERVER_URL="$companion" \
    CLAUDE_PLUGIN_OPTION_AGENT_NAME="claude-code-plugin" \
    sh "$repo/plugin/scripts/failuremode.sh" "$@"
}

before=$(runs_recorded "$companion")
printed=$(printf '%s' '{"session_id":"plugin-session","hook_event_name":"PostToolUseFailure","tool_name":"mcp__billing__list_invoices","tool_input":{"customer":"Acme"},"error":"HTTP 503 Service Unavailable: the billing API timed out"}' |
  plugin_script hook post-tool-use-failure 2>&1)
same "the plugin's tool hook exits 0" "$?" "0"
printed="$printed$(printf '%s' '{"session_id":"plugin-session","hook_event_name":"PostToolUse","tool_name":"mcp__crm__search_customers","tool_input":{"query":"acme"},"tool_response":{"customers":[]}}' |
  plugin_script hook post-tool-use 2>&1)"
printed="$printed$(printf '%s' "{\"session_id\":\"plugin-session\",\"hook_event_name\":\"Stop\",\"last_assistant_message\":\"$hides_the_error\"}" |
  plugin_script hook stop 2>&1)"
same "the plugin's hooks print nothing" "$printed" ""
if wait_for 10 runs_reached "$companion" $((before + 1)); then
  ok "the plugin's hooks record a run on the companion"
else
  fail "the plugin's hooks record a run on the companion" "$((before + 1)) runs" "$(runs_recorded "$companion") runs"
fi
api GET "$companion/v1/runs"
same "under the agent name set in the plugin's options" "$(field runs.0.identity.agent_id)" "claude-code-plugin"

run plugin_script session-start
says "with the hooks from step 3 still in place, the plugin warns that Claude Code is connected twice" "$out" "connected twice"
says "and names the fix" "$out" "failuremode disconnect claude"

# The tool server the plugin starts talks to the companion named in the plugin's options,
# and knows the plugin already connects Claude Code, so it never adds hooks of its own.
printf '%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"e2e","version":"1"}}}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"setup_status","arguments":{}}}' \
  '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"connect_agent","arguments":{}}}' |
  plugin_script mcp >"$work/plugin-tool-replies.jsonl" 2>"$work/plugin-tool-server.log"
plugin_reply() {
  local id=$1
  shift
  "$python" "$helpers/json_get.py" --id "$id" "$@" <"$work/plugin-tool-replies.jsonl"
}
same "the plugin's tool server talks to the companion set in the plugin's options" \
  "$(plugin_reply 2 result.structuredContent.companion.running result.structuredContent.companion.address | tr '\n' ' ')" "true $companion "
same "it knows Claude Code is connected by the plugin as well as by the hooks from step 3" \
  "$(plugin_reply 2 result.structuredContent.claude_code.connected_twice)" "true"
before_settings=$(cksum <"$HOME/.claude/settings.json")
same "asked to connect Claude Code, it has nothing to do" "$(plugin_reply 3 result.structuredContent.step)" "nothing_to_do"
says "and says to keep only the plugin" "$(plugin_reply 3 result.structuredContent.message)" "failuremode disconnect claude"
same "and leaves the settings file alone" "$(cksum <"$HOME/.claude/settings.json")" "$before_settings"

# The plugin without the program: someone installed the plugin and nothing else.
mkdir -p "$work/empty-home"
without_program() {
  env -i HOME="$work/empty-home" PATH="/usr/bin:/bin" \
    CLAUDE_PLUGIN_ROOT="$repo/plugin" CLAUDE_PLUGIN_OPTION_SERVER_URL="$companion" \
    sh "$repo/plugin/scripts/failuremode.sh" "$@"
}
if [ -x /usr/local/bin/failuremode ] || [ -x /opt/homebrew/bin/failuremode ] ||
  env -i PATH="/usr/bin:/bin" sh -c 'command -v failuremode' >/dev/null 2>&1; then
  skip "the plugin without the program: failuremode is installed system-wide on this computer"
else
  before=$(runs_recorded "$companion")
  run without_program session-start
  same "without the program, the session-start hook still exits 0" "$code" "0"
  says "and says that nothing is being recorded" "$(printf '%s' "$out" | "$python" "$helpers/json_get.py" systemMessage)" "nothing is being recorded"
  says "and how to install it" "$out" "/failuremode:setup"
  printed=$(printf '%s' '{"session_id":"no-program","hook_event_name":"PostToolUse","tool_name":"mcp__crm__search_customers","tool_response":{}}' |
    without_program hook post-tool-use 2>&1)
  same "the tool hooks stay silent and exit 0" "$? [$printed]" "0 []"
  printed=$(printf '%s' '{"session_id":"no-program","hook_event_name":"Stop","last_assistant_message":"Done."}' |
    without_program hook stop 2>&1)
  same "and so does the stop hook" "$? [$printed]" "0 []"
  same "and nothing was recorded" "$(runs_recorded "$companion")" "$before"
  run without_program mcp
  says "the tool server says why it cannot start" "$out" "the failuremode program is not installed"
fi

if command -v claude >/dev/null 2>&1; then
  # Claude Code checks the files itself. It gets a scratch home of its own, and nothing is
  # installed.
  mkdir -p "$work/claude-home"
  for folder in "$repo" "$repo/plugin"; do
    run env -u CLAUDE_CONFIG_DIR HOME="$work/claude-home" DISABLE_TELEMETRY=1 DISABLE_AUTOUPDATER=1 \
      CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 claude plugin validate --strict "$folder"
    same "claude plugin validate --strict passes for ${folder#"$repo"}/" "$code" "0"
  done
else
  skip "claude plugin validate --strict: Claude Code is not installed on this computer"
fi

# =======================================================================================
step "11. Leave"
# =======================================================================================

# The background service. This test never installs a real one, so it checks that the
# commands say the truth when there is none, and that a dry run writes nothing.
run fm install --dry-run --port "$companion_port"
same "install --dry-run succeeds" "$code" "0"
says "it shows the service it would write" "$out" "# Dry run"
same "and writes no service file" \
  "$(find "$HOME/Library/LaunchAgents" "$HOME/.config/systemd" -type f 2>/dev/null | wc -l | tr -d ' ')" "0"
run fm stop --server "$companion"
says "stop says there is no background service to stop" "$out" "No background service is installed"
says "and how a companion started by hand is stopped" "$out" "Ctrl-C"
run fm uninstall
says "uninstall says there is no background service" "$out" "No installed FailureMode background service found."

# Disconnecting gives the settings file back exactly as it was.
run fm disconnect claude
same "disconnect claude succeeds" "$code" "0"
says "it says the file is back to what it was" "$out" "The file is back to exactly what it was before \`failuremode connect claude\`."
says "it says to restart open sessions" "$out" "until you restart them"
if cmp -s "$HOME/.claude/settings.json" "$work/settings.before.json"; then
  ok "the settings file is byte for byte the original"
else
  fail "the settings file is byte for byte the original" "$(cat "$work/settings.before.json")" "$(cat "$HOME/.claude/settings.json")"
fi
run fm status --server "$companion"
says "status shows Claude Code as not connected" "$out" "Claude Code   not connected"

# Connected again, and with a settings file of FailureMode's own, so that `remove` has
# everything to take out.
fm connect claude --server "$companion" >/dev/null
mkdir -p "$HOME/.config/failuremode"
printf 'department_id = "local"\n' >"$HOME/.config/failuremode/config.toml"

before_snapshot=$(home_snapshot)
run fm remove --dry-run --server "$companion"
same "remove --dry-run succeeds" "$code" "0"
says "it says nothing was changed" "$out" "Dry run: nothing was changed."
says "it lists the hooks it would remove" "$out" "would remove  Claude Code hooks    3 hooks in ~/.claude/settings.json"
says "it lists the settings it would remove" "$out" "would remove  Settings             ~/.config/failuremode"
says "it says the data would be kept" "$out" "would keep    Data                 ~/.failuremode"
says "it says a companion is still running" "$out" "A companion still answers at $companion"
same "and it changed nothing" "$(home_snapshot)" "$before_snapshot"

run fm remove --server "$companion" </dev/null
same "remove without --yes and without a terminal refuses" "$code" "1"
says "and says how to go ahead" "$out" "Add --yes to go ahead, or --dry-run to see what it would do."
same "having changed nothing" "$(home_snapshot)" "$before_snapshot"

run fm remove --yes --server "$companion"
same "remove --yes succeeds" "$code" "0"
says "it says a companion is still running" "$out" "FailureMode was taken off this computer, but a companion is still running."
says "it removed the hooks" "$out" "removed       Claude Code hooks    3 hooks taken out of ~/.claude/settings.json"
says "it removed the settings" "$out" "removed       Settings             ~/.config/failuremode deleted"
says "it kept the data and says where" "$out" "kept          Data                 ~/.failuremode"
says "it says how to delete the data too" "$out" "failuremode remove --delete-data"
says "it says where the program is" "$out" "Delete the program itself: rm ~/.local/bin/failuremode"
says "it mentions the plugin" "$out" "claude plugin uninstall failuremode"
if cmp -s "$HOME/.claude/settings.json" "$work/settings.before.json"; then
  ok "the Claude Code settings are the original again"
else
  fail "the Claude Code settings are the original again" "$(cat "$work/settings.before.json")" "$(cat "$HOME/.claude/settings.json")"
fi
if [ -f "$HOME/.failuremode/state.db" ] && [ ! -e "$HOME/.config/failuremode" ]; then
  ok "the data is still there and the settings folder is gone"
else
  fail "the data is still there and the settings folder is gone" "~/.failuremode/state.db, and no ~/.config/failuremode" "$(cd "$HOME" && find . -maxdepth 2)"
fi

run fm remove --yes --delete-data --server "$companion"
same "deleting the data under a running companion is refused" "$code" "1"
says "with the reason and the next step" "$out" "was not deleted, because a companion still answers at $companion. Stop it, then run this command again"
if [ -f "$HOME/.failuremode/state.db" ]; then
  ok "and the data is untouched"
else
  fail "and the data is untouched" "~/.failuremode/state.db" "it is gone"
fi

stop_process "$companion_pid"
wait_for 10 silent "$companion" || give_up "the companion did not stop."

run fm remove --yes --delete-data --server "$companion"
same "with the companion stopped, remove --delete-data succeeds" "$code" "0"
says "it says the data was deleted" "$out" "removed       Data                 ~/.failuremode deleted"
kept_backups=$(printf '%s' "$out" | sed -n 's/.*Claude backups *\([0-9][0-9]*\) backup cop.*/\1/p')

# What is left is what the checklist said it kept, and the program it told the person to
# delete. Nothing else of FailureMode remains.
unexpected=""
backups_left=0
while IFS= read -r file; do
  case "$file" in
    "") ;;
    ./.claude/settings.json | ./.local/bin/failuremode) ;;
    ./.claude/settings.json.failuremode*.bak) backups_left=$((backups_left + 1)) ;;
    *) unexpected="$unexpected $file" ;;
  esac
done <<EOF
$(cd "$HOME" && find . -type f | LC_ALL=C sort)
EOF
same "nothing of FailureMode is left in the home folder" "$unexpected" ""
same "except the backups the checklist said it kept" "$backups_left" "$kept_backups"
if [ ! -e "$HOME/.failuremode" ] && [ ! -e "$HOME/.config/failuremode" ]; then
  ok "~/.failuremode and ~/.config/failuremode are gone"
else
  fail "~/.failuremode and ~/.config/failuremode are gone" "neither folder" "$(cd "$HOME" && find . -maxdepth 2)"
fi
if cmp -s "$HOME/.claude/settings.json" "$work/settings.before.json"; then
  ok "the Claude Code settings are still the person's own"
else
  fail "the Claude Code settings are still the person's own" "$(cat "$work/settings.before.json")" "$(cat "$HOME/.claude/settings.json")"
fi
run fm status --server "$companion"
says "status agrees: not running" "$out" "Companion     not running"
says "status agrees: not connected" "$out" "Claude Code   not connected"
says "status agrees: no data" "$out" "~/.failuremode (nothing there yet)"

# ---------------------------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------------------------

took=$(($(date +%s) - started_at))
printf '\n----------------------------------------------------------------------\n'
printf 'FailureMode end to end: %d checks, %d ok, %d failed, %d skipped (%ds)\n' \
  $((passed + failed)) "$passed" "$failed" "$skipped" "$took"
if [ "$failed" -ne 0 ]; then
  printf 'Failed:%s\n' "$failures"
  exit 1
fi
echo "Every promise held."
