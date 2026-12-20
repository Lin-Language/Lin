# Random programs with a model of record aliasing, for lost writes through implicit copies.
# The model runs the ideal semantics (an implicit conversion never copies) and notes
#   lost : a write went through a value that is really a converted copy (a compile error is required)
#   stale: a read went through a real copy after the original changed (output is not compared)
import random, sys, os, json
HDR = '''import { print } from "std/io"
import { push, length } from "std/array"
import { for, map } from "std/iter"
type Base = { "v": Int32 }
type Acc = { "v": Int32, "id": Int32 }
type Opt = { "v": Int32 | Null }
'''
class Obj:
    def __init__(s, layout, v): s.layout = layout; s.v = v; s.ver = 0
class Ref:
    def __init__(s, obj, copy=False): s.obj = obj; s.copy = copy; s.ver = obj.ver
class M:
    def __init__(s): s.lost = False; s.stale = False; s.out = []; s.k = 100
    def nk(s): s.k += 7; return s.k
    def write(s, r, v):
        if r.copy: s.lost = True
        r.obj.v = v; r.obj.ver += 1
        if not r.copy: r.ver = r.obj.ver
    def read(s, r):
        if r.copy and r.ver != r.obj.ver: s.stale = True
        return r.obj.v
def conv(r, target):
    # target: a named record type name, "inline", or "boxed"
    if target in ("inline", "boxed"): return r
    if r.obj.layout != target: return Ref(r.obj, True)
    return r

PT = {"named": "Base", "inline": '{ "v": Int32 }', "nullable": "Base | Null", "any": "AnyVal", "union": "Base | Int32"}

def gen(seed):
    rnd = random.Random(seed); m = M(); L = []
    feats = set()
    # ---- helper functions
    L.append('val hw = (q: Base): Null =>\n  q["v"] = q["v"] + 1000\n  return null')
    L.append('val hwi = (q: { "v": Int32 }): Null =>\n  q["v"] = q["v"] + 2000\n  return null')
    L.append('val hr = (q: Base): Int32 => q["v"]')
    # ---- the function under test
    pk = rnd.choice(["named", "named", "named", "inline", "nullable", "any", "union"])
    nops = rnd.randint(1, 3)
    ops = [rnd.choice(["w", "r", "alias", "var", "store", "closure", "pass_w", "pass_wi", "pass_r", "r", "aliasr"]) for _ in range(nops)]
    ret = rnd.random() < 0.2 and pk in ("named", "inline")
    body = []; ks = []
    for i, op in enumerate(ops):
        k = m.nk(); ks.append(k)
        if op == "w": body.append('p["v"] = %d' % k)
        elif op == "r": body.append('print("f%d ${p["v"]}")' % i)
        elif op == "alias": body += ['val m%d = p' % i, 'm%d["v"] = %d' % (i, k)]
        elif op == "aliasr": body += ['val m%d = p' % i, 'print("m%d ${m%d["v"]}")' % (i, i)]
        elif op == "var": body += ['var c%d = p' % i, 'c%d["v"] = %d' % (i, k)]
        elif op == "store": body += ['val l%d = [p]' % i, 'l%d[0]["v"] = %d' % (i, k)]
        elif op == "closure": body += ['val k%d = () => p["v"] = %d' % (i, k), 'k%d()' % i]
        elif op == "pass_w": body.append('hw(p)')
        elif op == "pass_wi": body.append('hwi(p)')
        elif op == "pass_r": body.append('print("hr%d ${hr(p)}")' % i)
    def run_f(arg):
        # arg: Ref as seen by the parameter (after the call's conversion). Returns the returned Ref or None.
        # inside a boxed/any/nullable parameter the body works on the narrowed name
        direct = arg            # writes p["v"] = .. : for a boxed narrowing these go to the stored value
        whole = arg             # uses of the whole narrowed value
        if pk in ("any", "union"):
            whole = conv(arg, "Base")
        for i, op in enumerate(ops):
            k = ks[i]
            if op == "w": m.write(direct, k)
            elif op == "r": m.out.append("f%d %d" % (i, m.read(direct)))
            elif op == "alias": m.write(whole, k)
            elif op == "aliasr": m.out.append("m%d %d" % (i, m.read(whole)))
            elif op == "var": m.write(whole, k)
            elif op == "store": m.write(whole, k)
            elif op == "closure": m.write(direct, k)
            elif op == "pass_w": r = conv(whole, "Base"); m.write(r, m.read(r) + 1000)
            elif op == "pass_wi": m.write(whole, m.read(whole) + 2000)
            elif op == "pass_r": m.out.append("hr%d %d" % (i, m.read(conv(whole, "Base"))))
        return whole if ret else None
    ind = "  "
    if pk in ("any", "union"):
        inner = "\n".join("      " + b for b in body)
        fb = "  match p\n    is Base =>\n%s\n      null\n    else => null\n  return null" % inner
    elif pk == "nullable":
        inner = "\n".join("    " + b for b in body)
        fb = "  if p != null then\n%s\n    null\n  return null" % inner
    else:
        fb = "\n".join("  " + b for b in body) + ("\n  return p" if ret else "\n  return null")
    rt = ""
    if ret and pk == "named": rt = ": Base"
    L.append('val f = (p: %s)%s =>\n%s' % (PT[pk], rt, fb))
    feats.add("param:" + pk)
    # ---- caller values
    ck = rnd.choice(["Acc", "Acc", "Base", "Opt", "AccU", "AnyAcc", "AnyBase", "Multi", "lit"])
    feats.add("caller:" + ck)
    obj = None; pre = []
    if ck == "Acc": obj = Obj("Acc", 1); pre.append('val c: Acc = { "v": 1, "id": 5 }'); root = "c"
    elif ck == "Base": obj = Obj("Base", 1); pre.append('val c: Base = { "v": 1 }'); root = "c"
    elif ck == "Opt": obj = Obj("Opt", 1); pre.append('val c: Opt = { "v": 1 }'); root = "c"
    elif ck == "AccU": obj = Obj("Acc", 1); pre += ['val a: Acc = { "v": 1, "id": 5 }', 'val c: Acc | Int32 = a']; root = "a"
    elif ck == "AnyAcc": obj = Obj("Acc", 1); pre += ['val a: Acc = { "v": 1, "id": 5 }', 'val c: AnyVal = a']; root = "a"
    elif ck == "AnyBase": obj = Obj("Base", 1); pre += ['val a: Base = { "v": 1 }', 'val c: AnyVal = a']; root = "a"
    elif ck == "Multi": obj = Obj("Acc", 1); pre += ['val a: Acc = { "v": 1, "id": 5 }', 'val c: Acc | Opt = a']; root = "a"
    else: obj = None; root = None
    L += pre
    narrowed = ck in ("Opt", "AccU", "AnyAcc", "AnyBase", "Multi")
    # static type of `c` inside the arm, as a conversion target for whole uses
    arm_static = {"Opt": "Opt", "AccU": "Acc", "AnyAcc": "Base", "AnyBase": "Base", "Multi": "Base"}.get(ck)
    stmts = []
    def base_ref():
        r = Ref(obj)
        if narrowed and arm_static: r = conv(r, arm_static)
        return r
    def call(form):
        if ck == "lit":
            lay = {"named": "Base", "nullable": "Base", "union": "Base", "any": "Map", "inline": "Acc"}[pk]
            o = Obj(lay, 9); arg = Ref(o); argsrc = '{ "v": 9, "id": 5 }'
            if form in ("dot",): form = "plain"
        else:
            arg = base_ref(); argsrc = "c"
        # a record handed to a union it is not a member of is converted to the member it fits
        tgt = {"named": "Base", "inline": "inline", "nullable": "Base", "any": "boxed", "union": "Base"}[pk]
        if ck == "Opt" and tgt == "inline": tgt = "Base"   # an Opt does not fit the inline bound: it is converted
        if ck != "lit": arg = conv(arg, tgt)
        feats.add("call:" + form)
        if form == "plain": src = 'f(%s)' % argsrc
        elif form == "dot": src = '%s.f()' % argsrc
        elif form == "fnval": stmts.append('val g = f'); src = 'g(%s)' % argsrc
        elif form == "lambda": src = '[0].for(_i => f(%s))' % argsrc
        r = run_f(arg)
        if ret and form != "lambda":
            k = m.nk(); stmts.append('val r%d = %s' % (k, src))
            if rnd.random() < 0.6:
                stmts.append('r%d["v"] = %d' % (k, k)); m.write(r, k); feats.add("ret-write")
            else:
                stmts.append('print("r ${r%d["v"]}")' % k); m.out.append("r %d" % m.read(r))
        else:
            stmts.append(src)
    for _ in range(1 if ck == "Opt" else rnd.randint(1, 3)):
        c = rnd.choice(["call", "call", "call", "nalias", "nvar", "nstore", "cw", "npass"])
        if c == "call":
            call(rnd.choice(["plain", "plain", "dot", "fnval"] + ([] if ck == "Opt" else ["lambda"])))
        elif ck != "lit" and c == "cw":
            k = m.nk(); stmts.append('c["v"] = %d' % k); m.write(Ref(obj), k)   # a direct write always reaches the record
        elif ck != "lit" and c in ("nalias", "nvar", "nstore"):
            k = m.nk(); r = base_ref(); feats.add(c)
            if c == "nalias": stmts += ['val v%d = c' % k, 'v%d["v"] = %d' % (k, k)]
            elif c == "nvar": stmts += ['var w%d = c' % k, 'w%d["v"] = %d' % (k, k)]
            else: stmts += ['val l%d = [c]' % k, 'l%d[0]["v"] = %d' % (k, k)]
            m.write(r, k)
        elif ck != "lit" and c == "npass":
            r = base_ref(); feats.add(c)
            if rnd.random() < 0.5: stmts.append('hw(c)'); r2 = conv(r, "Base"); m.write(r2, m.read(r2) + 1000)
            else:
                stmts.append('hwi(c)')
                if ck == "Opt": r = conv(r, "Base")
                m.write(r, m.read(r) + 2000)
    if narrowed:
        test = "Base" if ck != "AccU" or rnd.random() < 0.5 else "Acc"
        if ck == "AccU" and test == "Acc": pass
        L.append("match c\n  is %s =>\n%s\n    null\n  else => print(\"else\")" % (test, "\n".join("    " + s for s in stmts)))
    else:
        L += stmts
    if root:
        if ck == "Opt": L.append('print("root ${%s["v"] ?? -1}")' % root)
        else: L.append('print("root ${%s["v"]}")' % root)
        m.out.append("root %d" % obj.v)
    return HDR + "\n".join(L) + "\n", "".join(o + "\n" for o in m.out), {"lost": m.lost, "stale": m.stale, "feats": sorted(feats)}

if __name__ == "__main__":
    out, n, base = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]) if len(sys.argv) > 3 else 0
    os.makedirs(out, exist_ok=True)
    for i in range(n):
        src, want, meta = gen(base + i)
        open("%s/t%04d.lin" % (out, i), "w").write(src)
        open("%s/t%04d.want" % (out, i), "w").write(want)
        open("%s/t%04d.meta" % (out, i), "w").write(json.dumps(meta))
