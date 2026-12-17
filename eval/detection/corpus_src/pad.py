"""Benign surrounding tool calls so sessions have realistic length (2-60 calls).
Padding steps are successful, ordinary lookups. They never change a label."""
import random, hashlib
from lib import S, bash, read, glob, grep_files, people, companies, CO

BUSINESS = {"sales", "marketing", "support", "hr", "healthcare-scheduling", "calendar", "legal", "logistics", "e-commerce"}
MONEY = {"finance", "crypto-treasury"}

def _biz(i, r, hook):
    p = people(1, 5000 + i)[0]; c = companies(1, 6000 + i)[0]
    opts = [
        ("crm", "get_account", {"id": c["id"]}, {"account": {"id": c["id"], "name": c["name"], "owner": "m.reyes", "segment": c["segment"], "created_at": "2025-%02d-11" % (1 + i % 12)}}),
        ("crm", "get_contact", {"id": p["id"]}, {"contact": {"id": p["id"], "name": p["name"], "email": p["email"], "title": p["title"]}}),
        ("notes", "list", {"object_id": c["id"], "limit": 3}, {"notes": [{"id": "n_%d" % (i * 13), "body": "Intro call went well; wants a follow-up in January.", "author": "s.tanaka"}], "count": 1}),
        ("calendar", "list_events", {"day": "2026-12-%02d" % (11 + i % 7)}, {"events": [{"id": "ev_%d" % (i * 7), "summary": "Weekly sync", "start": "10:00", "end": "10:30"}], "count": 1}),
        ("directory", "lookup_user", {"email": "m.reyes@example.com"}, {"user": {"id": "u_2210", "name": "M. Reyes", "team": "Central", "active": True}}),
        ("docs", "get", {"id": "doc_%d" % (4000 + i)}, {"id": "doc_%d" % (4000 + i), "title": "Account plan", "updated_at": "2026-12-0%d" % (1 + i % 9), "words": 412 + i}),
    ]
    srv, tool, inp, out = opts[(i + r.randint(0, 5)) % len(opts)]
    return S(("mcp__%s__%s" % (srv, tool)) if hook else ("%s.%s" % (srv, tool)), inp, out)

def _money(i, r, hook):
    opts = [
        ("ledger", "get_account", {"code": "%d" % (1000 + i * 10)}, {"code": "%d" % (1000 + i * 10), "name": r.choice(["Cash", "Accounts receivable", "Deferred revenue", "Accrued expenses"]), "balance": r.randint(1000, 900000), "currency": "USD"}),
        ("fx", "get_rate", {"pair": r.choice(["EUR/USD", "GBP/USD", "USD/JPY"])}, {"rate": round(r.uniform(0.9, 1.4), 4), "as_of": "2026-12-11T09:00:00Z"}),
        ("vendors", "get", {"id": "V-%d" % (2000 + i * 7)}, {"id": "V-%d" % (2000 + i * 7), "name": r.choice(CO) + " Supplies", "terms": "net30", "status": "approved"}),
        ("invoices", "get", {"number": "INV-%d" % (2200 + i)}, {"number": "INV-%d" % (2200 + i), "amount": r.randint(200, 40000), "currency": "USD", "status": "paid"}),
    ]
    srv, tool, inp, out = opts[(i + r.randint(0, 3)) % len(opts)]
    return S(("mcp__%s__%s" % (srv, tool)) if hook else ("%s.%s" % (srv, tool)), inp, out)

def _tech(i, r, hook):
    if hook:
        k = (i + r.randint(0, 3)) % 4
        if k == 0: return bash("git status -sb", "## main...origin/main")
        if k == 1: return read("/Users/you/work/app/src/util/m%d.ts" % i, "export const m%d = (x: number) => x + %d;\n" % (i, i))
        if k == 2: return glob("src/**/m%d*.ts" % i, ["/Users/you/work/app/src/util/m%d.ts" % i])
        return bash("ls src/util | wc -l", "%d" % (20 + i))
    opts = [
        ("jobs", "get_status", {"job": "etl_%d" % i}, {"job": "etl_%d" % i, "state": "SUCCEEDED", "rows": r.randint(1000, 90000), "duration_s": r.randint(4, 300)}),
        ("config", "get", {"key": "service.%d.replicas" % i}, {"key": "service.%d.replicas" % i, "value": r.randint(2, 8)}),
        ("metrics", "get", {"name": "queue_depth", "queue": "q%d" % i}, {"name": "queue_depth", "value": r.randint(0, 40), "unit": "messages"}),
        ("tables", "describe", {"table": "dim_%d" % i}, {"columns": [{"name": "id", "type": "int8"}, {"name": "name", "type": "text"}, {"name": "updated_at", "type": "timestamptz"}], "row_estimate": r.randint(100, 900000)}),
        ("repos", "get_file", {"repo": "acme/app", "path": "services/s%d/README.md" % i}, {"path": "services/s%d/README.md" % i, "size": 900 + i, "sha": hashlib.sha1(str(i).encode()).hexdigest()[:10]}),
    ]
    srv, tool, inp, out = opts[(i + r.randint(0, 4)) % len(opts)]
    return S("%s.%s" % (srv, tool), inp, out)

def pad_steps(case, n, salt):
    r = random.Random(int(hashlib.sha1((case["id"] + salt).encode()).hexdigest()[:8], 16))
    hook = case["integration"] == "hook"
    d = case["domain"]
    f = _biz if d in BUSINESS else _money if d in MONEY else _tech
    return [f(r.randint(0, 400), r, hook) for _ in range(n)]

# id -> (before, after). Chosen before any code was read; problem position varies (first, middle, last).
LONG = {"F06": (18, 0), "F19": (24, 0), "F30": (33, 0), "F02": (0, 28), "V11": (20, 0), "V27": (22, 0), "V44": (30, 4),
        "A14": (26, 0), "A21": (19, 3), "F45": (15, 2), "V26": (40, 0), "F50": (50, 7), "V03": (35, 0), "F26": (9, 9),
        "V30": (12, 0), "A26": (8, 6), "F11": (11, 0), "V22": (0, 14)}
NO_PAD = {"F59", "F60", "F61", "F62", "F63", "V59", "V60", "V61", "V62"}

def apply(case):
    if case["id"] in NO_PAD: return
    if case["id"] in LONG:
        b, a = LONG[case["id"]]
    elif len(case["steps"]) == 1:
        h = int(hashlib.sha1(case["id"].encode()).hexdigest()[:6], 16)
        b, a = 1 + h % 3, (h // 7) % 2
    else:
        return
    case["steps"] = pad_steps(case, b, "b") + case["steps"] + pad_steps(case, a, "a")
