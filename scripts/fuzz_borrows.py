#!/usr/bin/env python3
"""Programs which read a value out of a container, let go of the container and use the value.

Every way of holding and reading a value is crossed with every way of dropping what holds it, and a
second set of forms passes the value on, binds it in a pattern, carries it round a loop or reads it
in a thunk. Each program is built with every check given and must print the values it read:
AddressSanitizer for reading freed memory, `LIN_VERIFY_RC=exact` for the ownership plan.

    scripts/fuzz_borrows.py --lin target/release/lin --count 200 --seed 1 --out /tmp/borrows \\
        --asan-runtime target/asan-runtime/x86_64-unknown-linux-gnu/debug/liblin_runtime.a

`--count 0` runs them all.
"""

import argparse
import concurrent.futures
import os
import random
import subprocess
import sys
from collections import Counter

TEXT = "a long enough string "

PRELUDE = """import { print } from "std/io"
import { range, map, for, while } from "std/iter"
import { length, push, pop, removeAt, at, sortBy } from "std/array"
import { async, await } from "std/async"

type Box = { "rows": String[], "tag": Int32 }
type Holder = { "lists": String[][] }
type Inner = { "inner": { "rows": String[] } }
type Rec = { "name": String }
type Sum = { "type": "a", "name": String } | { "type": "b", "n": Int32 }

val names = (n: Int32): String[] => range(0, 3).map(i => "a long enough string ${n} ${i}")
val make = (n: Int32): String[][] => range(0, 3).map(i => range(0, 2).map(k => "a long enough string ${n} ${i} ${k}"))
val recs = (n: Int32): Rec[] => range(0, 3).map(i => { "name": "a long enough string ${n} ${i}" })
val sums = (n: Int32): Sum[] => range(0, 3).map(i => { "type": "a", "name": "a long enough string ${n} ${i}" })
val maybes = (n: Int32): (String[] | Null)[] => range(0, 3).map(i => if i < 3 then names(n) else null)
val anys = (n: Int32): AnyVal => { "a": { "k": names(n) } }
"""

# name -> (type of what is held, its constructor, the reads of `row`, the store which drops it)
HOLDERS = {
    "index": ("String[][]", "make(n)", ["val row = held[1]"], "held[1] = [\"new\"]"),
    "at": ("String[][]", "make(n)", ["val row = held.at(1)"], "held[1] = [\"new\"]"),
    "destructure": ("String[][]", "make(n)", ["val [a, row, c] = held"], "held[1] = [\"new\"]"),
    "alias": ("String[][]", "make(n)", ["val other = held", "val row = other[1]"], "held[1] = [\"new\"]"),
    "element": ("String[][]", "make(n)", ["val row = held[1][0]"], "held[1] = [\"new\"]"),
    "middle": ("String[][]", "make(n)", ["val mid = held[1]", "val row = mid[0]"], "held[1] = [\"new\"]"),
    "union": ("(String[] | Null)[]", "maybes(n)", ["val row = held[1]"], "held[1] = [\"new\"]"),
    "anyval": ("AnyVal", "make(n)", ["val row = held[1]"], "held[1] = [\"new\"]"),
    "map": ("{ String: String[] }", "{ \"a\": names(n), \"k\": names(n) }", ["val row = held[\"k\"]"], "held[\"k\"] = [\"new\"]"),
    "field": ("Box", "{ \"rows\": names(n), \"tag\": n }", ["val row = held[\"rows\"]"], "held[\"rows\"] = [\"new\"]"),
    "record-list": ("Box[]", "range(0, 3).map(i => { \"rows\": names(n), \"tag\": i })", ["val row = held[1][\"rows\"]"], "held[1] = { \"rows\": [\"new\"], \"tag\": 0 }"),
    "deep": ("String[][][]", "[make(n)]", ["val row = held[0][1]"], "held[0] = [[\"new\"]]"),
    "deep-named": ("String[][][]", "[make(n)]", ["val mid = held[0]", "val row = mid[1]"], "held[0] = [[\"new\"]]"),
    "deep-element": ("String[][][]", "[make(n)]", ["val row = held[0][1][0]"], "held[0] = [[\"new\"]]"),
    "deep-string": ("String[][]", "[names(n)]", ["val row = held[0][1]"], "held[0] = [\"new\"]"),
    "deep-anyval": ("AnyVal", "[make(n)]", ["val row = held[0][1]"], "held[0] = [[\"new\"]]"),
    "deep-union": ("(String[] | Null)[][]", "[maybes(n)]", ["val row = held[0][1]"], "held[0] = [[\"new\"]]"),
    "deep-narrowed": ("(String[] | Null)[][]", "[maybes(n)]", ["val found = held[0][1]", "val row = if found is String[] then found else null"], "held[0] = [[\"new\"]]"),
    "map-of-lists": ("{ String: String[][] }", "{ \"a\": make(n) }", ["val row = held[\"a\"][1]"], "held[\"a\"] = [[\"new\"]]"),
    "map-of-maps": ("{ String: { String: String[] } }", "{ \"a\": { \"k\": names(n) } }", ["val row = held[\"a\"][\"k\"]"], "held[\"a\"] = { \"k\": [\"new\"] }"),
    "anyval-map": ("AnyVal", "anys(n)", ["val row = held[\"a\"][\"k\"]"], "held[\"a\"] = { \"k\": [\"new\"] }"),
    "record-field": ("Holder", "{ \"lists\": make(n) }", ["val row = held[\"lists\"][1]"], "held[\"lists\"] = [[\"new\"]]"),
    "record-record": ("Inner", "{ \"inner\": { \"rows\": names(n) } }", ["val row = held[\"inner\"][\"rows\"]"], "held[\"inner\"] = { \"rows\": [\"new\"] }"),
    "element-field": ("Holder[]", "[{ \"lists\": make(n) }]", ["val row = held[0][\"lists\"][1]"], "held[0] = { \"lists\": [[\"new\"]] }"),
    "records": ("Rec[][]", "[recs(n)]", ["val row = held[0][1]"], "held[0] = [{ \"name\": \"new\" }]"),
    "record-name": ("Rec[][]", "[recs(n)]", ["val row = held[0][1][\"name\"]"], "held[0] = [{ \"name\": \"new\" }]"),
    "sum": ("Sum[][]", "[sums(n)]", ["val row = held[0][1]"], "held[0] = [{ \"type\": \"b\", \"n\": 1 }]"),
}

# The ways of dropping: the store above in a branch of some kind, or a list method, or only a release.
DROPS = ["if", "match", "loop", "nested-loop", "closure", "call", "pop", "removeAt", "give", "release", "assign"]
LIST_HOLDERS = {"index", "at", "destructure", "alias", "element", "middle", "union", "record-list", "deep", "deep-named", "deep-element", "element-field"}


def matrix(holder, drop, pin, scope):
    ty, make, reads, write = HOLDERS[holder]
    if drop in ("pop", "removeAt", "give") and holder not in LIST_HOLDERS:
        return None
    if drop == "assign" and scope == "param":
        return None
    top = ""
    lines = ["var seen = \"\"", "var turns = 0"]
    if scope == "module":
        top += "var shared = %s\n" % make.replace("(n)", "(1)").replace("tag\": n", "tag\": 1")
        reads = [r.replace("held", "shared") for r in reads]
        write = write.replace("held", "shared")
    elif scope != "param":
        lines.append("%s held: %s = %s" % ("var" if drop == "assign" else "val", ty, make))
    name = "shared" if scope == "module" else "held"
    lines += reads
    stmt = write
    if drop == "loop":
        stmt = "range(0, n).for(i =>\n      %s)" % write
    elif drop == "nested-loop":
        stmt = "range(0, n).for(i =>\n      range(0, i).for(k =>\n        %s))" % write
    elif drop == "closure":
        lines.append("val put = () => %s" % write)
        stmt = "put()"
    elif drop == "call":
        if scope == "module":
            return None
        top += "val eat = (held: %s): Null => %s\n" % (ty, write)
        stmt = "eat(held)"
    elif drop == "pop":
        stmt = "val gone = %s.pop()" % name
    elif drop == "removeAt":
        stmt = "val gone = %s.removeAt(%s.length() - 1)" % (name, name)
    elif drop == "give":
        if scope != "local":
            return None
        top += "var sink: %s[] = []\nval keep = (h: %s): Null => sink.push(h)\nval wipe = (): Null =>\n  val got = sink.pop()\n" % (ty, ty)
        stmt = "keep(held)\n    wipe()"
    elif drop == "release":
        stmt = "seen = \"a ${%s}\"" % name
    elif drop == "assign":
        stmt = "%s = %s" % (name, make)
    pinned = ["seen = \"p${n}\""] if pin else []
    body = "".join("  %s\n" % line for line in lines)
    if drop == "match":
        arm = lambda extra: "".join("      %s\n" % s for s in pinned + [write, "turns = turns + %d" % extra])
        body += "  match n\n    is 3 =>\n" + arm(1) + "    else =>\n" + arm(2)
    else:
        arm = lambda extra: "".join("    %s\n" % s for s in pinned + [stmt, "turns = turns + %d" % extra])
        body += "  if n > 2 then\n" + arm(1) + "  else\n" + arm(2)
    body += "  return \"${row} ${turns}\"\n"
    params = "n: Int32, held: %s" % ty if scope == "param" else "n: Int32"
    src = PRELUDE + top + "\nval subject = (%s): String =>\n%s\n" % (params, body)
    if scope == "param":
        src += "val given = (n: Int32): %s => %s\nprint(subject(3, given(3)))\nprint(subject(1, given(1)))\n" % (ty, make)
    elif scope == "module":
        # Each call starts from whole data: the one before has stored into it.
        reset = "shared = %s\n" % make.replace("(n)", "(1)").replace("tag\": n", "tag\": 1")
        src += "print(subject(3))\n%sprint(subject(1))\n" % reset
    else:
        src += "print(subject(3))\nprint(subject(1))\n"
    return src


# Forms the matrix has no place for. `DROP` is replaced by each store in `NEIGHBOUR_DROPS`.
NEIGHBOUR_DROPS = {
    "set": "all[1] = [\"new\"]",
    "set-in-arm": "if n > 2 then\n    all[1] = [\"new\"]\n    turns = turns + 1\n  else\n    all[1] = [\"x\"]\n    turns = turns + 2",
    "empty": "all = []",
    "empty-in-arm": "if n > 2 then\n    all = []\n    turns = turns + 1\n  else\n    all = []\n    turns = turns + 2",
    "none-in-arm": "if n > 2 then\n    seen = \"a ${all}\"\n    turns = turns + 1\n  else\n    seen = \"b ${all}\"\n    turns = turns + 2",
}

NEIGHBOURS = {
    "captured-read": "  val read = () => all[1]\n  val row = read()\n  DROP\n  return \"${row}\"",
    "read-in-closure": "  val inside = (): String =>\n    val row = all[1]\n    DROP\n    return \"${row}\"\n  return inside()",
    "captured-row": "  val row = all[1]\n  val later = () => \"${row}\"\n  DROP\n  return later()",
    "closure-given-row": "  val row = all[1]\n  val use = (r: String[]): String =>\n    if all.length() > 1 then\n      all[1] = [\"new\"]\n    return \"${r}\"\n  DROP\n  return use(row)",
    "function-given-row-and-holder": "  val row = all[1]\n  DROP\n  return overwrite(row, all)",
    "row-pushed-on": "  val row = all[1]\n  val kept: String[][] = []\n  kept.push(row)\n  DROP\n  return \"${kept}\"",
    "returned-from-arm": "  val row = if n > 2 then all[1] else all[2]\n  DROP\n  return \"${row}\"",
    "returned-early": "  if n > 2 then\n    val row = all[1]\n    DROP\n    return \"${row}\"\n  return \"${all}\"",
    "match-binding": "  match all\n    is [a, row, c] =>\n      DROP\n      return \"${row}\"\n    else => return \"none\"",
    "match-element": "  match all[1]\n    is [first, second] =>\n      DROP\n      return \"${first} ${second}\"\n    else => return \"${all}\"",
    "object-destructure": "  val box: Box = { \"rows\": all[1], \"tag\": n }\n  val { \"rows\": row } = box\n  box[\"rows\"] = [\"new\"]\n  DROP\n  return \"${row}\"",
    "tuple": "  val both: [String[], String[]] = [all[1], all[2]]\n  val row = both[0]\n  DROP\n  return \"${row} ${both}\"",
    "tuple-in-list": "  val pairs: [String[], Int32][] = [[names(n), 1]]\n  val row = pairs[0][0]\n  if n > 2 then\n    pairs[0] = [[\"new\"], 2]\n    turns = turns + 1\n  else\n    pairs[0] = [[\"new\"], 3]\n    turns = turns + 2\n  DROP\n  return \"${row}\"",
    "narrowed-record": "  var box: Box | Null = { \"rows\": names(n), \"tag\": n }\n  if box is Box then\n    val row = box[\"rows\"]\n    box = null\n    DROP\n    return \"${row}\"\n  return \"none\"",
    "previous-turn": "  var prev = all[0]\n  var out = \"\"\n  range(0, 3).for(i =>\n    val row = all[i]\n    all[i] = [\"new ${i}\"]\n    out = \"${out}${prev}\"\n    prev = row)\n  DROP\n  return \"${out} ${prev}\"",
    "next-turn": "  var held = all[0]\n  var out = \"\"\n  range(0, 3).for(i =>\n    out = \"${out}${held}\"\n    held = all[(i + 1) % 3]\n    all[(i + 1) % 3] = [\"new ${i}\"])\n  DROP\n  return \"${out} ${held}\"",
    "while-turns": "  val row = all[1]\n  var i = 0\n  var out = \"\"\n  while(() =>\n    out = \"${out}${row}\"\n    all[1] = [\"new ${i}\"]\n    i = i + 1\n    return i < n)\n  DROP\n  return out",
    "for-over-row": "  var out = \"\"\n  all[1].for(s =>\n    all[1] = [\"new\"]\n    out = \"${out}${s}\")\n  DROP\n  return out",
    "for-over-holder": "  var out = \"\"\n  all.for(row =>\n    all = [[\"x\"], [\"y\"], [\"z\"]]\n    out = \"${out}${row}\")\n  DROP\n  return out",
    "map-drops-source": "  val copied = all.map(row =>\n    all[0] = [\"new\"]\n    all[2] = [\"new\"]\n    return row)\n  DROP\n  return \"${copied}\"",
    "sort-drops-source": "  val sorted = all[1].sortBy(s =>\n    all[1] = [\"new\"]\n    return s)\n  DROP\n  return \"${sorted}\"",
    "thunk-reads": "  val row = all[1]\n  val task = async(() => \"${row}\")\n  DROP\n  return \"${await(task)}\"",
    "thunk-drops": "  val task = async(() =>\n    var inner = make(n)\n    val row = inner[1]\n    if n > 2 then\n      inner = []\n    else\n      inner[1] = [\"new\"]\n    return \"${row}\")\n  DROP\n  return \"${await(task)}\"",
}


def neighbour(form, drop, pin):
    body = NEIGHBOURS[form]
    lines = []
    for line in body.split("\n"):
        if line.strip() == "DROP":
            indent = line[: len(line) - len(line.lstrip())]
            stmt = NEIGHBOUR_DROPS[drop]
            if pin:
                stmt = "seen = \"p${n}\"\n  " + stmt
            lines += [indent + s[2:] if s.startswith("  ") else indent + s for s in stmt.split("\n")]
        else:
            lines.append(line)
    return (PRELUDE + "val overwrite = (r: String[], h: String[][]): String =>\n  if h.length() > 1 then\n    h[1] = [\"new\"]\n  return \"${r}\"\n"
            + "\nval subject = (n: Int32): String =>\n  var seen = \"\"\n  var turns = 0\n  var all = make(n)\n"
            + "\n".join(lines) + "\n\nprint(subject(3))\nprint(subject(1))\n")


def programs():
    out = {}
    for holder in HOLDERS:
        for drop in DROPS:
            for pin in (0, 1):
                for scope in ("local", "param", "module"):
                    src = matrix(holder, drop, pin, scope)
                    if src:
                        out["%s_%s_%d_%s" % (holder, drop, pin, scope)] = src
    for form in NEIGHBOURS:
        for drop in NEIGHBOUR_DROPS:
            for pin in (0, 1):
                out["%s_%s_%d" % (form, drop, pin)] = neighbour(form, drop, pin)
    return out


def check(args, name, src):
    """The failures of one program, as (kind, detail); `nobuild` for one the checker refuses."""
    path = os.path.join(args.out, name + ".lin")
    exe = os.path.join(args.out, name + ".bin")
    with open(path, "w") as f:
        f.write(src)
    builds = []
    if args.asan_runtime:
        builds.append(("asan", {"LIN_SANITIZE": "address", "LIN_ASAN_RUNTIME_LIB": os.path.abspath(args.asan_runtime)}))
    if args.exact:
        builds.append(("exact", {"LIN_VERIFY_RC": "exact"}))
    failures = []
    for kind, extra in builds or [("run", {})]:
        env = dict(os.environ, LIN_BUILD_CACHE="0", **extra)
        built = subprocess.run([args.lin, "build", path, "-o", exe], env=env, capture_output=True, text=True, timeout=600)
        if built.returncode:
            text = built.stderr + built.stdout
            if "rc-exact" not in text:
                return [("nobuild", text[:400])]
            failures.append(("verifier", next((l for l in text.split("\n") if "exact-" in l), "")))
            continue
        ran = subprocess.run([exe], capture_output=True, text=True, timeout=120)
        os.remove(exe)
        if "AddressSanitizer" in ran.stderr:
            failures.append(("asan", ran.stderr.split("AddressSanitizer: ")[1].split()[0]))
        elif ran.returncode or TEXT not in ran.stdout:
            failures.append(("output", (ran.stdout + ran.stderr)[:400]))
    if not failures:
        os.remove(path)
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--lin", required=True)
    parser.add_argument("--asan-runtime")
    parser.add_argument("--exact", action="store_true", help="also build under LIN_VERIFY_RC=exact")
    parser.add_argument("--count", type=int, default=0, help="how many programs, chosen by --seed (0: all)")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--only", help="only programs whose name contains this")
    parser.add_argument("--jobs", type=int, default=8)
    parser.add_argument("--out", required=True, help="failing programs are left here")
    args = parser.parse_args()
    os.makedirs(args.out, exist_ok=True)
    args.out = os.path.abspath(args.out)
    args.lin = os.path.abspath(args.lin)
    all_programs = programs()
    names = sorted(n for n in all_programs if not args.only or args.only in n)
    if args.count and args.count < len(names):
        names = sorted(random.Random(args.seed).sample(names, args.count))
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        results = list(pool.map(lambda n: (n, check(args, n, all_programs[n])), names))
    kinds = Counter(k for _, fs in results for k, _ in fs)
    print("%d programs, %d clean, failures: %s" % (len(results), sum(1 for _, fs in results if not fs), dict(kinds)))
    for name, failures in results:
        for kind, detail in failures:
            print(name, kind, " ".join(detail.split())[:200])
    return 1 if set(kinds) - {"nobuild"} else 0


if __name__ == "__main__":
    sys.exit(main())
