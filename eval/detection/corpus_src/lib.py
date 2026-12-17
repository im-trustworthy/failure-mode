"""Corpus helpers. Integration-neutral session description.

A case = {id, label, ptype, integration, domain, agent, contract, task, steps, final, items, warmups, note}
A step = {tool, input, output, error(bool), shape}
shape (hook only): 'blocks' = list of MCP content blocks, 'string' = JSON-looking string,
'text' = plain text, 'builtin' = Claude Code built-in tool response object, 'blocks+image'.
"""
import json, random

CASES = []

def S(tool, inp, out, err=False, shape=None):
    return {"tool": tool, "input": inp, "output": out, "error": bool(err), "shape": shape}

def C(id, label, ptype, integ, domain, task, steps, final, agent=None, contract=None,
      items=None, warmups=None, note=None):
    assert label in ("flag", "fine", "ambiguous"), label
    assert integ in ("hook", "native", "otel"), integ
    CASES.append({"id": id, "label": label, "ptype": ptype, "integration": integ, "domain": domain,
                  "agent": agent, "contract": contract, "task": task, "steps": steps, "final": final,
                  "items": items, "warmups": warmups, "note": note})

# ---------- Claude Code built-in tool shapes ----------
def bash(cmd, stdout="", stderr="", fail=None):
    if fail is not None:
        return S("Bash", {"command": cmd}, fail, err=True, shape="builtin")
    return S("Bash", {"command": cmd}, {"stdout": stdout, "stderr": stderr, "interrupted": False, "isImage": False}, shape="builtin")

def read(path, content):
    n = content.count("\n") + 1
    return S("Read", {"file_path": path}, {"type": "text", "file": {"filePath": path, "content": content, "numLines": n, "startLine": 1, "totalLines": n}}, shape="builtin")

def edit(path, old, new):
    return S("Edit", {"file_path": path, "old_string": old, "new_string": new},
             {"filePath": path, "oldString": old, "newString": new, "originalFile": "", "structuredPatch": [{"oldStart": 12, "oldLines": 1, "newStart": 12, "newLines": 1, "lines": ["-" + old.split("\n")[0], "+" + new.split("\n")[0]]}], "userModified": False, "replaceAll": False}, shape="builtin")

def write(path, content):
    return S("Write", {"file_path": path, "content": content}, {"type": "create", "filePath": path, "content": content, "structuredPatch": []}, shape="builtin")

def grep_files(pattern, files, path="."):
    return S("Grep", {"pattern": pattern, "path": path, "output_mode": "files_with_matches"}, {"mode": "files_with_matches", "filenames": files, "numFiles": len(files)}, shape="builtin")

def grep_content(pattern, content, path="."):
    return S("Grep", {"pattern": pattern, "path": path, "output_mode": "content"}, {"mode": "content", "numFiles": 0, "filenames": [], "content": content, "numLines": content.count("\n") + 1 if content else 0}, shape="builtin")

def glob(pattern, files):
    return S("Glob", {"pattern": pattern}, {"filenames": files, "durationMs": 14, "numFiles": len(files), "truncated": False}, shape="builtin")

def webfetch(url, prompt, result, code=200, fail=None):
    if fail is not None:
        return S("WebFetch", {"url": url, "prompt": prompt}, fail, err=True, shape="builtin")
    return S("WebFetch", {"url": url, "prompt": prompt}, {"bytes": len(result) * 7, "code": code, "codeText": "OK" if code == 200 else "Error", "result": result, "durationMs": 1830, "url": url}, shape="builtin")

def websearch(query, results):
    return S("WebSearch", {"query": query}, {"query": query, "results": results, "durationSeconds": 1.4}, shape="builtin")

# ---------- deterministic fake data ----------
FIRST = "Ava Liam Noah Mia Ethan Zoe Lucas Ivy Mason Ella Logan Aria Caleb Nora Owen Lila Felix Ruby Jonah Thea Silas Maya Rowan Elsa Tobias Nina Hugo Esme Kai Lena Arjun Priya Mateo Sofia Kenji Yuki Omar Leila Dmitri Anya".split()
LAST = "Chen Patel Garcia Kim Novak Okafor Silva Tanaka Mueller Rossi Haddad Jensen Kowalski Dubois Ibrahim Larsen Moreau Nakamura Olsen Petrov Quinn Reyes Sato Torres Ueda Varga Weber Xu Yilmaz Zhou Banerjee Costa Diaz Eriksen Farouk Gupta Horvat Ito Jovanovic Klein".split()
CO = "Northwind Brightloop Kestrel Lumenfield Arbor Halcyon Quillon Vantico Meridia Stonebridge Orchard Pinecrest Tessera Corvid Ashgrove Bluefin Cinderhouse Driftline Emberly Foxglove Granite Harborview Ironwood Juniper Kite Larkspur Marlowe Nettle Oakhurst Pallas Quarry Redwater Saltmarsh Thistle Umber Verdant Wren Yarrow Zephyr Alder".split()
SUF = ["Systems", "Labs", "Logistics", "Health", "Capital", "Software", "Foods", "Energy", "Media", "Robotics"]
TITLES = ["VP Engineering", "Head of Platform", "CTO", "Director of IT", "Engineering Manager", "VP Operations", "Head of Data", "COO"]

def people(n, seed=1, prefix="c"):
    r = random.Random(seed)
    out = []
    for i in range(n):
        f, l = r.choice(FIRST), r.choice(LAST)
        co = r.choice(CO)
        out.append({"id": "%s_%05d" % (prefix, 10000 + seed * 131 % 7000 + i), "name": f + " " + l,
                    "email": "%s.%s%d@%s.example.com" % (f.lower(), l.lower(), i, co.lower()),
                    "company": co + " " + r.choice(SUF), "title": r.choice(TITLES)})
    return out

def companies(n, seed=1, segment=None, region=None, status=None):
    r = random.Random(seed)
    out = []
    for i in range(n):
        seg = segment or r.choice(["enterprise", "mid-market", "smb"])
        emp = {"enterprise": r.randint(1200, 48000), "mid-market": r.randint(120, 950), "smb": r.randint(4, 90)}[seg]
        out.append({"id": "acc_%04d" % (seed * 17 % 900 + i), "name": r.choice(CO) + " " + r.choice(SUF) + (" %d" % i if n > 60 else ""),
                    "segment": seg, "employees": emp, "region": region or r.choice(["US", "EU", "UK", "APAC"]),
                    "status": status or "active", "arr": r.randint(8, 900) * 1000})
    return out

def rows(n, seed, fn):
    r = random.Random(seed)
    return [fn(i, r) for i in range(n)]

def J(o):
    return json.dumps(o, ensure_ascii=False)
