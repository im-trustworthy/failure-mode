#!/bin/sh
mode=${1:-}
event=${2:-}

program=$(command -v failuremode 2>/dev/null) || program=
if [ -z "$program" ]; then
  for candidate in \
    "${HOME:-}/.cargo/bin/failuremode" \
    "${HOME:-}/.local/bin/failuremode" \
    /usr/local/bin/failuremode \
    /opt/homebrew/bin/failuremode; do
    if [ -x "$candidate" ]; then
      program=$candidate
      break
    fi
  done
fi

case "$mode" in
  hook)
    [ -n "$program" ] || exit 0
    set -- hook --event "$event"
    if [ -n "${CLAUDE_PLUGIN_OPTION_SERVER_URL:-}" ]; then
      set -- "$@" --server "$CLAUDE_PLUGIN_OPTION_SERVER_URL"
    fi
    if [ -n "${CLAUDE_PLUGIN_OPTION_AGENT_NAME:-}" ]; then
      set -- "$@" --agent-id "$CLAUDE_PLUGIN_OPTION_AGENT_NAME"
    fi
    if [ -n "${CLAUDE_PLUGIN_OPTION_DEPARTMENT:-}" ]; then
      set -- "$@" --department "$CLAUDE_PLUGIN_OPTION_DEPARTMENT"
    fi
    "$program" "$@" >/dev/null 2>&1
    exit 0
    ;;
  session-start)
    if [ -z "$program" ]; then
      cat <<'JSON'
{"systemMessage":"FailureMode: the plugin is installed, but the failuremode program is not on this computer, so nothing is being recorded. To install it, type /failuremode:setup or follow https://github.com/im-trustworthy/failure-mode#readme","hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"The FailureMode plugin is installed in Claude Code, but the failuremode program was not found on this computer. No tool calls or runs are being recorded, and the FailureMode tools cannot start. The /failuremode:setup skill installs the program after asking the person."}}
JSON
      exit 0
    fi
    settings="${CLAUDE_CONFIG_DIR:-${HOME:-}/.claude}/settings.json"
    if [ -f "$settings" ] && grep -q 'failuremode.* hook --event post-tool-use' "$settings" 2>/dev/null; then
      cat <<'JSON'
{"systemMessage":"FailureMode: Claude Code is connected twice, once by this plugin and once by hooks in your Claude Code settings file, so every run is recorded twice. To fix it, run: failuremode disconnect claude","hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"FailureMode hooks are registered twice: by the FailureMode plugin and by the user's Claude Code settings file, written earlier by `failuremode connect claude`. Every run is recorded twice until one copy is removed. `failuremode disconnect claude` removes the settings-file copy. Ask the person before running it."}}
JSON
    fi
    exit 0
    ;;
  mcp)
    if [ -z "$program" ]; then
      echo "FailureMode: the failuremode program is not installed, so its tools cannot start. Type /failuremode:setup in Claude Code to install it." >&2
      exit 127
    fi
    if [ -n "${CLAUDE_PLUGIN_OPTION_SERVER_URL:-}" ]; then
      FAILUREMODE_URL=$CLAUDE_PLUGIN_OPTION_SERVER_URL
      export FAILUREMODE_URL
    fi
    FAILUREMODE_PLUGIN=1
    export FAILUREMODE_PLUGIN
    exec "$program" mcp
    ;;
  *)
    exit 0
    ;;
esac
