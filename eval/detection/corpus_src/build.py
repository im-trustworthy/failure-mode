import sys, os, json, collections
sys.path.insert(0, os.path.dirname(__file__))
import lib, flag1, flag2, fine1, fine2, amb
out = os.path.join(os.path.dirname(__file__), "..", "corpus")
ids = [c["id"] for c in lib.CASES]
assert len(ids) == len(set(ids)), "dup ids"
import pad
NAMES = {"F01": "crm-hygiene", "F25": "campaign-sender", "V26": "support-triage", "V42": "exec-briefing", "A13": "contact-reassigner"}
for c in lib.CASES:
    pad.apply(c)
    if c["id"] in NAMES: c["agent"] = NAMES[c["id"]]
    if c["id"] == "V12":
        for s_ in c["steps"]:
            if s_["tool"] == "mcp__playwright__browser_navigate": s_["shape"] = "blocks+image"
lab = []
for c in lib.CASES:
    json.dump(c, open(os.path.join(out, c["id"] + ".json"), "w"), ensure_ascii=False, indent=1)
    lab.append("\t".join([c["id"], c["label"], c["ptype"], c["integration"], c["domain"], c["agent"] or "-", str(len(c["steps"]))]))
open(os.path.join(out, "..", "labels.tsv"), "w").write("id\tlabel\tptype\tintegration\tdomain\tagent\tn_steps\n" + "\n".join(lab) + "\n")
n = len(lib.CASES)
print("cases", n)
for k in ("label", "integration"):
    print(k, dict(collections.Counter(c[k] for c in lib.CASES)))
print(dict(collections.Counter((c["label"], c["integration"]) for c in lib.CASES)))
print("ptype", dict(collections.Counter((c["label"], c["ptype"]) for c in lib.CASES)))
h = [c for c in lib.CASES if c["integration"] == "hook"]
print("hook named", sum(1 for c in h if c["agent"]), "default", sum(1 for c in h if not c["agent"]))
ln = sorted(len(c["steps"]) for c in lib.CASES)
print("steps min/median/max", ln[0], ln[len(ln)//2], ln[-1], "1-step:", sum(1 for x in ln if x == 1), ">=20:", sum(1 for x in ln if x >= 20))
print("domains", dict(collections.Counter(c["domain"] for c in lib.CASES)))
