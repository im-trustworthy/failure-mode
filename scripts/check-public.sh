#!/usr/bin/env bash
# Fails when a tracked file contains something that should not be published:
# internal notes, to-do markers, personal paths or contact details, or a credential.
# Run from anywhere inside the repository. Used by CI and by the hooks in .githooks/.
set -u

cd "$(git rev-parse --show-toplevel)" || exit 2

self="scripts/check-public.sh"
fail=0

report() {
  printf '\n%s\n' "$1"
  printf '%s\n' "$2" | sed 's/^/  /'
  fail=1
}

# Lock files and vector assets are never scanned as text. The BIP-39 word lists contain
# ordinary words that collide with marker words.
scan() {
  git grep -nI "$@" -- . \
    ":!$self" ':!*.lock' ':!*package-lock.json' ':!*.svg' \
    ':!crates/fm-redact/src/bip39_words.rs' ':!sdks/typescript/src/bip39.ts' \
    ':!sdks/python/src/failuremode/bip39.py' 2>/dev/null
}

# 1. Files that are internal by name.
names=$(git ls-files | grep -iE \
  '(^|/)(\.DS_Store|\.env(\..*)?|CLAUDE\.md|AGENTS\.md|NOTES\.md|TODO\.md|.*HANDOFF.*|.*_REVIEW\.md)$|(^|/)(\.claude|\.cursor|\.codex|\.internal)/|\.(pyc|db|db-wal|db-shm)$' \
  | grep -vE '(^|/)\.env\.example$')
[ -n "$names" ] && report "Internal or generated files are tracked:" "$names"

# 1b. Video and audio. Recordings and renders live outside the repository; the README links
# to hosted video and shows still images only.
names=$(git ls-files | grep -iE \
  '(^|/)video/|\.(mp4|mov|m4v|webm|mkv|avi|m4a|mp3|wav|aiff?|flac|ogg)$')
[ -n "$names" ] && report "Video or audio files are tracked:" "$names"

# 2. To-do markers.
hits=$(scan -wE '(TODO|FIXME|XXX|HACK|NOCOMMIT)')
[ -n "$hits" ] && report "To-do markers:" "$hits"

# 3. Notes that belong in a private document.
hits=$(scan -iE '(note to self|hand-?off for|the other chat|implementing agent|as (we )?discussed|per (your|our) (request|conversation)|stays? \*{0,2}private|flip (github )?(repo )?visibility|phase [0-9][a-c]? ?[(:—-])')
[ -n "$hits" ] && report "Internal notes:" "$hits"

# 3b. Comments left in vector assets, which the text rules above skip.
hits=$(git grep -nI -e '<!--' -- '*.svg' 2>/dev/null | cut -c1-160)
[ -n "$hits" ] && report "Comments in SVG files:" "$hits"

# 4. Home-directory paths.
hits=$(scan -E '(/Users/[A-Za-z0-9._-]+/|/home/[a-z][a-z0-9._-]*/|C:\\Users\\[A-Za-z0-9._-]+\\)' \
  | grep -vE '/home/(user|nonroot|runner|app)/|/Users/(you|me|username)/')
[ -n "$hits" ] && report "Personal filesystem paths:" "$hits"

# 5. Email addresses outside the placeholder domains used by fixtures and docs.
hits=$(scan -oE '[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}' \
  | grep -vE '@(([a-z0-9-]+\.)*example\.(com|org|net)|acme\.io|acme-corp\.io|company\.co\.uk|db\.internal|eth-mainnet\.g\.alchemy\.com|users\.noreply\.github\.com)$' \
  | grep -vE ':(@[a-z0-9-]+/|[^:@]*@(types|vitejs|failuremode|acme|anthropic-ai)(/|$))')
[ -n "$hits" ] && report "Email addresses that are not placeholders:" "$hits"

# 6. Phone numbers (555 numbers are placeholders).
hits=$(scan -E '(^|[^0-9A-Za-z.-])\(?[2-9][0-9]{2}\)?[-. ][0-9]{3}[-. ][0-9]{4}([^0-9]|$)' \
  | grep -vE '555[-. ][0-9]{3}[-. ][0-9]{4}|[0-9]{3}[-. ]555[-. ][0-9]{4}')
[ -n "$hits" ] && report "Possible phone numbers:" "$hits"

# 7. Extra patterns kept out of the repository (names, handles, internal hostnames), one regex per line.
extra=".internal/sweep-patterns.txt"
if [ -f "$extra" ]; then
  while IFS= read -r pattern; do
    case "$pattern" in '' | '#'*) continue ;; esac
    hits=$(scan -iE "$pattern")
    [ -n "$hits" ] && report "Private pattern matched:" "$(printf '%s\n' "$hits" | cut -d: -f1,2)"
  done <"$extra"
fi

# 8. Credentials. Fixtures for the redactor are allowlisted in .gitleaks.toml.
if command -v gitleaks >/dev/null 2>&1; then
  tmp=$(mktemp -d)
  git ls-files -z | grep -zvE '(^|/)package-lock\.json$|\.lock$' \
    | while IFS= read -r -d '' f; do
        [ -f "$f" ] || continue
        mkdir -p "$tmp/$(dirname "$f")" && cp "$f" "$tmp/$f"
      done
  if ! out=$(gitleaks dir "$tmp" --config .gitleaks.toml --no-banner --no-color --redact --verbose 2>&1); then
    report "gitleaks found possible credentials:" "$(printf '%s\n' "$out" | grep -E '^(RuleID|File|Line):' | sed "s|$tmp/||")"
  fi
  rm -rf "$tmp"
elif [ "${CI:-}" = "true" ]; then
  report "gitleaks is not installed:" "install it so the credential scan runs in CI"
else
  printf 'note: gitleaks is not installed, so the credential scan was skipped\n'
fi

# 9. The published test set in eval/. Its cases must be synthetic and carry nothing from the
# machine or the session that produced them.
scan_eval() {
  git grep -nI "$@" -- eval 2>/dev/null | cut -c1-200
}
if [ -n "$(git ls-files -- eval | head -n 1)" ]; then
  names=$(git ls-files -- eval | grep -vE '\.(json|py|tsv|md|txt|sha256)$')
  [ -n "$names" ] && report "Files in eval/ that are not cases, scripts, labels, hashes or notes:" "$names"

  names=$(git ls-files -- eval | grep -iE \
    '(^|/)(__pycache__|home|payloads|logs?|tmp)/|\.(log|pid|out|err|sqlite3?)$|(^|/)[^/]*(20[0-9]{2}[-_]?[01][0-9][-_]?[0-3][0-9]|[0-9]{10})[^/]*$')
  [ -n "$names" ] && report "Run output or dated files in eval/:" "$names"

  hits=$(scan_eval -E '(/private/tmp/|/var/folders/|/scratchpad/|claude-[0-9]+/|/Volumes/[A-Za-z0-9._-]+/)')
  [ -n "$hits" ] && report "Machine paths in eval/:" "$hits"

  hits=$(git grep -nI -E '"(run_id|trace_id|session_id)"' -- eval/detection/results 2>/dev/null | cut -c1-200)
  [ -n "$hits" ] && report "Run, trace or session ids in the published results:" "$hits"

  hits=$(scan_eval -E '(sk_live_[0-9A-Za-z]{10,}|sk-ant-[0-9A-Za-z_-]{10,}|sk-proj-[0-9A-Za-z_-]{20,}|AKIA[0-9A-Z]{16}|gh[pousr]_[0-9A-Za-z]{36}|github_pat_[0-9A-Za-z_]{20,}|xox[abprs]-[0-9A-Za-z-]{10,}|AIza[0-9A-Za-z_-]{35}|-----BEGIN [A-Z ]*PRIVATE KEY-----|eyJ[0-9A-Za-z_-]{10,}\.eyJ[0-9A-Za-z_-]{10,}\.[0-9A-Za-z_-]{10,})')
  [ -n "$hits" ] && report "Strings in eval/ shaped like a real service's key or token:" "$(printf '%s\n' "$hits" | cut -d: -f1,2)"

  hits=$(scan_eval -iE '(audit[ -]?[0-9]|fix-detect|RULES\.md|sub-?agent|co-authored-by|claude (wrote|generated|made)|(written|generated|produced|authored) by (claude|an ai|ai|the assistant|an assistant|a language model)([^a-z]|$)|this (conversation|chat)([^a-z]|$)|(^|[^a-z])round (one|two|three)([^a-z]|$)|git worktree)')
  [ -n "$hits" ] && report "Traces of how eval/ was put together:" "$hits"
fi

if [ "$fail" -ne 0 ]; then
  printf '\nPublic-content check failed. Fix the lines above, or move the material out of the repository.\n'
  exit 1
fi
printf 'Public-content check passed.\n'
