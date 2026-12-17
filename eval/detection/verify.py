"""Checks the published cases against the hash files, and that the cases rebuild from their sources."""
import filecmp, glob, hashlib, os, shutil, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
SOURCES = ["lib", "flag1", "flag2", "fine1", "fine2", "amb", "pad", "build"]

def sha(parts):
    h = hashlib.sha256()
    for p in parts: h.update(open(p, "rb").read())
    return h.hexdigest()

def hashes(root):
    return {"labels": sha([os.path.join(root, "labels.tsv")]),
            "corpus": sha(sorted(glob.glob(os.path.join(root, "corpus", "*.json")))),
            "corpus_src": sha([os.path.join(HERE, "corpus_src", n + ".py") for n in SOURCES])}

def read(name):
    lines = [l.split()[0] for l in open(os.path.join(HERE, name)) if len(l.split()[0]) == 64]
    return dict(zip(["labels", "corpus", "corpus_src"], lines))

now, frozen, published = hashes(HERE), read("FROZEN.sha256"), read("PUBLISHED.sha256")
ok = True
for key, what in (("labels", "labels.tsv"), ("corpus", "corpus/*.json"), ("corpus_src", "corpus_src/*.py")):
    if now[key] == frozen[key]: state = "same as frozen"
    elif now[key] == published[key]: state = "same as published; differs from frozen by the changes listed in CHANGES.md"
    else: state = "DOES NOT MATCH either hash file"; ok = False
    print("%-18s %s" % (what, state))
if now["labels"] != frozen["labels"]:
    print("labels.tsv must never differ from the frozen labels."); ok = False

tmp = tempfile.mkdtemp(prefix="failuremode-eval-verify-")
try:
    shutil.copytree(os.path.join(HERE, "corpus_src"), os.path.join(tmp, "corpus_src"), ignore=shutil.ignore_patterns("__pycache__"))
    os.mkdir(os.path.join(tmp, "corpus"))
    subprocess.run([sys.executable, "-B", os.path.join(tmp, "corpus_src", "build.py")], check=True, stdout=subprocess.DEVNULL)
    names = sorted(os.path.basename(p) for p in glob.glob(os.path.join(HERE, "corpus", "*.json")))
    same = sum(filecmp.cmp(os.path.join(HERE, "corpus", n), os.path.join(tmp, "corpus", n), shallow=False) for n in names if os.path.exists(os.path.join(tmp, "corpus", n)))
    rebuilt_labels = filecmp.cmp(os.path.join(HERE, "labels.tsv"), os.path.join(tmp, "labels.tsv"), shallow=False)
    print("rebuilt from sources: %d of %d cases identical; labels %s" % (same, len(names), "identical" if rebuilt_labels else "DIFFER"))
    ok = ok and same == len(names) and rebuilt_labels
finally:
    shutil.rmtree(tmp, ignore_errors=True)
sys.exit(0 if ok else 1)
