#!/usr/bin/env python3
"""Reads JSON on stdin and prints the values at the given paths, one per line.

    json_get.py [--id N] PATH [PATH ...]

A path is a list of keys and list positions joined by dots, such as
`notification.channels.0.delivered`. Two special parts:

    #   the number of items in a list or object      result.tools.#
    *   every item of a list, joined by spaces       result.tools.*.name

Text is printed as it is, `true`/`false`/`null` as in JSON, anything else as compact
JSON. A path that leads nowhere prints `<missing>`, so a comparison in the test fails
with something a person can read.

With `--id N`, stdin is one JSON message per line (what a tool server writes) and the
message whose `id` is N is the one that is read.
"""

import json
import sys

MISSING = object()


def walk(value, parts):
    for position, part in enumerate(parts):
        if part == "#":
            return len(value) if isinstance(value, (list, dict)) else MISSING
        if part == "*":
            if not isinstance(value, list):
                return MISSING
            rest = parts[position + 1:]
            return " ".join(show(walk(item, rest)) for item in value)
        if isinstance(value, list):
            try:
                value = value[int(part)]
            except (ValueError, IndexError):
                return MISSING
        elif isinstance(value, dict):
            if part not in value:
                return MISSING
            value = value[part]
        else:
            return MISSING
    return value


def show(value):
    if value is MISSING:
        return "<missing>"
    if isinstance(value, str):
        return value
    return json.dumps(value, separators=(",", ":"))


def main():
    args = sys.argv[1:]
    wanted_id = None
    if args[:1] == ["--id"]:
        wanted_id = args[1]
        args = args[2:]
    if not args:
        print(__doc__, file=sys.stderr)
        return 2

    text = sys.stdin.read()
    document = MISSING
    try:
        if wanted_id is None:
            document = json.loads(text)
        else:
            for line in text.splitlines():
                if not line.strip():
                    continue
                message = json.loads(line)
                if isinstance(message, dict) and str(message.get("id")) == wanted_id:
                    document = message
                    break
    except ValueError:
        document = MISSING

    for path in args:
        value = MISSING if document is MISSING else walk(document, [p for p in path.split(".") if p])
        print(show(value))
    return 0


if __name__ == "__main__":
    sys.exit(main())
