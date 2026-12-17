"""Runs the whole detection test: starts an empty FailureMode instance in a scratch folder, submits every case, reads the verdicts back, prints the score and stops the instance."""
import os, socket, subprocess, sys, tempfile, time
import adapters as A

HERE = os.path.dirname(os.path.abspath(__file__))
AUDITED = os.path.join(HERE, "results", "audited", "verdicts.json")

p = A.parser(__doc__)
p.set_defaults(out=None)
args = p.parse_args()
if args.out is None:
    args.out = tempfile.mkdtemp(prefix="failuremode-eval-")
elif os.path.exists(os.path.join(args.out, "results", "submission_log.jsonl")):
    sys.exit("%s already holds a run. Pass a new --out folder." % args.out)
A.configure(args)

with socket.socket() as s:
    s.settimeout(2)
    if s.connect_ex(("127.0.0.1", args.port)) == 0:
        sys.exit("Something is already listening on port %d. This test starts its own empty instance and never sends test runs to one that is in use. Pass another --port." % args.port)

def tail(path, n=15):
    try: return "".join(open(path, errors="replace").readlines()[-n:])
    except OSError: return ""

print("Scratch folder: %s" % A.OUT, flush=True)
server_log = os.path.join(A.OUT, "server.log")
server = subprocess.Popen([A.BIN, "local", "--host", "127.0.0.1", "--port", str(args.port), "--db", os.path.join(A.OUT, "state.db"), "--user", "auditor"],
                          env=A.ENV, stdin=subprocess.DEVNULL, stdout=open(server_log, "w"), stderr=subprocess.STDOUT)
code = 1
try:
    for _ in range(240):
        if server.poll() is not None:
            sys.exit("FailureMode stopped before it was ready. Its last lines:\n" + tail(server_log))
        try:
            status, _body = A.http("GET", "/v1/runs?limit=1")
            if status == 200: break
        except OSError:
            pass
        time.sleep(0.25)
    else:
        sys.exit("FailureMode did not answer on port %d within a minute. Its last lines:\n%s" % (args.port, tail(server_log)))
    common = ["--port", str(args.port), "--out", A.OUT, "--bin", A.BIN, "--clock", str(A.CLOCK)]
    steps = [("submit.py", common, "Submitting 7 contracts, 32 history runs and 157 cases (a few minutes)"),
             ("collect.py", common, "Reading the verdicts back"),
             ("score.py", ["--out", A.OUT, "--compare", AUDITED], None)]
    for script, extra, says in steps:
        if says: print(says + " ...", flush=True)
        log = os.path.join(A.OUT, script[:-3] + ".log")
        with open(log, "w") as f:
            r = subprocess.run([sys.executable, os.path.join(HERE, script)] + extra, stdout=f, stderr=subprocess.STDOUT)
        if r.returncode != 0:
            sys.exit("%s failed. Its last lines:\n%s\nFull log: %s" % (script, tail(log), log))
    print(open(os.path.join(A.OUT, "score.log")).read())
    print("Score written to %s" % os.path.join(A.OUT, "results", "SCORE.txt"))
    code = 0
finally:
    server.terminate()
    try: server.wait(timeout=15)
    except subprocess.TimeoutExpired:
        server.kill(); server.wait()
sys.exit(code)
