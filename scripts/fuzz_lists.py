#!/usr/bin/env python3
"""Differential fuzzer for chains of list, map and string functions.

Each program is a random chain (source, 1-4 steps, an ending) whose callbacks nest further chains,
write variables, lists and records, print and fault. It is built and run by every compiler given,
and also with each step bound to its own `val`, which defeats fusion; all outputs must agree.

    scripts/fuzz_lists.py --lin target/release/lin --runtime target/release/liblin_runtime.a \\
        --ref path/to/released/lin --seed 1 --count 500 --out /tmp/fuzz
"""

import argparse
import concurrent.futures
import copy
import os
import random
import shutil
import subprocess
import sys

PRELUDE = """import { print } from "std/io"
import { toString, join } from "std/string"
import { range, map, filter, reduce, for, find, some, every, flatMap, take, drop, takeWhile, dropWhile, sliding, pairwise, zipWith, intersperse, dedup } from "std/iter"
import { zip, sum, product, length, push, chunk, reverse, sortBy, sort, min, max, slice, append, unique, findIndex, groupBy, countBy, partition, scan } from "std/array"
import { entries, values, keys } from "std/object"
import { fromJson } from "std/json"

type R = { "a": Int32, "s": String }
type N = { "r": R, "k": Int32 }
type U = String | Int32
type O = Int32 | Null

val pair = <A, B>(a: A, b: B): [A, B] => [a, b]

val kU = (x: U): Int32 =>
  return match x
    is String => length(x)
    else => x

val kO = (x: O): Int32 =>
  if x == null then return -1
  return x
"""

SCALARS = ["I", "F", "S", "R", "N", "U", "O"]


def lst(t):
    return ("L", t)


def tname(t):
    if isinstance(t, str):
        return {"I": "Int32", "F": "Float64", "S": "String"}.get(t, t)
    if t[0] == "P":
        return "[%s, %s]" % (tname(t[1]), tname(t[2]))
    inner = tname(t[1])
    return inner + "[]"


def key(x, t, depth=0):
    """An Int32 derived from the value `x` of type `t`."""
    if t == "I":
        return x
    if t == "F":
        return "(if %s > 2.0 then 1 else 0)" % x
    if t == "S":
        return "length(%s)" % x
    if t == "R":
        return '%s["a"]' % x
    if t == "N":
        return '(%s["r"]["a"] + %s["k"])' % (x, x)
    if t == "U":
        return "kU(%s)" % x
    if t == "O":
        return "kO(%s)" % x
    if t[0] == "P":
        return "(%s + %s)" % (key(x + "[0]", t[1], depth), key(x + "[1]", t[2], depth))
    v = "e%d" % depth
    return "%s.map(%s => %s).sum()" % (x, v, key(v, t[1], depth + 1))


def literal(rng, t):
    if t == "I":
        return str(rng.randint(0, 9))
    if t == "F":
        return "%d.5" % rng.randint(0, 5)
    if t == "S":
        return '"%s"' % rng.choice(["", "a", "bb", "ccc", "dd"])
    if t == "R":
        return '{ "a": %d, "s": %s }' % (rng.randint(0, 9), literal(rng, "S"))
    if t == "N":
        return '{ "r": %s, "k": %d }' % (literal(rng, "R"), rng.randint(0, 5))
    if t == "U":
        return literal(rng, rng.choice("SI"))
    if t == "O":
        return rng.choice(["null", literal(rng, "I")])
    if t[0] == "P":
        return "[%s, %s]" % (literal(rng, t[1]), literal(rng, t[2]))
    return "[%s]" % ", ".join(literal(rng, t[1]) for _ in range(rng.randint(0, 3)))


def list_literal(rng, t, low=0, high=5):
    return "[%s]" % ", ".join(literal(rng, t) for _ in range(rng.randint(low, high)))


class Program:
    """Renders a spec: {seed, source, elem, steps: [{op, seed, acts}], end: {op, seed, acts}, wrap}."""

    def __init__(self, spec, split):
        self.spec = spec
        self.split = split
        self.decls = []
        self.counter = 0
        self.tags = 0
        self.effectful = 0
        self.writes_items = False

    def fresh(self, prefix):
        self.counter += 1
        return "%s%d" % (prefix, self.counter)

    def inner(self, rng, k):
        """A nested chain over the integer list `gs`, using the outer item's key `k`."""
        q, r = self.fresh("q"), self.fresh("r")
        return rng.choice([
            "gs.map(%s => %s + %s).sum()" % (q, q, k),
            "gs.filter(%s => %s > %s).length()" % (q, q, k),
            "(if gs.some(%s => %s == %s) then 1 else 0)" % (q, q, k),
            "gs.reduce(0, (%s, %s) => %s + %s * %s)" % (r, q, r, q, k),
            "gs.map(%s => gs.filter(%s => %s + %s > %s).length()).sum()" % (q, r, r, k, q),
            "zip(gs, gs.reverse()).map(%s => %s[0] * %s + %s[1]).sum()" % (q, q, k, q),
            "zip(gs, gs).map(([%s, %s]) => gs.map(z => z + %s + %s).sum()).sum()" % (q, r, r, k),
            "gs.map(%s => () => %s + %s).map(made => made()).sum()" % (q, q, k),
        ])

    def lambda_of(self, step, t, result, extra="", tag="s"):
        """A callback over an item of type `t`. `result` is a function of (item name, key expr)."""
        rng = random.Random(step["seed"])
        x = self.fresh("x")
        param, head = x, extra + x
        if not isinstance(t, str) and t[0] == "P" and "destructure" in step["acts"]:
            a, b = self.fresh("a"), self.fresh("b")
            param = "[%s, %s]" % (a, b)
            head = extra + param
            x = None
        item = x if x else "[%s, %s]" % (a, b)
        k = key(x, t) if x else "(%s + %s)" % (key(a, t[1]), key(b, t[2]))
        lines = []
        acts = step["acts"]
        effect = False
        if "destructure" in acts and t == "R":
            a, b = self.fresh("a"), self.fresh("b")
            lines.append('val { "a": %s, "s": %s } = %s' % (a, b, x))
            k = "(%s + length(%s) * 0)" % (a, b)
        if "closure" in acts:
            g = self.fresh("g")
            lines.append("val %s = () => %s" % (g, k))
            k = "%s()" % g
        if "print" in acts:
            lines.append('print("%s ${%s}")' % (tag, k))
            effect = True
        if "var" in acts:
            lines.append("c = (c * 3 + %s) %% 10007" % k)
            effect = True
        if "log" in acts:
            lines.append("push(log, %s)" % k)
            effect = True
        if "item" in acts and x:
            if t == "R":
                lines.append('%s["a"] = %s["a"] + 1' % (x, x))
                effect = self.writes_items = True
            elif t == "N":
                lines.append('%s["r"]["a"] = %s["r"]["a"] + 1' % (x, x))
                effect = self.writes_items = True
            elif not isinstance(t, str) and t[0] == "L":
                lines.append("push(%s, %s)" % (x, literal(rng, t[1])))
                effect = self.writes_items = True
        if "grow" in acts and self.spec.get("src_var"):
            lines.append("if length(src) < 7 then push(src, %s)" % literal(rng, self.spec["elem"]))
            effect = True
        if "set" in acts and self.spec.get("src_var"):
            lines.append("if length(src) > 1 then src[%d] = %s" % (rng.randint(0, 1), literal(rng, self.spec["elem"])))
            effect = True
        if "fault" in acts:
            lines.append('if %s == %d then print("${gs[99]}")' % (k, rng.randint(0, 12)))
        if "nested" in acts:
            k = "(%s + %s)" % (k, self.inner(rng, k))
        if "early" in acts:
            lines.append("if %s %% 2 == 0 then return %s" % (k, result(item, "(%s + 1)" % k, rng)))
        if "match" in acts and x and t in ("U", "O"):
            other = "String" if t == "U" else "Null"
            m = self.fresh("m")
            lines.append("val %s = match %s\n  is %s => 1\n  else => %s" % (m, x, other, x))
            k = "(%s + %s)" % (k, m)
        self.effectful += effect
        value = result(item, k, rng)
        if not lines:
            return "%s => %s" % (self.params(head), value)
        lines.append("return %s" % value)
        body = "\n".join("  " + part for line in lines for part in line.split("\n"))
        return "%s =>\n%s\n" % (self.params(head), body)

    def params(self, head):
        return "(%s)" % head if "," in head or head.startswith("[") else head

    def step(self, step, chain, t):
        """Append `step` to `chain`, a list of `t`; returns (chain, element type) or None."""
        op = step["op"]
        rng = random.Random(step["seed"] ^ 0x5A5A)
        self.tags += 1
        tag = "s%d" % self.tags

        def f(result, extra=""):
            return self.lambda_of(step, t, result, extra, tag)

        def dot(call):
            return "%s.%s" % (chain, call)

        if op == "map":
            return dot("map(%s)" % f(lambda x, k, r: self.transform(x, k, t, r))), t
        if op == "mapInt":
            return dot("map(%s)" % f(lambda x, k, r: k)), "I"
        if op == "mapPair":
            return dot("map(%s)" % f(lambda x, k, r: "pair(%s, %s)" % (x, k))), ("P", t, "I")
        if op == "mapRec":
            return dot('map(%s)' % f(lambda x, k, r: '{ "a": %s, "s": "v${%s}" }' % (k, k))), "R"
        if op == "mapClosure":
            made = dot("map(%s)" % f(lambda x, k, r: "() => %s" % k))
            return "%s.map(made => made())" % made, "I"
        if op == "filter":
            return dot("filter(%s)" % f(lambda x, k, r: "%s %% 3 != %d" % (k, r.randint(0, 2)))), t
        if op == "flatMap":
            return dot("flatMap(%s)" % f(lambda x, k, r: "[%s, %s]" % (x, x))), t
        if op == "takeWhile" or op == "dropWhile":
            return dot("%s(%s)" % (op, f(lambda x, k, r: "%s < %d" % (k, r.randint(2, 12))))), t
        if op == "reverse":
            return dot("reverse()"), t
        if op == "take" or op == "drop":
            return dot("%s(%d)" % (op, rng.randint(0, 4))), t
        if op == "slice":
            return dot("slice(%d)" % rng.randint(0, 2)), t
        if op == "sortBy":
            x = self.fresh("x")
            return dot("sortBy(%s => %s)" % (x, key(x, t))), t
        if op == "sort":
            return dot("sort((l, r) => %s - %s)" % (key("l", t), key("r", t))), t
        if op == "append":
            return dot("append(%s)" % literal(rng, t)), t
        if op == "zip":
            other = list_literal(rng, "I", 1)
            form = rng.randint(0, 2)
            if form == 0:
                return "zip(%s, %s)" % (chain, other), ("P", t, "I")
            if form == 1:
                return "zip(%s, %s)" % (other, chain), ("P", "I", t)
            return dot("zip(%s.reverse())" % other), ("P", t, "I")
        if op == "zipWith":
            if self.spec["source"] == "range":
                return None
            other = list_literal(rng, "I", 1)
            q = self.fresh("q")
            body = self.lambda_of(dict(step, acts=[a for a in step["acts"] if a != "destructure"]), t,
                                  lambda x, k, r: "%s + %s" % (k, q), "", tag)
            head, rest = body.split(" =>", 1)
            return "zipWith(%s, %s, (%s, %s) =>%s)" % (chain, other, head.strip("()"), q, rest), "I"
        if op == "sliding" or op == "chunk" or op == "pairwise":
            if op == "pairwise":
                return dot("pairwise()"), ("P", t, t)
            return dot("%s(%d)" % (op, rng.randint(1, 3))), lst(t)
        if op == "dedup" or op == "unique":
            if t not in ("I", "S"):
                return None
            return dot("%s()" % op), t
        if op == "scan":
            x = self.fresh("x")
            return dot("scan(0, (acc, %s) => (acc + %s) %% 1000)" % (x, key(x, t))), "I"
        raise ValueError(op)

    def transform(self, x, k, t, rng):
        if t == "I":
            return "(%s * 2 + %d) %% 1000" % (k, rng.randint(0, 3))
        if t == "F":
            return "%s + 1.5" % x
        if t == "S":
            return '"${%s}!"' % x
        if t == "R":
            return rng.choice([x, '{ "a": %s, "s": %s["s"] }' % (k, x) if x[0] != "[" else x])
        if t == "N":
            return rng.choice([x, '{ "r": %s["r"], "k": %s["k"] + 1 }' % (x, x) if x[0] != "[" else x])
        return x

    def ending(self, end, chain, t):
        op = end["op"]
        rng = random.Random(end["seed"] ^ 0xA5A5)

        def f(result, extra=""):
            return self.lambda_of(end, t, result, extra, "end")

        show = "print(toString(%s))"
        if op == "keep":
            return show % chain
        if op == "sum":
            if t in ("I", "F"):
                return show % (chain + ".sum()")
            return show % ("%s.map(%s).sum()" % (chain, f(lambda x, k, r: k)))
        if op == "product":
            return show % ("%s.map(%s).take(6).product()" % (chain, f(lambda x, k, r: "%s %% 5 + 1" % k)))
        if op == "length":
            return show % (chain + ".length()")
        if op == "reduce":
            acc = self.fresh("acc")
            return show % ("%s.reduce(0, %s)" % (chain, f(lambda x, k, r: "(%s * 7 + %s) %% 10007" % (acc, k), acc + ", ")))
        if op == "reduceList":
            seed = "val empty: Int32[] = []\n"
            body = "%s.reduce(empty, (acc, y) =>\n  push(acc, %s)\n  return acc\n)" % (chain, key("y", t))
            return seed + show % body
        if op == "for":
            fn = f(lambda x, k, r: "null")
            if "print" not in end["acts"]:
                end = dict(end, acts=end["acts"] + ["var"])
                fn = self.lambda_of(end, t, lambda x, k, r: "null", "", "end")
            return "%s.for(%s)" % (chain, fn)
        if op in ("find", "some", "every", "findIndex"):
            return show % ("%s.%s(%s)" % (chain, op, f(lambda x, k, r: "%s %% 7 == %d" % (k, r.randint(0, 6)))))
        if op in ("min", "max"):
            return show % ("%s.map(%s).%s()" % (chain, f(lambda x, k, r: k), op))
        if op == "join":
            return show % ('%s.map(%s).join(",")' % (chain, f(lambda x, k, r: '"v${%s}"' % k)))
        if op in ("groupBy", "countBy"):
            x = self.fresh("x")
            return show % ('%s.%s(%s => "g${%s %% 3}")' % (chain, op, x, key(x, t)))
        if op == "partition":
            return show % ("%s.partition(%s)" % (chain, f(lambda x, k, r: "%s %% 2 == 0" % k)))
        raise ValueError(op)

    def source(self):
        spec = self.spec
        rng = random.Random(spec["seed"])
        src, t = spec["source"], spec["elem"]
        data = list_literal(rng, t, 0 if rng.random() < 0.1 else 2, 6)
        typed = "val src: %s = %s" % (tname(lst(t)), data)
        if src == "literal":
            if t not in ("I", "F", "S"):
                self.decls.append(typed)
                return "src", t
            return (data if data != "[]" else "[%s]" % literal(rng, t)), t
        if src == "var":
            self.decls.append("var src: %s = %s" % (tname(lst(t)), data))
            spec["src_var"] = True
            return "src", t
        if src == "param":
            self.decls.append(typed)
            return "p", t
        if src == "field":
            self.decls.append('type H = { "xs": %s }' % tname(lst(t)))
            self.decls.append('val h: H = { "xs": %s }' % data)
            return 'h["xs"]', t
        if src == "range":
            lo = rng.randint(0, 3)
            return "range(%d, %d)" % (lo, lo + rng.randint(0, 6)), "I"
        if src in ("zip", "zipWith"):
            self.decls.append(typed)
            self.decls.append("val other: Int32[] = %s" % list_literal(rng, "I", 1, 5))
            if src == "zip":
                return rng.choice(["zip(src, other)", "src.zip(other.reverse())", "zip(src.reverse(), other)"]), ("P", t, "I")
            x = self.fresh("x")
            return "zipWith(src, other, (%s, q) => %s + q)" % (x, key(x, t)), "I"
        if src in ("reverse", "sortBy", "sliding", "chunk"):
            self.decls.append(typed)
            if src == "reverse":
                return "src.reverse()", t
            if src == "sortBy":
                return "src.sortBy(y => %s)" % key("y", t), t
            return "src.%s(%d)" % (src, rng.randint(1, 3)), lst(t)
        if src in ("entries", "values", "keys"):
            fields = ", ".join('"k%d": %s' % (i, literal(rng, t)) for i in range(rng.randint(1, 4)))
            self.decls.append("val m: { String: %s } = { %s }" % (tname(t), fields))
            if src == "entries":
                return "entries(m)", ("P", "S", t)
            if src == "values":
                return "values(m)", t
            return "keys(m)", "S"
        if src == "pushed":
            self.decls.append("var src: %s = []" % tname(lst(t)))
            for _ in range(rng.randint(0, 6)):
                self.decls.append("push(src, %s)" % literal(rng, t))
            spec["src_var"] = True
            return "src", t
        if src in ("anyval", "json"):
            self.decls.append("type L = %s" % tname(lst(t)))
            self.decls.append("val anyv: AnyVal = %s" % data)
            return "loaded", t
        raise ValueError(src)

    def render(self):
        spec = self.spec
        chain, t = self.source()
        body = []
        for step in spec["steps"]:
            got = self.step(step, chain, t)
            if got is None:
                continue
            chain, t = got
            if self.split:
                name = "v%d" % self.tags
                body.append("val %s = %s" % (name, chain))
                chain = name
        body.append(self.ending(spec["end"], chain, t))
        body = "\n".join(body)

        def indent(text, pad):
            return "\n".join(pad + line for line in text.split("\n") if line.strip())

        out = [PRELUDE, "var c = 0", "val log: Int32[] = []", "val gs: Int32[] = [1, 2, 3]"] + self.decls
        source = spec["source"]
        if source == "param":
            out.append("val run = (p: %s): Null =>\n%s\n  return null\n\nrun(src)" % (tname(lst(spec["elem"])), indent(body, "  ")))
        elif source == "anyval":
            out.append("match anyv\n  is L =>\n    val loaded: L = anyv\n%s\n  else => print(\"not a list\")" % indent(body, "    "))
        elif source == "json":
            out.append("val got = L.fromJson(anyv)\nmatch got\n  is Error => print(\"not loaded\")\n  else =>\n    val loaded: L = got\n%s" % indent(body, "    "))
        elif spec["wrap"]:
            out.append("val run = (): Null =>\n%s\n  return null\n\nrun()" % indent(body, "  "))
        else:
            out.append(body)
        out.append('print("c ${c} log ${log}")')
        if spec.get("src_var"):
            out.append('print("src ${src}")')
        return "\n".join(out) + "\n"


SOURCES = ["literal", "var", "param", "field", "range", "zip", "zipWith", "reverse", "sortBy", "sliding",
           "chunk", "entries", "values", "keys", "pushed", "anyval", "json"]
STEPS = ["map"] * 4 + ["filter"] * 4 + ["mapInt", "mapPair", "mapRec", "mapClosure", "flatMap", "takeWhile",
                                        "dropWhile", "reverse", "take", "drop", "slice", "sortBy", "sort",
                                        "append", "zip", "zip", "zipWith", "sliding", "chunk", "pairwise",
                                        "dedup", "unique", "scan"]
ENDS = ["keep", "keep", "sum", "sum", "product", "length", "reduce", "reduce", "reduceList", "for", "for",
        "find", "some", "every", "findIndex", "min", "max", "join", "groupBy", "countBy", "partition"]
ACTS = ["nested", "nested", "closure", "destructure", "early", "match", "var", "log", "item", "grow", "set",
        "print", "print", "fault"]


def make_spec(seed, index):
    rng = random.Random("%d:%d" % (seed, index))

    def callback(op):
        acts = []
        for _ in range(rng.choice([0, 1, 1, 2, 2, 3])):
            act = rng.choice(ACTS)
            if act in ("grow", "set", "fault") and rng.random() < 0.6:
                act = "nested"
            acts.append(act)
        return {"op": op, "seed": rng.randrange(1 << 30), "acts": sorted(set(acts))}

    quiet = rng.random() < 0.5
    steps = [callback(rng.choice(STEPS)) for _ in range(rng.choice([1, 1, 2, 2, 3, 4]))]
    end = callback(rng.choice(ENDS))
    if quiet:
        for part in steps + [end]:
            part["acts"] = [a for a in part["acts"] if a not in ("var", "log", "item", "grow", "set", "print")]
    return {"seed": rng.randrange(1 << 30), "source": rng.choice(SOURCES), "elem": rng.choice(SCALARS + [("P", "I", "S")]),
            "steps": steps, "end": end, "wrap": rng.random() < 0.3}


def render(spec, split=False):
    program = Program(copy.deepcopy(spec), split)
    text = program.render()
    return text, program


class Runner:
    def __init__(self, args):
        self.args = args
        self.builds = [("new", args.lin, {"LIN_RUNTIME_LIB": args.runtime} if args.runtime else {}),
                       ("noopt", args.lin, dict({"LIN_NO_OPT": "1"}, **({"LIN_RUNTIME_LIB": args.runtime} if args.runtime else {})))]
        if args.asan:
            self.builds = [("asan", args.lin, {"LIN_SANITIZE": "address"})]
        if args.ref:
            self.builds.append(("ref", args.ref, {}))

    def run_one(self, work, name, lin, extra, text):
        src = os.path.join(work, name + ".lin")
        out = os.path.join(work, name + ".bin")
        with open(src, "w") as f:
            f.write(text)
        env = dict(os.environ)
        env.pop("LIN_RUNTIME_LIB", None)
        env.update(extra)
        try:
            build = subprocess.run([lin, "build", src, "-o", out], env=env, capture_output=True, text=True,
                                   timeout=180, cwd=work, errors="replace")
        except subprocess.TimeoutExpired:
            return ("build-timeout", "")
        if build.returncode != 0:
            log = build.stdout + build.stderr
            if build.returncode < 0 or "panicked" in log or "LLVM" in log or "codegen" in log.lower():
                return ("build-crash", log[-600:])
            return ("rejected", log[:600])
        try:
            env["ASAN_OPTIONS"] = "detect_leaks=1"
            run = subprocess.run([out], env=env, capture_output=True, text=True, timeout=20, errors="replace")
        except subprocess.TimeoutExpired:
            return ("run-timeout", "")
        finally:
            os.remove(out)
        if "AddressSanitizer" in run.stderr or "LeakSanitizer" in run.stderr:
            return ("asan", run.stderr[:1500])
        if run.returncode < 0:
            return ("signal %d" % -run.returncode, run.stdout)
        return ("exit %d" % run.returncode, run.stdout)

    def check(self, spec, tag):
        """Returns (kind, detail) where kind is "ok", "rejected", "skip" or a failure."""
        fused, program = render(spec)
        split, _ = render(spec, split=True)
        work = os.path.join(self.args.out, "work", tag)
        os.makedirs(work, exist_ok=True)
        try:
            results = {}
            for name, lin, extra in self.builds:
                results[name] = self.run_one(work, name, lin, extra, fused)
            main = "asan" if self.args.asan else "new"
            results["split"] = self.run_one(work, "split", self.builds[0][1], self.builds[0][2], split)
        finally:
            shutil.rmtree(work, ignore_errors=True)
        for name in (main, "noopt", "split"):
            if name in results:
                status, detail = results[name]
                if status.startswith("signal") or status in ("build-crash", "asan", "run-timeout", "build-timeout"):
                    return "%s:%s" % (status, name), detail
        statuses = {name: results[name][0] for name in results}
        if statuses[main] == "rejected" and statuses["split"] == "rejected":
            return "rejected", results[main][1]
        for name in ("noopt", "split"):
            if name in results and results[name] != results[main]:
                if "rejected" in (statuses[name], statuses[main]):
                    return "one-rejected:" + name, results[main if statuses[main] == "rejected" else name][1]
                return "differs:" + name, "--- %s %s\n%s--- %s %s\n%s" % (
                    main, statuses[main], results[main][1], name, statuses[name], results[name][1])
        ref = results.get("ref")
        if ref and ref[0].startswith("exit") and ref != results[main]:
            # Step order (#1138) and writes through unions changed on purpose since the reference.
            if program.effectful <= 1 and not (program.writes_items and spec["elem"] in ("U", "O")):
                return "differs:ref", "--- %s %s\n%s--- ref %s\n%s" % (main, statuses[main], results[main][1], ref[0], ref[1])
        return "ok", ""

    def shrink(self, spec, kind):
        def smaller(s):
            for i in range(len(s["steps"])):
                t = copy.deepcopy(s)
                del t["steps"][i]
                yield t
            for i, part in enumerate(s["steps"] + [s["end"]]):
                for act in part["acts"]:
                    t = copy.deepcopy(s)
                    (t["steps"] + [t["end"]])[i]["acts"].remove(act)
                    yield t
            for field, value in (("source", "literal"), ("elem", "I"), ("wrap", False)):
                if s[field] != value:
                    yield dict(copy.deepcopy(s), **{field: value})
            if s["end"]["op"] != "keep":
                t = copy.deepcopy(s)
                t["end"] = {"op": "keep", "seed": 1, "acts": []}
                yield t

        tries = 0
        changed = True
        while changed and tries < 80:
            changed = False
            for candidate in smaller(spec):
                tries += 1
                try:
                    got = self.check(candidate, "shrink-%d" % os.getpid())[0]
                except (ValueError, KeyError, IndexError, TypeError):
                    continue
                if got == kind:
                    spec, changed = candidate, True
                    break
        return spec


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--lin", required=True, help="compiler under test")
    parser.add_argument("--runtime", help="liblin_runtime.a for the compiler under test")
    parser.add_argument("--ref", help="a released compiler to compare against")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--start", type=int, default=0, help="index of the first program")
    parser.add_argument("--count", type=int, default=100)
    parser.add_argument("--jobs", type=int, default=8)
    parser.add_argument("--asan", action="store_true", help="build the programs with AddressSanitizer")
    parser.add_argument("--shrink", type=int, default=3, help="failures of each kind to shrink")
    parser.add_argument("--out", required=True, help="directory for work files and failing programs")
    args = parser.parse_args()
    args.lin = os.path.abspath(args.lin)
    args.runtime = args.runtime and os.path.abspath(args.runtime)
    args.ref = args.ref and os.path.abspath(args.ref)
    args.out = os.path.abspath(args.out)
    os.makedirs(args.out, exist_ok=True)
    runner = Runner(args)

    def one(index):
        spec = make_spec(args.seed, index)
        try:
            kind, detail = runner.check(spec, str(index))
        except Exception as error:
            kind, detail = "generator-error", repr(error)
        return index, spec, kind, detail

    counts, shrunk = {}, {}
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        failures = []
        for index, spec, kind, detail in pool.map(one, range(args.start, args.start + args.count)):
            counts[kind] = counts.get(kind, 0) + 1
            if kind == "rejected":
                with open(os.path.join(args.out, "rejected-%d.txt" % (index % 20)), "w") as f:
                    f.write((render(spec)[0] or "") + "\n" + detail)
            elif kind not in ("ok",):
                with open(os.path.join(args.out, "%d.lin" % index), "w") as f:
                    f.write(render(spec)[0] or "")
                with open(os.path.join(args.out, "%d.txt" % index), "w") as f:
                    f.write(kind + "\n" + detail)
                print("FAIL %d %s" % (index, kind), flush=True)
                failures.append((index, spec, kind))
    for index, spec, kind in failures:
        if shrunk.get(kind, 0) >= args.shrink or kind == "generator-error":
            continue
        shrunk[kind] = shrunk.get(kind, 0) + 1
        small = runner.shrink(spec, kind)
        with open(os.path.join(args.out, "%d.small.lin" % index), "w") as f:
            text = render(small)[0]
            f.write(text[len(PRELUDE):])
        print("SHRUNK %d %s" % (index, kind), flush=True)
    print(" ".join("%s=%d" % item for item in sorted(counts.items())))
    return 1 if any(k not in ("ok", "rejected") for k in counts) else 0


if __name__ == "__main__":
    sys.exit(main())
