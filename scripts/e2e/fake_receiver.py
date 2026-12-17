#!/usr/bin/env python3
"""A stand-in for Slack and any other webhook, used by scripts/e2e.sh.

    python3 fake_receiver.py <port> <folder>

It listens on 127.0.0.1:<port> and never contacts anything. For every POST it:

  * appends one line to <folder>/received.jsonl: {"path": ..., "status": ..., "body": ...}
  * answers with the status code written in <folder>/answer (200 when the file is absent)

The test switches it between "works" and "broken" by writing 200 or 404 into that file.
GET /ready answers 200 so the test can wait for it to be up.
"""

import json
import os
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer


def main() -> int:
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    port = int(sys.argv[1])
    folder = sys.argv[2]
    answer_file = os.path.join(folder, "answer")
    received_file = os.path.join(folder, "received.jsonl")

    def answer_status() -> int:
        try:
            with open(answer_file, encoding="utf-8") as handle:
                return int(handle.read().strip())
        except (OSError, ValueError):
            return 200

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_GET(self):
            self.send_response(200 if self.path == "/ready" else 404)
            self.send_header("Content-Length", "0")
            self.end_headers()

        def do_POST(self):
            length = int(self.headers.get("Content-Length") or 0)
            body = self.rfile.read(length).decode("utf-8", "replace")
            status = answer_status()
            with open(received_file, "a", encoding="utf-8") as handle:
                handle.write(json.dumps({"path": self.path, "status": status, "body": body}) + "\n")
            reply = b"ok" if status < 400 else b"no_service"
            self.send_response(status)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(reply)))
            self.end_headers()
            self.wfile.write(reply)

    HTTPServer(("127.0.0.1", port), Handler).serve_forever()
    return 0


if __name__ == "__main__":
    sys.exit(main())
