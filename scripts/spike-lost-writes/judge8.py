import sys, json, glob, os, collections
d = sys.argv[1]; cats = collections.Counter(); show = collections.defaultdict(list)
for meta in sorted(glob.glob(d + "/*.meta")):
    n = meta[:-5]
    if not os.path.exists(n + ".got"): continue
    m = json.load(open(meta)); got = open(n + ".got").read(); want = open(n + ".want").read()
    if got.startswith("ERR:"):
        lostmsg = ("would not reach" in got) or ("is a copy" in got)
        if not lostmsg: c = "other-error"
        elif m["lost"]: c = "ok-rejected"
        else: c = "over-rejected"
    else:
        out = got.rsplit("rc=", 1)[0]
        if m["lost"]:
            c = "SILENT-LOSS" if out != want else "accepted-and-shared"
        elif m["stale"]: c = "stale-skip"
        else: c = "ok-same" if out == want else "MISMATCH"
    cats[c] += 1; show[c].append(os.path.basename(n))
for c, k in sorted(cats.items()): print(c, k, " ".join(show[c][:12]) if c in ("SILENT-LOSS", "MISMATCH", "other-error", "over-rejected") else "")
