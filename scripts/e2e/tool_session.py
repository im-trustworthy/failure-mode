#!/usr/bin/env python3
"""Holds one conversation with a tool server over stdio, used by scripts/e2e.sh.

    python3 tool_session.py <requests.jsonl> <replies.jsonl> -- <program> [args...]

It starts the program, sends it the requests one at a time, waits for each answer, and
writes every answer to <replies.jsonl>, one per line. That is how an assistant talks to
`failuremode mcp`: one process for the whole conversation, each call made after the answer
to the one before it.

Each line of <requests.jsonl> is one JSON-RPC message. Two things can be written in it
that a plain list of messages cannot say:

  {"$from": [ID, "PATH"]}
      Anywhere inside a message. It is replaced by a value from the answer to the earlier
      request ID, found at PATH (keys and list positions joined by dots). This is how a
      second call hands back the confirm token its preview returned:
          {"confirm_token": {"$from": [5, "result.structuredContent.confirm_token"]}}

  {"$copy": ["FROM", "TO"]}
      A line of its own. It sends nothing. It copies the file FROM to TO at that point in
      the conversation, so the test can see what a file held between two calls. A file
      that does not exist is copied as no file.

A message without an "id" is a notification: it is sent and no answer is waited for.
The exit code is 0 when every request was answered, 1 when the program stopped
answering, and 2 when this helper was started wrongly.
"""

import json
import os
import select
import shutil
import subprocess
import sys

ANSWER_WITHIN_SECONDS = 60


def value_at(document, path):
    value = document
    for part in [p for p in path.split(".") if p]:
        if isinstance(value, list):
            value = value[int(part)]
        else:
            value = value[part]
    return value


def filled_in(value, replies):
    if isinstance(value, dict):
        if set(value) == {"$from"}:
            request_id, path = value["$from"]
            return value_at(replies[str(request_id)], path)
        return {key: filled_in(item, replies) for key, item in value.items()}
    if isinstance(value, list):
        return [filled_in(item, replies) for item in value]
    return value


def read_line(stream):
    """One line of the program's output, or None when it stops answering."""
    line = b""
    while not line.endswith(b"\n"):
        ready, _, _ = select.select([stream], [], [], ANSWER_WITHIN_SECONDS)
        if not ready:
            return None
        chunk = os.read(stream.fileno(), 1)
        if not chunk:
            return None
        line += chunk
    return line.decode("utf-8")


def main():
    args = sys.argv[1:]
    if len(args) < 4 or args[2] != "--":
        print(__doc__, file=sys.stderr)
        return 2
    requests_file, replies_file, command = args[0], args[1], args[3:]

    with open(requests_file, encoding="utf-8") as handle:
        steps = [json.loads(line) for line in handle if line.strip()]

    program = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    replies = {}
    answered = True
    with open(replies_file, "w", encoding="utf-8") as out:
        for step in steps:
            if set(step) == {"$copy"}:
                source, target = step["$copy"]
                if os.path.exists(source):
                    shutil.copyfile(source, target)
                elif os.path.exists(target):
                    os.remove(target)
                continue
            message = filled_in(step, replies)
            program.stdin.write((json.dumps(message) + "\n").encode("utf-8"))
            program.stdin.flush()
            if "id" not in message:
                continue
            wanted = str(message["id"])
            while True:
                line = read_line(program.stdout)
                if line is None:
                    answered = False
                    break
                if not line.strip():
                    continue
                reply = json.loads(line)
                out.write(line if line.endswith("\n") else line + "\n")
                out.flush()
                if str(reply.get("id")) == wanted:
                    replies[wanted] = reply
                    break
            if not answered:
                print(f"The tool server did not answer request {wanted}.", file=sys.stderr)
                break

    program.stdin.close()
    try:
        program.wait(timeout=15)
    except subprocess.TimeoutExpired:
        program.kill()
        program.wait()
        answered = False
    return 0 if answered else 1


if __name__ == "__main__":
    sys.exit(main())
