#!/usr/bin/env python3
"""Prints the FailureMode commands Claude Code would run for one hook event.

    claude_hook_commands.py <settings.json> <EventName>

It reads a Claude Code settings file the way Claude Code does: `hooks.<EventName>` is a
list of groups, each with its own list of `hooks`, each with a `command`. Only commands
that call `failuremode hook` are printed, one per line, so the test runs exactly what
`failuremode connect claude` wrote and leaves the person's own hooks alone.
"""

import json
import sys


def main():
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    try:
        with open(sys.argv[1], encoding="utf-8") as handle:
            settings = json.load(handle)
    except (OSError, ValueError):
        return 0
    groups = (settings.get("hooks") or {}).get(sys.argv[2]) or []
    for group in groups:
        for hook in (group or {}).get("hooks") or []:
            command = (hook or {}).get("command") or ""
            if "failuremode" in command and " hook " in command:
                print(command)
    return 0


if __name__ == "__main__":
    sys.exit(main())
