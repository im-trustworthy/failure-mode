"""Submits contracts, history warm-ups and every frozen case; reads each verdict back from the API."""
import json, os, sys, glob, random, time, uuid
import adapters as A
HERE = os.path.dirname(os.path.abspath(__file__))
A.configure(A.parser(__doc__).parse_args())
cases = {os.path.basename(p)[:-5]: json.load(open(p)) for p in sorted(glob.glob(os.path.join(HERE, "corpus", "*.json")))}
seen = set()
if os.path.exists(os.path.join(A.OUT, "results", "submission_log.jsonl")):
    sys.exit("%s already holds a run. Start a fresh FailureMode instance and pass a new --out folder." % A.OUT)
log = open(os.path.join(A.OUT, "results", "submission_log.jsonl"), "a")

def fetch(run_id):
    s, full = A.http("GET", "/v1/runs/" + run_id)
    return full if s == 200 else None

def resolve(case, info):
    integ = case["integration"]
    if integ == "native": return info["run_id"]
    if integ == "otel": return str(uuid.UUID(info["trace_id"]))
    for attempt in range(20):
        s, r = A.http("GET", "/v1/runs?limit=30")
        for x in r["runs"]:
            if x["run_id"] in seen: continue
            full = fetch(x["run_id"])
            if full and full["analyzed"]["run"]["attributes"].get("claude.session_id") == info["session_id"]:
                return x["run_id"]
        time.sleep(0.25)
    return None

def slim(full):
    a = full["analyzed"]; run = dict(a["run"]); spans = run.pop("spans", [])
    run["span_count"] = len(spans); run["final_output"] = (json.dumps(run.get("final_output"), ensure_ascii=False) or "")[:400]
    return {"run": run, "tier1": a.get("tier1"), "critic": a.get("critic"), "report": a.get("report")}

def submit(case, tag, run=None, scored=True):
    info = A.SEND[case["integration"]](case, tag, run)
    rid = resolve(case, info)
    rec = {"tag": tag, "case": case["id"], "scored": scored, "integration": case["integration"], "info": info, "run_id": rid}
    if rid:
        seen.add(rid)
        full = fetch(rid)
        if full:
            json.dump(slim(full), open(os.path.join(A.OUT, "results", tag + ".json"), "w"), ensure_ascii=False, indent=1)
            rep = full["analyzed"].get("report") or {}
        s, lst = A.http("GET", "/v1/runs?limit=60")
        row = next((x for x in lst["runs"] if x["run_id"] == rid), None)
        if row:
            rec.update(badge=row["badge"], verdict_status=row["verdict_status"], failure_codes=row["failure_codes"], severity=row["severity"],
                       output_item_count=row["output_item_count"], agent_id=row["identity"]["agent_id"], what=row["operator_what_happened"])
    log.write(json.dumps(rec, ensure_ascii=False) + "\n"); log.flush()
    print(tag, rec.get("badge"), rec.get("failure_codes"), flush=True)
    return rec

# 1. contracts, through the documented API
done = {}
for c in cases.values():
    k = c.get("contract")
    if not k or c["agent"] in done: continue
    inv = {}
    if "min_results" in k: inv["min_output_count"] = k["min_results"]
    if "max_results" in k: inv["max_output_count"] = k["max_results"]
    if "required_tools" in k: inv["required_tools"] = k["required_tools"]
    if k.get("never_empty"): inv["disallow_zero_results"] = True
    if k.get("require_all_pages"): inv["require_pagination_exhaustion"] = True
    body = {"agent_id": c["agent"], "mission": k["mission"], "department": "local", "invariants": inv}
    if k.get("critic_policy"): body["critic_policy"] = k["critic_policy"]
    s, r = A.http("PUT", "/v1/contracts/" + c["agent"], body)
    json.dump({"request": body, "status": s, "response": r}, open(os.path.join(A.OUT, "payloads", "contract-%s.json" % c["agent"]), "w"), ensure_ascii=False, indent=1)
    print("contract", c["agent"], s, flush=True)
    done[c["agent"]] = s

# 2. history: warm-ups, then the natural-variation run, then the sharp drop
pairs = {"F59": "V59", "F60": "V60", "F61": "V61", "F62": "V62", "F63": None}
for f, v in pairs.items():
    fc = cases[f]
    for i, w in enumerate(fc["warmups"]):
        submit(fc, "%s-warmup%d" % (f, i + 1), run=w, scored=False)
    if v: submit(cases[v], v)
    submit(fc, f)

# 3. everything else, in a fixed shuffled order
rest = [k for k in cases if k not in pairs and k not in pairs.values()]
random.Random(3).shuffle(rest)
for k in rest:
    submit(cases[k], k)
