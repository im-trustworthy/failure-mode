#!/bin/sh
# Checks that a built `failuremode` program is fit to ship. The release workflow runs this
# on every binary, on the kind of machine it was built for, before anything is published.
#
#   sh scripts/smoke-test.sh <path to failuremode> <expected version> [port]
#
# It checks three things:
#   1. `failuremode --version` prints the expected version.
#   2. `failuremode local` starts on a spare port with a scratch database and answers /healthz.
#   3. The page it serves is the real dashboard, not the "Dashboard not built" placeholder.
#
# It uses a scratch HOME and a scratch database, and removes both when it ends. It ignores
# any FAILUREMODE_* settings in your shell, and it stops only the process it started.

set -eu

if [ "$#" -lt 2 ]; then
  echo "usage: sh scripts/smoke-test.sh <path to failuremode> <expected version> [port]" >&2
  exit 2
fi

binary=$1
expected_version=$2
port=${3:-43180}
url="http://127.0.0.1:$port"

if [ ! -x "$binary" ]; then
  echo "smoke test: $binary is not a program that can be run." >&2
  exit 2
fi
case "$binary" in
  /*) ;;
  *) binary="$(pwd)/$binary" ;;
esac

scratch=$(mktemp -d)
server_pid=""

cleanup() {
  if [ -n "$server_pid" ]; then
    kill "$server_pid" 2>/dev/null || true
    wait "$server_pid" 2>/dev/null || true
  fi
  rm -rf "$scratch"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

failed() {
  echo "smoke test FAILED: $1" >&2
  if [ -s "$scratch/server.log" ]; then
    echo "--- what the program printed ---" >&2
    tail -n 40 "$scratch/server.log" >&2
  fi
  exit 1
}

# 1. The version.
reported=$("$binary" --version) || failed "'$binary --version' did not run."
if [ "$reported" != "failuremode $expected_version" ]; then
  failed "expected 'failuremode $expected_version', but the program reports '$reported'."
fi
echo "ok: --version prints '$reported'"

# 2. Start it and wait for /healthz. Settings from the surrounding shell are left out, so the
# program under test talks to nothing but this scratch folder.
mkdir "$scratch/home"
env -i HOME="$scratch/home" PATH="/usr/bin:/bin" \
  "$binary" local --host 127.0.0.1 --port "$port" --db "$scratch/smoke.db" \
  >"$scratch/server.log" 2>&1 &
server_pid=$!

healthy="no"
tries=0
while [ "$tries" -lt 60 ]; do
  if ! kill -0 "$server_pid" 2>/dev/null; then
    failed "the program exited before it answered on port $port."
  fi
  if curl -fsS "$url/healthz" >"$scratch/healthz.json" 2>/dev/null; then
    healthy="yes"
    break
  fi
  tries=$((tries + 1))
  sleep 0.5
done
if [ "$healthy" != "yes" ]; then
  failed "no answer from $url/healthz after 30 seconds."
fi
if ! kill -0 "$server_pid" 2>/dev/null; then
  failed "something else answered on port $port, and the program under test had exited."
fi
if ! grep -q '"status":"ok"' "$scratch/healthz.json"; then
  failed "/healthz did not say the status is ok: $(cat "$scratch/healthz.json")"
fi
if ! grep -q "\"version\":\"$expected_version\"" "$scratch/healthz.json"; then
  failed "/healthz reports a different version: $(cat "$scratch/healthz.json")"
fi
echo "ok: started on port $port and /healthz says the status is ok"

# 3. The dashboard is built into the program.
curl -fsS "$url/" >"$scratch/index.html" 2>/dev/null || failed "the dashboard page at $url/ did not load."
if grep -q "Dashboard not built" "$scratch/index.html"; then
  failed "the program was built without the dashboard. Build web/ first, then build the program."
fi
if ! grep -qi "<html" "$scratch/index.html"; then
  failed "the page at $url/ is not the dashboard."
fi
echo "ok: the dashboard is built in"

echo "Smoke test passed for $binary"
