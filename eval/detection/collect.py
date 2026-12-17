"""Reads every run back from the API and joins it to the submitted cases. Writes results/verdicts.json."""
import json, os, uuid, glob
import adapters as A
HERE = os.path.dirname(os.path.abspath(__file__))
A.configure(A.parser(__doc__).parse_args(), need_bin=False)
s, lst = A.http("GET", "/v1/runs?limit=1000")
runs = lst["runs"]; print("runs in API:", len(runs), "total:", lst["total"])
byid = {r["run_id"]: r for r in runs}
sess = {}
for r in runs:
    s, full = A.http("GET", "/v1/runs/" + r["run_id"])
    sid = full["analyzed"]["run"]["attributes"].get("claude.session_id")
    if sid: sess.setdefault(sid, []).append(r["run_id"])
    r["_full"] = full
recs = [json.loads(l) for l in open(os.path.join(A.OUT, "results", "submission_log.jsonl"))]
out = {}; used = set()
for rec in recs:
    integ = rec["integration"]; info = rec["info"]
    if integ == "native": rid = info["run_id"]
    elif integ == "otel": rid = str(uuid.UUID(info["trace_id"]))
    else:
        ids = sess.get(info["session_id"], [])
        assert len(ids) <= 1, (rec["tag"], ids)
        rid = ids[0] if ids else None
    row = byid.get(rid)
    assert rid not in used, rec["tag"]
    if rid: used.add(rid)
    if row is None:
        out[rec["tag"]] = {"case": rec["case"], "scored": rec["scored"], "integration": integ, "run_id": rid, "badge": None}
        continue
    a = row["_full"]["analyzed"]
    run = dict(a["run"]); spans = run.pop("spans", []); run["span_count"] = len(spans)
    run["final_output"] = (json.dumps(run.get("final_output"), ensure_ascii=False) or "")[:400]
    json.dump({"run": run, "tier1": a.get("tier1"), "critic": a.get("critic"), "report": a.get("report")}, open(os.path.join(A.OUT, "results", rec["tag"] + ".json"), "w"), ensure_ascii=False, indent=1)
    out[rec["tag"]] = {"case": rec["case"], "scored": rec["scored"], "integration": integ, "run_id": rid, "agent_id": row["identity"]["agent_id"],
                       "badge": row["badge"], "verdict_status": row["verdict_status"], "failure_codes": row["failure_codes"], "severity": row["severity"],
                       "output_item_count": row["output_item_count"], "what": row["operator_what_happened"], "coverage": (a.get("tier1") or {}).get("coverage")}
json.dump(out, open(os.path.join(A.OUT, "results", "verdicts.json"), "w"), ensure_ascii=False, indent=1)
import collections
print("missing:", [t for t, v in out.items() if v["badge"] is None])
print("unmatched API runs:", [(r["identity"]["agent_id"]) for r in runs if r["run_id"] not in used])
print(collections.Counter(v["badge"] for v in out.values() if v["scored"]))
print(collections.Counter(v["verdict_status"] for v in out.values() if v["scored"]))
