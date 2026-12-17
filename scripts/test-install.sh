#!/bin/sh
# Tests scripts/install.sh against pretend releases served from this computer.
#
#   sh scripts/test-install.sh [path to a real failuremode program]
#
# It builds release folders laid out the way the release workflow publishes them (the
# archive for this computer, SHA256SUMS and install.sh side by side), serves them with
# `python3 -m http.server` on 127.0.0.1, and runs the installer against them with a scratch
# HOME. It never touches your real home folder and never contacts GitHub.
#
# With no argument, a small stand-in script plays the part of the program. Give the path to
# a real `failuremode` to install that one and run it.
#
# Optional settings:
#   TEST_INSTALL_PORT    The port to serve on. Default: any free port.
#   TEST_INSTALL_SHELLS  The shells to run the installer with. Default: "sh bash dash",
#                        leaving out any that are not installed.

set -eu

here=$(cd "$(dirname "$0")" && pwd)
repo_root=$(cd "$here/.." && pwd)
installer="$here/install.sh"
real_program=${1:-}
port=${TEST_INSTALL_PORT:-}
shells=${TEST_INSTALL_SHELLS:-sh bash dash}

python=$(command -v python3) || {
  echo "These tests need python3 to serve the pretend releases." >&2
  exit 2
}

# From here on, only the system folders are searched for tools, so a copy of failuremode
# that is installed on this computer cannot take part in the tests.
system_path="/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
PATH="$system_path"
export PATH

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
    echo "These tests run on macOS and Linux, on x86_64 and arm64." >&2
    exit 2
    ;;
esac
archive="failuremode-$target.tar.gz"

work=$(mktemp -d)
server_pid=""

stop_server() {
  if [ -n "$server_pid" ]; then
    kill "$server_pid" 2>/dev/null || true
    wait "$server_pid" 2>/dev/null || true
    server_pid=""
  fi
}

cleanup() {
  stop_server
  rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# ---------------------------------------------------------------------------------------
# Building the pretend releases
# ---------------------------------------------------------------------------------------

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{ print $1 }'
  else
    shasum -a 256 "$1" | awk '{ print $1 }'
  fi
}

# make_program FILE VERSION writes a stand-in for the real program. It answers --version.
make_program() {
  cat >"$1" <<EOF
#!/bin/sh
if [ "\${1:-}" = "--version" ]; then
  echo "failuremode $2"
  exit 0
fi
echo "This is a stand-in used by the installer tests." >&2
exit 64
EOF
  chmod 755 "$1"
}

# make_program_with_open FILE VERSION writes a stand-in for a release that has `open`.
# `open --print` succeeds only when TEST_RUNNING=yes, as if FailureMode were running.
# `open` and `local --open` only print a line: the stand-in starts nothing and opens nothing.
# When TEST_CALLS names a file, every call is added to it as one line.
make_program_with_open() {
  cat >"$1" <<END_OF_STAND_IN
#!/bin/sh
if [ -n "\${TEST_CALLS:-}" ]; then
  printf '%s\n' "\$*" >>"\$TEST_CALLS"
fi
case "\$*" in
  --version)
    echo "failuremode $2"
    exit 0
    ;;
  "open --help")
    echo "stand-in: open opens the dashboard"
    exit 0
    ;;
  "open --print")
    if [ "\${TEST_RUNNING:-}" = "yes" ]; then
      echo "stand-in: FailureMode is running"
      exit 0
    fi
    exit 1
    ;;
  open)
    echo "stand-in: open was called"
    exit 0
    ;;
  "local --open")
    echo "stand-in: local --open was called"
    exit 0
    ;;
esac
echo "This is a stand-in used by the installer tests." >&2
exit 64
END_OF_STAND_IN
  chmod 755 "$1"
}

# make_release FOLDER PROGRAM lays out one release the way the workflow publishes it.
make_release() {
  mkdir -p "$1" "$work/pack/failuremode-$target"
  cp "$2" "$work/pack/failuremode-$target/failuremode"
  cp "$repo_root/LICENSE-MIT" "$repo_root/LICENSE-APACHE" "$work/pack/failuremode-$target/"
  COPYFILE_DISABLE=1 tar -C "$work/pack" -czf "$1/$archive" "failuremode-$target"
  rm -rf "$work/pack"
  cp "$installer" "$1/install.sh"
  {
    printf '%s  %s\n' "$(sha256_of "$1/$archive")" "$archive"
    printf '%s  %s\n' "$(sha256_of "$1/install.sh")" "install.sh"
  } >"$1/SHA256SUMS"
}

root="$work/releases"
mkdir -p "$root" "$work/programs"

make_program "$work/programs/old" "0.0.9"
if [ -n "$real_program" ]; then
  new_program=$real_program
  new_version=$("$real_program" --version)
  new_version=${new_version#failuremode }
else
  make_program_with_open "$work/programs/new" "0.1.0"
  new_program="$work/programs/new"
  new_version="0.1.0"
fi
cat >"$work/programs/broken" <<'EOF'
#!/bin/sh
echo "pretend failure: this program cannot start here" >&2
exit 1
EOF
chmod 755 "$work/programs/broken"

# An older release, the newest release, and the newest release again under "latest".
make_release "$root/download/v0.0.9" "$work/programs/old"
make_release "$root/download/v$new_version" "$new_program"
mkdir -p "$root/latest"
cp -R "$root/download/v$new_version" "$root/latest/download"

# A release whose archive was changed after the checksums were written.
make_release "$root/download/v0.0.1-tampered" "$work/programs/old"
echo "one extra line" >>"$root/download/v0.0.1-tampered/$archive"

# A release that has builds, but none for this computer.
make_release "$root/download/v0.0.2-elsewhere" "$work/programs/old"
rm "$root/download/v0.0.2-elsewhere/$archive"
echo "0000000000000000000000000000000000000000000000000000000000000000  failuremode-other.tar.gz" \
  >"$root/download/v0.0.2-elsewhere/SHA256SUMS"

# A release whose checksum list names the archive, but the archive itself is not there.
make_release "$root/download/v0.0.3-incomplete" "$work/programs/old"
rm "$root/download/v0.0.3-incomplete/$archive"

# A release whose program does not start.
make_release "$root/download/v0.0.4-broken" "$work/programs/broken"

# A release that has `open`, for the cases that answer a question at a terminal. Those cases
# always install this stand-in, even when a real program was given, so they never start
# FailureMode or open a browser.
make_program_with_open "$work/programs/asks" "0.0.7"
make_release "$root/download/v0.0.7-asks" "$work/programs/asks"

# A mirror that has no releases at all.
mkdir -p "$root/empty"

# A pretend terminal. It runs a command with a terminal of its own, types the answer when
# the question ([y/N]) shows up, and prints everything the command printed. After 60 seconds
# it stops the command and says so, so a case that waits forever cannot hang the tests.
cat >"$work/pretend-terminal.py" <<'END_OF_PRETEND_TERMINAL'
import os
import pty
import select
import signal
import sys
import time

answer = sys.argv[1]
command = sys.argv[2:]

pid, fd = pty.fork()
if pid == 0:
    try:
        os.execvp(command[0], command)
    finally:
        os._exit(127)

printed = b""
answered = False
timed_out = False
deadline = time.monotonic() + 60
while True:
    left = deadline - time.monotonic()
    if left <= 0:
        timed_out = True
        os.kill(pid, signal.SIGKILL)
        break
    ready, _, _ = select.select([fd], [], [], min(left, 1.0))
    if not ready:
        continue
    try:
        chunk = os.read(fd, 4096)
    except OSError:
        break
    if not chunk:
        break
    printed += chunk
    if not answered and b"[y/N]" in printed:
        os.write(fd, answer.encode() + b"\n")
        answered = True

_, wait_status = os.waitpid(pid, 0)
os.close(fd)
sys.stdout.write(printed.decode("utf-8", "replace").replace("\r\n", "\n"))
if timed_out:
    sys.stdout.write("\nTIMED OUT: the command was still running after 60 seconds and was stopped.\n")
    sys.exit(124)
if os.WIFEXITED(wait_status):
    sys.exit(os.WEXITSTATUS(wait_status))
sys.exit(128 + os.WTERMSIG(wait_status))
END_OF_PRETEND_TERMINAL

# ---------------------------------------------------------------------------------------
# Serving them
# ---------------------------------------------------------------------------------------

if [ -z "$port" ]; then
  port=$("$python" -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
fi
case "$port" in
  4318 | 4319 | 4320)
    echo "Ports 4318 to 4320 are FailureMode's own. Choose another port for the tests." >&2
    exit 2
    ;;
esac
base_url="http://127.0.0.1:$port"

"$python" -m http.server "$port" --bind 127.0.0.1 --directory "$root" >"$work/server.log" 2>&1 &
server_pid=$!
tries=0
until curl -fsS "$base_url/latest/download/SHA256SUMS" >/dev/null 2>&1; do
  tries=$((tries + 1))
  if [ "$tries" -ge 50 ] || ! kill -0 "$server_pid" 2>/dev/null; then
    echo "The test server did not start on port $port:" >&2
    cat "$work/server.log" >&2
    exit 2
  fi
  sleep 0.2
done

# ---------------------------------------------------------------------------------------
# Running one case and checking what happened
# ---------------------------------------------------------------------------------------

total=0
failures=0
problems=""
status=0
output=""

# run_install [NAME=value ...] runs the installer in a clean environment, with the given
# settings added. It sets $status to the exit code and $output to everything printed.
run_install() {
  status=0
  output=$(env -i PATH="$run_path" HOME="$home" SHELL="/bin/zsh" \
    FAILUREMODE_DOWNLOAD_BASE="$base_url" "$@" "$shell_path" "$installer" 2>&1) || status=$?
}

# run_at_terminal ANSWER [NAME=value ...] runs the installer in the pretend terminal and
# types ANSWER at the question. It installs the v0.0.7-asks stand-in unless the settings
# name another version, and the stand-in writes each call it gets to $calls.
run_at_terminal() {
  answer=$1
  shift
  : >"$calls"
  status=0
  output=$("$python" "$work/pretend-terminal.py" "$answer" env -i PATH="$run_path" HOME="$home" \
    SHELL="/bin/zsh" TERM="dumb" FAILUREMODE_DOWNLOAD_BASE="$base_url" \
    FAILUREMODE_VERSION=v0.0.7-asks TEST_CALLS="$calls" "$@" "$shell_path" "$installer" 2>&1) || status=$?
}

begin() {
  case_name="$shell: $1"
  problems=""
  run_path="$system_path"
}

problem() {
  problems="$problems
    $1"
}

expect_status() {
  if [ "$status" -ne "$1" ]; then problem "the exit code was $status, expected $1"; fi
}

expect_failure() {
  if [ "$status" -eq 0 ]; then problem "the exit code was 0, expected a failure"; fi
  expect_text "Nothing was installed or changed."
}

expect_text() {
  case "$output" in
    *"$1"*) ;;
    *) problem "the output does not say: $1" ;;
  esac
}

expect_no_text() {
  case "$output" in
    *"$1"*) problem "the output should not say: $1" ;;
  esac
}

# expect_version FILE VERSION checks that FILE is installed and reports VERSION.
expect_version() {
  if [ ! -x "$1" ]; then
    problem "$1 is not installed"
  elif [ "$("$1" --version 2>&1)" != "failuremode $2" ]; then
    problem "$1 reports '$("$1" --version 2>&1)', expected 'failuremode $2'"
  fi
}

# expect_call ARGUMENTS checks that the stand-in was run with exactly ARGUMENTS.
expect_call() {
  if ! grep -qxF -- "$1" "$calls"; then problem "the program was not run as: failuremode $1"; fi
}

# expect_no_call ARGUMENTS checks that the stand-in was never run with exactly ARGUMENTS.
expect_no_call() {
  if grep -qxF -- "$1" "$calls"; then problem "the program should not have been run as: failuremode $1"; fi
}

expect_no_leftovers() {
  for leftover in "$1"/.failuremode-new-*; do
    if [ -e "$leftover" ]; then problem "a half-installed file was left behind: $leftover"; fi
  done
}

finish() {
  total=$((total + 1))
  if [ -z "$problems" ]; then
    echo "ok   - $case_name"
  else
    failures=$((failures + 1))
    echo "FAIL - $case_name$problems"
    echo "    --- what the installer printed (exit code $status) ---"
    printf '%s\n' "$output" | sed 's/^/    | /'
  fi
}

# make_tools FOLDER [NAME ...] fills FOLDER with links to the tools the installer uses,
# leaving out the named ones, so a case can run on a computer that "lacks" a tool.
make_tools() {
  tools_dir=$1
  shift
  mkdir -p "$tools_dir"
  for tool in uname curl tar gzip awk mktemp mkdir rm cp mv chmod tail cat sysctl perl \
    sha256sum shasum openssl; do
    wanted="yes"
    for left_out in "$@"; do
      if [ "$tool" = "$left_out" ]; then wanted="no"; fi
    done
    if [ "$wanted" = "yes" ] && found=$(command -v "$tool" 2>/dev/null); then
      ln -s "$found" "$tools_dir/$tool"
    fi
  done
}

make_tools "$work/tools-no-curl" curl
make_tools "$work/tools-no-checksum" sha256sum shasum openssl

mkdir -p "$work/fake-freebsd" "$work/fake-riscv"
cat >"$work/fake-freebsd/uname" <<'EOF'
#!/bin/sh
case "${1:-}" in
  -m) echo "amd64" ;;
  *) echo "FreeBSD" ;;
esac
EOF
cat >"$work/fake-riscv/uname" <<'EOF'
#!/bin/sh
case "${1:-}" in
  -m) echo "riscv64" ;;
  *) echo "Linux" ;;
esac
EOF
chmod 755 "$work/fake-freebsd/uname" "$work/fake-riscv/uname"

# ---------------------------------------------------------------------------------------
# The cases, once for each shell
# ---------------------------------------------------------------------------------------

tested_shells=""
for shell in $shells; do
  if ! shell_path=$(command -v "$shell" 2>/dev/null); then
    echo "note - $shell is not installed here, so the installer was not run with it"
    continue
  fi
  tested_shells="$tested_shells $shell"

  home="$work/home-$shell"
  bin="$home/.local/bin"
  mkdir -p "$home"
  for profile in .zshrc .bashrc .bash_profile .profile; do
    echo "# my own settings" >"$home/$profile"
  done

  begin "first install of a chosen version, with the folder not on PATH"
  run_install FAILUREMODE_VERSION=0.0.9
  expect_status 0
  expect_text "Installing FailureMode (release v0.0.9)"
  expect_text "Checksum matches."
  expect_text "Installed FailureMode 0.0.9 at $bin/failuremode"
  expect_text "$bin is not on your PATH"
  expect_text "Add this line to ~/.zshrc, then open a new terminal:"
  # shellcheck disable=SC2016
  expect_text '  export PATH="$HOME/.local/bin:$PATH"'
  expect_text "Next, run these two commands:"
  expect_text "  ~/.local/bin/failuremode local"
  expect_text "  ~/.local/bin/failuremode connect claude"
  expect_text "Leave it running and open http://127.0.0.1:4318"
  expect_no_text "[y/N]"
  expect_no_text "failuremode open"
  expect_version "$bin/failuremode" "0.0.9"
  expect_no_leftovers "$bin"
  finish

  begin "upgrade to the latest release, with the folder on PATH"
  run_path="$bin:$system_path"
  run_install
  expect_status 0
  expect_text "Installing FailureMode (the latest release)"
  expect_text "Upgraded FailureMode from 0.0.9 to $new_version at $bin/failuremode"
  expect_text "stop it and start it again"
  expect_no_text "is not on your PATH"
  expect_text "Next, run these two commands:"
  expect_text "  failuremode local --open"
  expect_text "  failuremode connect claude"
  expect_text "To open the dashboard again at any time: failuremode open"
  expect_no_text "[y/N]"
  expect_version "$bin/failuremode" "$new_version"
  if ! cmp -s "$bin/failuremode" "$new_program"; then
    problem "the installed file is not the program that was published"
  fi
  if [ "$(uname -s)" = "Darwin" ] && xattr -p com.apple.quarantine "$bin/failuremode" >/dev/null 2>&1; then
    problem "the installed file carries the macOS quarantine mark"
  fi
  expect_no_leftovers "$bin"
  finish

  begin "running it again reinstalls the same version"
  run_path="$bin:$system_path"
  run_install
  expect_status 0
  expect_text "Reinstalled FailureMode $new_version at $bin/failuremode"
  expect_version "$bin/failuremode" "$new_version"
  finish

  begin "piped from curl, the way the README shows"
  status=0
  output=$(curl -fsSL "$base_url/latest/download/install.sh" | env -i PATH="$bin:$system_path" \
    HOME="$home" SHELL="/bin/zsh" FAILUREMODE_DOWNLOAD_BASE="$base_url" "$shell_path" 2>&1) || status=$?
  expect_status 0
  expect_text "Reinstalled FailureMode $new_version at $bin/failuremode"
  expect_text "To open the dashboard again at any time: failuremode open"
  expect_no_text "[y/N]"
  finish

  begin "another copy earlier on PATH is pointed out"
  mkdir -p "$home/other-bin"
  make_program "$home/other-bin/failuremode" "0.0.5"
  run_path="$home/other-bin:$bin:$system_path"
  run_install
  expect_status 0
  expect_text "Another copy of failuremode is at $home/other-bin/failuremode"
  expect_text "  ~/.local/bin/failuremode local --open"
  expect_text "To open the dashboard again at any time: ~/.local/bin/failuremode open"
  finish

  begin "a checksum that does not match stops the install"
  run_install FAILUREMODE_VERSION=v0.0.1-tampered
  expect_failure
  expect_text "The checksum of $archive does not match the published one."
  expect_version "$bin/failuremode" "$new_version"
  expect_no_leftovers "$bin"
  finish

  begin "a program that does not start is not installed"
  run_install FAILUREMODE_VERSION=v0.0.4-broken
  expect_failure
  expect_text "The downloaded program does not start on this computer."
  expect_text "It said: pretend failure: this program cannot start here"
  expect_version "$bin/failuremode" "$new_version"
  expect_no_leftovers "$bin"
  finish

  begin "a release that does not exist (404)"
  run_install FAILUREMODE_VERSION=v9.9.9
  expect_failure
  expect_text "Release v9.9.9 was not found at $base_url"
  expect_no_text "curl:"
  finish

  begin "no release published yet (404 on latest)"
  run_install FAILUREMODE_DOWNLOAD_BASE="$base_url/empty"
  expect_failure
  expect_text "No published FailureMode release was found at $base_url/empty"
  expect_no_text "curl:"
  finish

  begin "a release with no build for this computer"
  run_install FAILUREMODE_VERSION=v0.0.2-elsewhere
  expect_failure
  expect_text "has no entry for $archive"
  finish

  begin "an archive missing from the release (404)"
  run_install FAILUREMODE_VERSION=v0.0.3-incomplete
  expect_failure
  expect_text "The file $archive is missing from release v0.0.3-incomplete."
  expect_no_text "curl:"
  finish

  begin "an operating system with no build"
  run_path="$work/fake-freebsd:$system_path"
  run_install
  expect_failure
  expect_text "There is no ready-made FailureMode build for this system (FreeBSD on amd64)."
  finish

  begin "a processor with no build"
  run_path="$work/fake-riscv:$system_path"
  run_install
  expect_failure
  expect_text "There is no ready-made FailureMode build for this system (Linux on riscv64)."
  finish

  begin "a version that is not a release name"
  run_install FAILUREMODE_VERSION=../../somewhere
  expect_failure
  expect_text "which is not a release name"
  finish

  begin "a plain-http mirror on another computer is refused"
  run_install FAILUREMODE_DOWNLOAD_BASE=http://mirror.example.com/releases
  expect_failure
  expect_text "FAILUREMODE_DOWNLOAD_BASE must start with https://"
  finish

  begin "curl is not installed"
  run_path="$work/tools-no-curl"
  run_install
  expect_failure
  expect_text "This script needs 'curl', and it is not installed on this computer."
  finish

  begin "no checksum tool is installed"
  run_path="$work/tools-no-checksum"
  run_install
  expect_failure
  expect_text "needs a tool that can check a SHA-256 checksum"
  finish

  begin "a folder chosen with FAILUREMODE_INSTALL_DIR"
  home="$work/home-$shell-custom"
  mkdir -p "$home"
  run_install FAILUREMODE_INSTALL_DIR="$work/custom-$shell/bin"
  expect_status 0
  expect_text "Installed FailureMode $new_version at $work/custom-$shell/bin/failuremode"
  expect_text "  export PATH=\"$work/custom-$shell/bin:\$PATH\""
  expect_text "  $work/custom-$shell/bin/failuremode local --open"
  expect_version "$work/custom-$shell/bin/failuremode" "$new_version"
  if [ -e "$home/.local" ]; then problem "it also wrote to ~/.local"; fi
  finish
  home="$work/home-$shell"

  begin "a folder that cannot be written to"
  mkdir -p "$work/locked-$shell"
  chmod 555 "$work/locked-$shell"
  run_install FAILUREMODE_INSTALL_DIR="$work/locked-$shell/bin"
  expect_failure
  expect_text "This script cannot write to $work/locked-$shell/bin"
  chmod 755 "$work/locked-$shell"
  finish

  begin "shell profiles are left alone"
  output=""
  status=0
  for profile in .zshrc .bashrc .bash_profile .profile; do
    if [ "$(cat "$home/$profile")" != "# my own settings" ]; then
      problem "$profile was changed"
    fi
  done
  if [ "$(ls -A "$home" | sort | tr '\n' ' ')" != ".bash_profile .bashrc .local .profile .zshrc other-bin " ]; then
    problem "unexpected files in the home folder: $(ls -A "$home" | tr '\n' ' ')"
  fi
  finish

  # The cases below answer the question at a pretend terminal. They use a home folder of
  # their own, and always the v0.0.7-asks stand-in, never a real program.
  home="$work/home-$shell-asks"
  mkdir -p "$home"
  calls="$work/calls-$shell"
  start_question="Start FailureMode in this window now and open its dashboard in your browser? [y/N]"
  running_question="FailureMode is already running on this computer. Open its dashboard in your browser now? [y/N]"

  begin "at a terminal, y starts FailureMode and opens the dashboard"
  run_at_terminal "y"
  expect_status 0
  expect_text "Installed FailureMode 0.0.7 at $home/.local/bin/failuremode"
  expect_text "$start_question"
  expect_no_text "already running"
  expect_text "Starting FailureMode. Leave this window open"
  expect_text "To connect Claude Code, open a second terminal and run: ~/.local/bin/failuremode connect claude"
  expect_text "To open the dashboard again at any time: ~/.local/bin/failuremode open"
  expect_text "stand-in: local --open was called"
  expect_no_text "Next, run these two commands:"
  expect_call "open --print"
  expect_call "local --open"
  expect_no_call "open"
  expect_no_leftovers "$home/.local/bin"
  finish

  begin "at a terminal, Enter means no"
  run_at_terminal ""
  expect_status 0
  expect_text "$start_question"
  expect_text "Next, run these two commands:"
  expect_text "  ~/.local/bin/failuremode local --open"
  expect_text "To open the dashboard again at any time: ~/.local/bin/failuremode open"
  expect_no_text "Starting FailureMode."
  expect_call "open --print"
  expect_no_call "local --open"
  expect_no_call "open"
  finish

  begin "at a terminal, an answer that is not yes means no"
  run_at_terminal "maybe"
  expect_status 0
  expect_text "$start_question"
  expect_text "Next, run these two commands:"
  expect_text "To open the dashboard again at any time: ~/.local/bin/failuremode open"
  expect_no_text "Starting FailureMode."
  expect_no_call "local --open"
  expect_no_call "open"
  finish

  begin "at a terminal, with FailureMode already running, yes opens the dashboard"
  run_at_terminal "yes" TEST_RUNNING=yes
  expect_status 0
  expect_text "$running_question"
  expect_no_text "Start FailureMode in this window"
  expect_text "stand-in: open was called"
  expect_text "To open the dashboard at any time: ~/.local/bin/failuremode open"
  expect_no_text "Next, run these two commands:"
  expect_call "open --print"
  expect_call "open"
  expect_no_call "local --open"
  finish

  begin "at a terminal, with FailureMode already running, n does nothing"
  run_at_terminal "n" TEST_RUNNING=yes
  expect_status 0
  expect_text "$running_question"
  # It is running already, so it is not told to start a second copy.
  expect_no_text "Next, run these two commands:"
  expect_text "To open the dashboard at any time: ~/.local/bin/failuremode open"
  expect_no_call "open"
  expect_no_call "local --open"
  finish

  begin "piped from curl at a terminal, the question is still asked"
  : >"$calls"
  status=0
  # shellcheck disable=SC2016
  output=$("$python" "$work/pretend-terminal.py" "y" /bin/sh -c \
    'curl -fsSL "$1" | env -i PATH="$2" HOME="$3" SHELL="/bin/zsh" TERM="dumb" FAILUREMODE_DOWNLOAD_BASE="$4" FAILUREMODE_VERSION=v0.0.7-asks TEST_CALLS="$5" "$6"' \
    sh "$base_url/download/v0.0.7-asks/install.sh" "$system_path" "$home" "$base_url" "$calls" "$shell_path" 2>&1) || status=$?
  expect_status 0
  expect_text "Reinstalled FailureMode 0.0.7"
  expect_text "$start_question"
  expect_text "stand-in: local --open was called"
  expect_call "open --print"
  expect_call "local --open"
  expect_no_call "open"
  finish

  begin "run by a program, with no terminal, it asks nothing and never waits"
  : >"$calls"
  status=0
  output=$(env -i PATH="$system_path" HOME="$home" SHELL="/bin/zsh" FAILUREMODE_DOWNLOAD_BASE="$base_url" \
    FAILUREMODE_VERSION=v0.0.7-asks TEST_CALLS="$calls" "$shell_path" "$installer" </dev/null 2>&1) || status=$?
  expect_status 0
  expect_no_text "[y/N]"
  expect_text "Next, run these two commands:"
  expect_text "  ~/.local/bin/failuremode local --open"
  expect_text "To open the dashboard again at any time: ~/.local/bin/failuremode open"
  expect_call "open --help"
  expect_no_call "open --print"
  expect_no_call "open"
  expect_no_call "local --open"
  finish

  begin "at a terminal, an older release without open asks nothing"
  run_at_terminal "y" FAILUREMODE_VERSION=v0.0.9
  expect_status 0
  expect_text "Upgraded FailureMode from 0.0.7 to 0.0.9"
  expect_no_text "[y/N]"
  expect_text "Leave it running and open http://127.0.0.1:4318"
  expect_no_text "failuremode open"
  expect_version "$home/.local/bin/failuremode" "0.0.9"
  finish

  home="$work/home-$shell"
done

# The last case needs a server that does not answer, so it runs after the server stops.
stop_server
for shell in $tested_shells; do
  shell_path=$(command -v "$shell")
  home="$work/home-$shell"
  bin="$home/.local/bin"

  begin "the download server cannot be reached"
  run_install
  expect_failure
  expect_text "Could not download $base_url/latest/download/SHA256SUMS"
  expect_text "Check your internet connection and run this script again."
  expect_version "$bin/failuremode" "$new_version"
  finish
done

echo ""
if [ "$total" -eq 0 ]; then
  echo "No cases ran: none of these shells is installed: $shells"
  exit 1
fi
if [ "$failures" -ne 0 ]; then
  echo "Installer tests: $failures of $total cases FAILED."
  exit 1
fi
echo "Installer tests: all $total cases passed (shells:$tested_shells; program: ${real_program:-stand-in script})."
