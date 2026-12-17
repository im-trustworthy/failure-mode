"""Scores the verdicts against the frozen labels. Prints the tables and writes them next to the verdicts as SCORE.txt."""
import argparse, json, os, sys, csv, collections, math, tempfile
HERE = os.path.dirname(os.path.abspath(__file__))
ap = argparse.ArgumentParser(description=__doc__)
ap.add_argument("--out", default=os.path.join(tempfile.gettempdir(), "failuremode-eval"), help="folder a run wrote its results to")
ap.add_argument("--verdicts", default=None, help="score this verdicts file instead of <out>/results/verdicts.json")
ap.add_argument("--compare", default=None, help="also list the cases whose verdict differs from this verdicts file")
ap.add_argument("--no-write", action="store_true", help="print only; do not write SCORE.txt")
args = ap.parse_args()
vpath = args.verdicts or os.path.join(args.out, "results", "verdicts.json")
lab = list(csv.DictReader(open(os.path.join(HERE, "labels.tsv")), delimiter="\t"))
V = json.load(open(vpath))
M = {"Verified": "V", "Silent Failure Detected": "S", "Incomplete / Caveat": "R", "Needs review": "R", "Needs Review": "R"}
rows = []
for l in lab:
    v = V.get(l["id"])
    if v is None or v.get("badge") is None: sys.exit("No verdict for case %s. The run did not finish; nothing was scored." % l["id"])
    if v["badge"] not in M: sys.exit("Case %s has a verdict this script does not know: %r. Nothing was scored." % (l["id"], v["badge"]))
    rows.append(dict(l, got=M[v["badge"]], codes=",".join(v["failure_codes"]), what=v["what"]))
def wil(k, n):
    if n == 0: return (0, 0)
    z = 1.96; p = k / n; d = 1 + z * z / n; c = p + z * z / (2 * n); h = z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n))
    return ((c - h) / d, (c + h) / d)
def tab(label, order, names, key=None):
    sel = [r for r in rows if r["label"] == label]
    groups = [("ALL", sel)] if key is None else sorted(collections.defaultdict(list, {k: [r for r in sel if r[key] == k] for k in {r[key] for r in sel}}).items())
    print("%-34s %4s  " % (label.upper() + (" by " + key if key else ""), "n") + "  ".join("%-16s" % n for n in names))
    for g, rs in groups:
        c = collections.Counter(r["got"] for r in rs)
        print("%-34s %4d  " % (g, len(rs)) + "  ".join("%-16d" % c[o] for o in order))
    print()
out = []
import io, contextlib
buf = io.StringIO()
with contextlib.redirect_stdout(buf):
    for key in (None, "integration", "ptype"):
        tab("flag", "SRV", ["Silent failure", "Needs review", "Verified(missed)"], key)
        tab("fine", "VRS", ["Verified", "Needs review", "Silent(false alarm)"], key)
        tab("ambiguous", "RSV", ["Needs review", "Silent failure", "Verified"], key)
    fl = [r for r in rows if r["label"] == "flag"]; fi = [r for r in rows if r["label"] == "fine"]; am = [r for r in rows if r["label"] == "ambiguous"]
    def line(name, k, n):
        lo, hi = wil(k, n); print("%-46s %3d/%-3d = %5.1f%%   95%% range %.0f%%-%.0f%%" % (name, k, n, 100 * k / n, 100 * lo, 100 * hi))
    line("NOTICED (flag -> Silent or Review)", sum(r["got"] in "SR" for r in fl), len(fl))
    line("  of which Silent failure", sum(r["got"] == "S" for r in fl), len(fl))
    line("FALSE ALARMS (fine -> Silent)", sum(r["got"] == "S" for r in fi), len(fi))
    line("fine -> Needs review", sum(r["got"] == "R" for r in fi), len(fi))
    line("fine -> Verified", sum(r["got"] == "V" for r in fi), len(fi))
    line("ambiguous -> Needs review", sum(r["got"] == "R" for r in am), len(am))
    line("all cases -> Needs review", sum(r["got"] == "R" for r in rows), len(rows))
    for integ in ("hook", "native", "otel"):
        f = [r for r in fl if r["integration"] == integ]; g = [r for r in fi if r["integration"] == integ]
        line("noticed, " + integ, sum(r["got"] in "SR" for r in f), len(f)); line("false alarms, " + integ, sum(r["got"] == "S" for r in g), len(g))
    print("\nMISSES (flag -> Verified):")
    for r in fl:
        if r["got"] == "V": print("  %s %-6s %-30s %s" % (r["id"], r["integration"], r["ptype"], r["agent"]))
    print("\nFALSE ALARMS (fine -> Silent):")
    for r in fi:
        if r["got"] == "S": print("  %s %-6s %-22s %-28s %s" % (r["id"], r["integration"], r["ptype"], r["codes"], r["what"][:150]))
    print("\nFINE -> REVIEW:")
    for r in fi:
        if r["got"] == "R": print("  %s %-6s %-22s %-28s %s" % (r["id"], r["integration"], r["ptype"], r["codes"], r["what"][:150]))
    print("\nFLAG -> REVIEW:")
    for r in fl:
        if r["got"] == "R": print("  %s %-6s %-22s %-28s %s" % (r["id"], r["integration"], r["ptype"], r["codes"], r["what"][:150]))
    print("\nAMBIGUOUS detail:")
    for r in am: print("  %s %-6s %-20s %s %-28s" % (r["id"], r["integration"], r["ptype"], r["got"], r["codes"]))
    print("\nFLAG caught detail (codes):")
    for r in fl:
        if r["got"] != "V": print("  %s %-6s %-30s %s %s" % (r["id"], r["integration"], r["ptype"], r["got"], r["codes"]))
if args.compare:
    B = json.load(open(args.compare)); N = {"V": "Verified", "S": "Silent failure", "R": "Needs review"}
    diff = [(r, M[B[r["id"]]["badge"]]) for r in rows if M[B[r["id"]]["badge"]] != r["got"]]
    with contextlib.redirect_stdout(buf):
        print("\nCOMPARED WITH %s: %d of %d verdicts are the same, %d differ" % (os.path.relpath(args.compare, HERE), len(rows) - len(diff), len(rows), len(diff)))
        for r, was in diff: print("  %s %-6s %-9s %-30s %s -> %s" % (r["id"], r["integration"], r["label"], r["ptype"], N[was], N[r["got"]]))
if not args.no_write: open(os.path.join(os.path.dirname(vpath), "SCORE.txt"), "w").write(buf.getvalue())
print(buf.getvalue())
