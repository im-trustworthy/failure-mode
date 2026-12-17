#!/bin/sh
# Installs FailureMode: one program, `failuremode`, in ~/.local/bin.
#
#   curl -fsSL https://github.com/im-trustworthy/failure-mode/releases/latest/download/install.sh | sh
#
# What this script does, in order:
#   1. Works out which build fits this computer (macOS or Linux, Intel/AMD or Arm).
#   2. Downloads that build and the list of checksums from the GitHub release, over HTTPS.
#   3. Compares the SHA-256 of the download with the list, and stops if they differ.
#   4. Runs the new program once (`failuremode --version`) to be sure it starts here.
#   5. Puts it at ~/.local/bin/failuremode, replacing an older copy if there is one.
#   6. Says what to run next. When you run it yourself in a terminal, it first asks whether
#      to start FailureMode and open its dashboard in your browser. The answer is read from
#      the terminal, and Enter means no. Run by a program, it asks nothing and never waits.
#
# It never uses sudo and never edits your shell profile. Run it again to upgrade.
#
# Optional settings, given as environment variables:
#   FAILUREMODE_VERSION        The release to install, such as v0.1.0. Default: the latest release.
#   FAILUREMODE_INSTALL_DIR    The folder to install into. Default: ~/.local/bin
#   FAILUREMODE_DOWNLOAD_BASE  Where the releases are served from, for mirrors and for tests.
#                              Default: https://github.com/im-trustworthy/failure-mode/releases
#
# To remove what this script installed, delete the one file it wrote:
#   rm ~/.local/bin/failuremode
# If you ran `failuremode install` to keep it running in the background, run
# `failuremode uninstall` before you delete the file. FailureMode keeps its own data in
# ~/.failuremode, which this script never touches.

set -eu

REPO_URL="https://github.com/im-trustworthy/failure-mode"

work=""
staged=""

cleanup() {
  if [ -n "$staged" ]; then rm -f "$staged"; fi
  if [ -n "$work" ]; then rm -rf "$work"; fi
}

say() {
  printf '%s\n' "$@"
}

# Prints why the install stopped, then exits. Each argument is one line.
stop() {
  {
    printf '\n'
    printf '%s\n' "$@"
    printf 'Nothing was installed or changed.\n'
  } >&2
  exit 1
}

have() {
  command -v "$1" >/dev/null 2>&1
}

# Sets $target (the name of the build) and $system (the same thing in plain words).
detect_system() {
  os=$(uname -s)
  arch=$(uname -m)
  target=""
  case "$os" in
    Darwin)
      # A terminal running under Rosetta reports x86_64 on an Apple silicon Mac.
      if [ "$arch" = "x86_64" ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = "1" ]; then
        arch="arm64"
      fi
      case "$arch" in
        arm64 | aarch64)
          target="aarch64-apple-darwin"
          system="macOS on Apple silicon"
          ;;
        x86_64)
          target="x86_64-apple-darwin"
          system="macOS on Intel"
          ;;
      esac
      ;;
    Linux)
      case "$arch" in
        x86_64 | amd64)
          target="x86_64-unknown-linux-gnu"
          system="Linux on Intel/AMD (x86_64)"
          ;;
        aarch64 | arm64)
          target="aarch64-unknown-linux-gnu"
          system="Linux on Arm (arm64)"
          ;;
      esac
      ;;
  esac
  if [ -z "$target" ]; then
    stop "There is no ready-made FailureMode build for this system ($os on $arch)." \
      "Builds exist for macOS and Linux, on Intel/AMD (x86_64) and Arm (arm64) processors." \
      "You can build it from source instead: $REPO_URL#readme"
  fi
}

# Prints the SHA-256 of a file, using whichever tool this system has.
sha256_of() {
  if have sha256sum; then
    sha256sum "$1" | awk '{ print $1 }'
  elif have shasum; then
    shasum -a 256 "$1" | awk '{ print $1 }'
  else
    openssl dgst -sha256 -r "$1" | awk '{ print $1 }'
  fi
}

# fetch URL FILE saves URL to FILE.
# It returns 0 when the file was saved, 1 when the server says there is no such file,
# and 2 when no usable answer came back. The reason for a 2 is left in $work/fetch-error.
fetch() {
  fetch_url=$1
  fetch_file=$2
  case "$fetch_url" in
    https://*) set -- --proto '=https' --proto-redir '=https' --tlsv1.2 ;;
    *) set -- ;;
  esac
  http_status=$(curl "$@" --silent --show-error --location --retry 2 \
    --output "$fetch_file" --write-out '%{http_code}' "$fetch_url" 2>"$work/fetch-error") || return 2
  case "$http_status" in
    200) return 0 ;;
    404) return 1 ;;
  esac
  printf 'The server answered with HTTP status %s.\n' "$http_status" >"$work/fetch-error"
  return 2
}

# True when a person is at a terminal to answer a question. This script often arrives on
# standard input (curl ... | sh), so an answer is read from the terminal itself. A terminal
# that cannot be opened, as in a container or a scheduled job, means nobody is there.
can_ask() {
  [ -t 1 ] || return 1
  (: </dev/tty) 2>/dev/null || return 1
  return 0
}

# ask QUESTION asks a yes-or-no question at the terminal. Only y or yes means yes.
ask() {
  printf '%s [y/N] ' "$1"
  answer=""
  read -r answer </dev/tty || answer=""
  case "$answer" in
    y | Y | yes | Yes | YES) return 0 ;;
  esac
  return 1
}

# Stops with a plain sentence when a download did not get an answer.
stop_unreachable() {
  reason=$(tail -n 1 "$work/fetch-error" 2>/dev/null || true)
  stop "Could not download $1" \
    "Reason: ${reason:-unknown}" \
    "Check your internet connection and run this script again."
}

main() {
  # --- 1. Settings and the tools this script needs ---------------------------------------

  version=${FAILUREMODE_VERSION:-latest}
  base=${FAILUREMODE_DOWNLOAD_BASE:-$REPO_URL/releases}
  base=${base%/}
  install_dir=${FAILUREMODE_INSTALL_DIR:-}

  if [ -z "$install_dir" ]; then
    if [ -z "${HOME:-}" ]; then
      stop "The HOME folder is not set, so there is no default place to install to." \
        "Set FAILUREMODE_INSTALL_DIR to the folder you want and run this script again."
    fi
    install_dir="$HOME/.local/bin"
  fi

  case "$base" in
    https://* | http://127.0.0.1* | http://localhost* | 'http://[::1]'*) ;;
    *)
      stop "FAILUREMODE_DOWNLOAD_BASE must start with https://" \
        "Plain http:// is accepted only for a mirror on this computer (127.0.0.1 or localhost)."
      ;;
  esac

  case "$version" in
    latest) ;;
    *[!A-Za-z0-9._-]*)
      stop "FAILUREMODE_VERSION is '$version', which is not a release name." \
        "Use a version such as v0.1.0, or leave it unset for the latest release."
      ;;
    v*) ;;
    *) version="v$version" ;;
  esac

  for tool in uname curl tar awk mktemp; do
    if ! have "$tool"; then
      stop "This script needs '$tool', and it is not installed on this computer." \
        "Install '$tool' with your system's package manager and run this script again."
    fi
  done
  if ! have sha256sum && ! have shasum && ! have openssl; then
    stop "This script needs a tool that can check a SHA-256 checksum, and found none." \
      "Install one of 'sha256sum', 'shasum' or 'openssl' and run this script again."
  fi

  detect_system

  if [ "$version" = "latest" ]; then
    release_url="$base/latest/download"
    release_name="the latest release"
  else
    release_url="$base/download/$version"
    release_name="release $version"
  fi
  archive="failuremode-$target.tar.gz"

  work=$(mktemp -d) || stop "Could not create a temporary folder to download into."
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  say "Installing FailureMode ($release_name) for $system."

  # --- 2. Download the checksums and the build --------------------------------------------

  fetch "$release_url/SHA256SUMS" "$work/SHA256SUMS" || case $? in
    1)
      if [ "$version" = "latest" ]; then
        stop "No published FailureMode release was found at $base" \
          "There may be no release yet. Releases are listed at $REPO_URL/releases"
      fi
      stop "Release $version was not found at $base" \
        "Check the version. Releases are listed at $REPO_URL/releases"
      ;;
    *) stop_unreachable "$release_url/SHA256SUMS" ;;
  esac

  expected=$(awk -v name="$archive" '$2 == name || $2 == "*" name { print $1; exit }' "$work/SHA256SUMS")
  if [ -z "$expected" ]; then
    stop "The checksum list for $release_name has no entry for $archive." \
      "That release has no build for $system. Releases are listed at $REPO_URL/releases"
  fi

  say "Downloading $archive"
  fetch "$release_url/$archive" "$work/$archive" || case $? in
    1)
      stop "The file $archive is missing from $release_name." \
        "Releases are listed at $REPO_URL/releases"
      ;;
    *) stop_unreachable "$release_url/$archive" ;;
  esac

  # --- 3. Check the download against the published checksum -------------------------------

  actual=$(sha256_of "$work/$archive") || actual="(could not be worked out)"
  if [ "$actual" != "$expected" ]; then
    stop "The checksum of $archive does not match the published one." \
      "  expected: $expected" \
      "  received: $actual" \
      "The download is damaged or is not the file that was published." \
      "Run this script again. If it happens twice, please report it: $REPO_URL/issues"
  fi
  say "Checksum matches."

  # --- 4. Unpack it and make sure the new program starts on this computer -----------------

  mkdir "$work/unpacked"
  if ! tar -xzf "$work/$archive" -C "$work/unpacked" 2>"$work/tar-error"; then
    stop "The downloaded archive $archive could not be unpacked." \
      "Reason: $(tail -n 1 "$work/tar-error")"
  fi
  unpacked="$work/unpacked/failuremode-$target/failuremode"
  if [ ! -f "$unpacked" ]; then
    stop "The downloaded archive $archive does not contain the failuremode program." \
      "Please report it: $REPO_URL/issues"
  fi

  if ! mkdir -p "$install_dir" 2>/dev/null || [ ! -w "$install_dir" ]; then
    stop "This script cannot write to $install_dir" \
      "Set FAILUREMODE_INSTALL_DIR to a folder you own and run this script again."
  fi
  install_dir=$(cd "$install_dir" && pwd)
  installed="$install_dir/failuremode"

  # The new copy is tried out next to its final place, under a temporary name, so a copy
  # that is already installed keeps working until the new one is known to be good.
  staged="$install_dir/.failuremode-new-$$"
  if ! cp "$unpacked" "$staged" || ! chmod 755 "$staged"; then
    stop "Could not copy the program into $install_dir" \
      "Check that the disk is not full and run this script again."
  fi
  if ! new_version=$("$staged" --version 2>"$work/run-error"); then
    said=$(tail -n 1 "$work/run-error" 2>/dev/null || true)
    if [ "$os" = "Linux" ]; then
      stop "The downloaded program does not start on this computer." \
        "It said: ${said:-nothing}" \
        "The Linux build needs a recent glibc, the standard C library. Older systems and" \
        "systems built on musl, such as Alpine, cannot run it." \
        "You can build FailureMode from source instead: $REPO_URL#readme"
    fi
    stop "The downloaded program does not start on this computer." \
      "It said: ${said:-nothing}" \
      "Please report it: $REPO_URL/issues"
  fi
  new_version=${new_version#failuremode }

  # --- 5. Put it in place ------------------------------------------------------------------

  old_version=""
  had_copy="no"
  if [ -f "$installed" ]; then
    had_copy="yes"
    old_version=$("$installed" --version 2>/dev/null || true)
    old_version=${old_version#failuremode }
  fi

  if ! mv -f "$staged" "$installed"; then
    stop "Could not put the program at $installed" \
      "Check that you are allowed to change that file and run this script again."
  fi
  staged=""

  say ""
  if [ "$had_copy" = "no" ]; then
    say "Installed FailureMode $new_version at $installed"
  elif [ -z "$old_version" ]; then
    say "Replaced the copy at $installed with FailureMode $new_version"
  elif [ "$old_version" = "$new_version" ]; then
    say "Reinstalled FailureMode $new_version at $installed"
  else
    say "Upgraded FailureMode from $old_version to $new_version at $installed"
  fi
  if [ "$had_copy" = "yes" ]; then
    say "If FailureMode is running, stop it and start it again so the new version takes over."
  fi

  # --- 6. Say what to do next --------------------------------------------------------------

  # The full path, written the short way (~/...) when it is inside the home folder.
  full_path="$installed"
  path_line="export PATH=\"$install_dir:\$PATH\""
  case "$install_dir" in
    "${HOME:-/nonexistent}"/*)
      # shellcheck disable=SC2088
      full_path="~/${install_dir#"$HOME"/}/failuremode"
      path_line="export PATH=\"\$HOME/${install_dir#"$HOME"/}:\$PATH\""
      ;;
  esac

  run_as="failuremode"
  case ":${PATH:-}:" in
    *":$install_dir:"*)
      first=$(command -v failuremode 2>/dev/null || true)
      case "$first" in
        /*)
          first_dir=$(cd "${first%/*}" 2>/dev/null && pwd -P || true)
          if [ "$first_dir" != "$(cd "$install_dir" && pwd -P)" ]; then
            run_as="$full_path"
            say "" \
              "Another copy of failuremode is at $first, and your shell finds that one first." \
              "Remove it, or use the full path shown below."
          fi
          ;;
      esac
      ;;
    *)
      run_as="$full_path"
      shell_name=${SHELL:-}
      shell_name=${shell_name##*/}
      case "$shell_name" in
        zsh) where="Add this line to ~/.zshrc, then open a new terminal:" ;;
        bash) where="Add this line to ~/.bashrc (on macOS, ~/.bash_profile), then open a new terminal:" ;;
        fish) where="Run this once, then open a new terminal:" ;;
        *) where="Add this line to your shell's startup file, then open a new terminal:" ;;
      esac
      say "" \
        "$install_dir is not on your PATH, so typing 'failuremode' will not find it yet." \
        "$where" \
        ""
      if [ "$shell_name" = "fish" ]; then
        say "  fish_add_path \"$install_dir\""
      else
        say "  $path_line"
      fi
      say "" "Until then, use the full path shown below."
      ;;
  esac

  # A release from before `failuremode open` existed gets the directions it always had.
  if ! "$installed" open --help >/dev/null 2>&1; then
    say "" \
      "Next, run these two commands:" \
      "" \
      "  $run_as local" \
      "      Starts FailureMode. Leave it running and open http://127.0.0.1:4318" \
      "  $run_as connect claude" \
      "      In a second terminal. Connects Claude Code so its work shows up on that page."
    return 0
  fi

  # --- 7. With a person at the terminal, offer to open the dashboard now -------------------

  if can_ask; then
    say ""
    if "$installed" open --print >/dev/null 2>&1; then
      if ask "FailureMode is already running on this computer. Open its dashboard in your browser now?"; then
        "$installed" open || true
      fi
      say "" "To open the dashboard at any time: $run_as open"
      return 0
    elif ask "Start FailureMode in this window now and open its dashboard in your browser?"; then
      say "" \
        "Starting FailureMode. Leave this window open: closing it, or pressing Ctrl-C, stops FailureMode." \
        "To connect Claude Code, open a second terminal and run: $run_as connect claude" \
        "To open the dashboard again at any time: $run_as open" \
        ""
      # The program takes this script's place, so the tidying up is done now.
      cleanup
      work=""
      trap - EXIT
      # Its input is the terminal, as when a person starts it by hand, also when this
      # script itself arrived through a pipe.
      exec "$installed" local --open </dev/tty
    fi
  fi

  say "" \
    "Next, run these two commands:" \
    "" \
    "  $run_as local --open" \
    "      Starts FailureMode and opens its dashboard in your browser. Leave it running." \
    "  $run_as connect claude" \
    "      In a second terminal. Connects Claude Code so its work shows up in the dashboard." \
    "" \
    "To open the dashboard again at any time: $run_as open"
}

# Everything above only defines things. The work starts on this last line, so a download
# of this script that was cut off part-way does nothing at all.
main "$@"
