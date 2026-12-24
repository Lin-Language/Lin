#!/usr/bin/env python3
"""Fuzzer for shared records, unions and AnyVal, with a Python model of each program as the oracle.

A program is a list of operations. Each operation gives its Lin source and performs the same thing on
Python objects, which share by reference as Lin records, lists and maps do. Three families:

  share   values held while lists, maps, tuples and fields that reach them are written
  union   containers inside unions of recursive types, narrowed then written; `is` and `has`
  anyval  right and wrong shapes given to generics, conversions, orderings and library functions;
          the answer must be right, or a fault that names AnyVal
  shape   recursive unions whose members differ in size, printed, compared, decoded, walked
  writes  values passed through holders and written through the names that come out; every holder
          shares, except where the specification documents a copy
  effects chains of list steps whose callbacks, given in every form, print, count and write lists

    scripts/fuzz_values.py --lin target/release/lin --runtime target/release/liblin_runtime.a \\
        --seed 1 --count 500 --out /tmp/fuzz
"""

import argparse
import concurrent.futures
import copy
import json
import os
import random
import re
import resource
import shutil
import subprocess
import sys

IMPORTS = """import { print } from "std/io"
import { toString, join, repeat } from "std/string"
import { range, map, filter, reduce, for, find, some, every, take } from "std/iter"
import { push, set, sort, sortBy, reverse, length, slice, sum, at, append, prepend } from "std/array"
import { omit, pick, keys } from "std/object"
import { toInt32, parseInt32 } from "std/number"
"""


def show(v, top=True):
    if v is None:
        return "null"
    if v is True or v is False:
        return "true" if v else "false"
    if isinstance(v, str):
        return v if top else '"%s"' % v
    if isinstance(v, dict):
        return "{%s}" % ", ".join('"%s": %s' % (k, show(x, False)) for k, x in v.items())
    if isinstance(v, list):
        return "[%s]" % ", ".join(show(x, False) for x in v)
    return str(v)


def lin(v):
    """The literal for a Python value."""
    if isinstance(v, dict):
        return "{ %s }" % ", ".join('"%s": %s' % (k, lin(x)) for k, x in v.items()) if v else "{}"
    if isinstance(v, list):
        return "[%s]" % ", ".join(lin(x) for x in v)
    return show(v, False)


# ---------------------------------------------------------------- share

ELEMS = {
    "R": {
        "decls": 'type E = { "id": Int32, "tag": String }\n'
                 'val idOf = (v: E): Int32 => v["id"]\n'
                 'val setId = (v: E, k: Int32): Null => v["id"] = k\n',
        "new": lambda k: {"id": k, "tag": "t%d" % (k % 3)},
        "id": lambda v: v["id"],
        "field": '%s["id"]',
        "setId": lambda v, k: v.__setitem__("id", k),
    },
    "G": {
        "decls": 'type In = { "id": Int32 }\ntype E = { "n": Int32, "in": In }\n'
                 'val idOf = (v: E): Int32 => v["in"]["id"]\n'
                 'val setId = (v: E, k: Int32): Null => v["in"]["id"] = k\n',
        "new": lambda k: {"n": k % 5, "in": {"id": k}},
        "id": lambda v: v["in"]["id"],
        "field": '%s["in"]["id"]',
        "setId": lambda v, k: v["in"].__setitem__("id", k),
    },
    "U": {
        "decls": 'type C = { "kind": "c", "r": Int32 }\ntype Q = { "kind": "q", "w": Int32 }\ntype E = C | Q\n'
                 'val idOf = (v: E): Int32 =>\n  return match v\n    is C => v["r"]\n    is Q => v["w"]\n'
                 'val setId = (v: E, k: Int32): Null =>\n  match v\n    is C => v["r"] = k\n    is Q => v["w"] = k\n',
        "new": lambda k: {"kind": "c", "r": k} if k % 2 else {"kind": "q", "w": k},
        "id": lambda v: v["r" if "r" in v else "w"],
        "field": "idOf(%s)",
        "setId": lambda v, k: v.__setitem__("r" if "r" in v else "w", k),
    },
}

SHARE_PRELUDE = """type H = { "r": E, "list": E[] }
val wrap = <T>(v: T): { "v": T } => { "v": v }
val put = (l: E[], i: Int32, v: E): Null => l[i] = v
val orElse = (v: E | Int32, d: E): E =>
  if v is Int32 then return d
  return v
"""


class Share:
    """State: named holders in `env`, and the places (lists, records) that hold elements."""

    def __init__(self, elem):
        self.elem = ELEMS[elem]

    def header(self):
        return IMPORTS + self.elem["decls"] + SHARE_PRELUDE

    def initial(self, rng):
        new = self.elem["new"]
        items = [new(rng.randint(1, 90)) for _ in range(6)]
        lines = [
            "val xs: E[] = %s" % lin(items[:3]),
            "val ys: E[] = xs",
            'val m: { String: E } = { "a": %s }' % lin(items[3]),
            'val h: H = { "r": %s, "list": xs }' % lin(items[4]),
            "val g: E[][] = [xs]",
            "val t: [E, Int32] = [%s, 1]" % lin(items[5]),
        ]
        xs = list(items[:3])
        env = {"xs": xs, "ys": xs, "m": {"a": items[3]}, "h": {"r": items[4], "list": xs}, "g": [xs], "t": [items[5], 1]}
        return lines, env


class Op:
    """`code` is Lin source; `run(env, out)` does the same on the model."""

    def __init__(self, code, run):
        self.code, self.run = code, run


def share_ops(model, rng, count):
    elem = model.elem
    new, ident, set_id = elem["new"], elem["id"], elem["setId"]
    # Places are (lin expression, getter(env)); lists also accept slot writes.
    lists = [("xs", lambda e: e["xs"]), ("ys", lambda e: e["ys"]), ('h["list"]', lambda e: e["h"]["list"]),
             ("g[0]", lambda e: e["g"][0])]
    records = [('h["r"]', lambda e: e["h"]["r"]), ('(m["a"] ?? xs[0])', lambda e: e["m"].get("a", e["xs"][0])),
               ("t[0]", lambda e: e["t"][0])]
    held = []
    names = [0]

    def fresh(prefix):
        names[0] += 1
        return "%s%d" % (prefix, names[0])

    def any_record():
        choice = rng.randint(0, 2)
        if choice == 0 and held:
            name = rng.choice(held)
            return name, lambda e, n=name: e[n]
        if choice == 1:
            return rng.choice(records)
        text, get = rng.choice(lists)
        i = rng.randint(0, 2)
        return "%s[%d]" % (text, i), lambda e: get(e)[i]

    def bind():
        name = fresh("p")
        kind = rng.randint(0, 6)
        text, get = any_record()
        if kind == 0:
            code = "val %s: E = wrap(%s)[\"v\"]" % (name, text)
        elif kind == 1:
            code = "val %s: E = orElse(%s, xs[0])" % (name, text)
        elif kind == 2:
            ltext, lget = rng.choice(lists)
            code, get = "val %s: E = %s.find(q => true) ?? xs[0]" % (name, ltext), lambda e: lget(e)[0]
        elif kind == 3:
            ltext, lget = rng.choice(lists)
            i = rng.randint(0, 2)
            code, get = "val %s: E = %s.at(%d) ?? xs[0]" % (name, ltext, i), lambda e: lget(e)[i]
        else:
            code = "val %s: E = %s" % (name, text)
        held.append(name)
        return Op(code, lambda e, o, n=name, g=get: e.__setitem__(n, g(e)))

    def view():
        """A list slot bound and then used by field alone, across a write to the slot."""
        text, get = rng.choice(lists)
        i = rng.randint(0, 2)
        value = new(rng.randint(100, 199))
        name = fresh("q")
        write = rng.choice(["set(%s, %d, %s)" % (text, i, lin(value)), "%s[%d] = %s" % (text, i, lin(value)),
                            "put(%s, %d, %s)" % (text, i, lin(value))])
        annotation = rng.choice(["", ": E"])
        code = "val %s%s = %s[%d]\n%s\nprint(toString(%s))" % (
            name, annotation, text, i, write, elem["field"] % name)

        def run(e, o):
            item = get(e)[i]
            get(e)[i] = copy.deepcopy(value)
            o.append(str(ident(item)))
        return Op(code, run)

    def container():
        """A new holder of an existing record; its slot becomes a place."""
        text, get = any_record()
        name = fresh("n")
        kind = rng.randint(0, 9)
        value = new(rng.randint(1, 90))
        if kind == 0:
            code, make = 'val %s: H = { "r": %s, "list": [%s] }' % (name, text, text), lambda e: {"r": get(e), "list": [get(e)]}
        elif kind == 1:
            code = 'val %s: H = { ...h, "r": %s }' % (name, text)
            make = lambda e: {"r": get(e), "list": e["h"]["list"]}
        elif kind == 2:
            code = 'val %s: { "r": E, "list": E[] } = { "r": %s, ...{ "list": xs } }' % (name, text)
            make = lambda e: {"r": get(e), "list": e["xs"]}
        elif kind == 3:
            code, make = 'val %s: { "r": E | Null } = { "r": %s }' % (name, text), lambda e: {"r": get(e)}
            records.append(("(%s[\"r\"] ?? xs[0])" % name, lambda e, n=name: e[n]["r"]))
            return Op(code, lambda e, o: e.__setitem__(name, make(e)))
        elif kind == 4:
            code, make = 'val %s: { "r": E | Int32 } = { "r": %s }' % (name, text), lambda e: {"r": get(e)}
            records.append(("orElse(%s[\"r\"], xs[0])" % name, lambda e, n=name: e[n]["r"]))
            return Op(code, lambda e, o: e.__setitem__(name, make(e)))
        elif kind == 5:
            code, make = 'val %s = wrap(%s)' % (name, text), lambda e: {"v": get(e)}
            records.append(('%s["v"]' % name, lambda e, n=name: e[n]["v"]))
            return Op(code, lambda e, o: e.__setitem__(name, make(e)))
        elif kind == 6:
            code, make = "val %s: E[] = [%s, %s]" % (name, text, lin(value)), lambda e: [get(e), copy.deepcopy(value)]
            lists.append((name, lambda e, n=name: e[n]))
            return Op(code, lambda e, o: e.__setitem__(name, make(e)))
        elif kind == 7:
            code, make = 'val %s: { String: E } = { "a": %s }' % (name, text), lambda e: {"a": get(e)}
            records.append(("(%s[\"a\"] ?? xs[0])" % name, lambda e, n=name: e[n]["a"]))
            return Op(code, lambda e, o: e.__setitem__(name, make(e)))
        elif kind == 8:
            code = 'm["a"] = %s' % text
            return Op(code, lambda e, o: e["m"].__setitem__("a", get(e)))
        else:
            code, make = "val %s: [E, Int32] = [%s, 2]" % (name, text), lambda e: [get(e), 2]
            records.append(("%s[0]" % name, lambda e, n=name: e[n][0]))
            return Op(code, lambda e, o: e.__setitem__(name, make(e)))
        records.append(('%s["r"]' % name, lambda e, n=name: e[n]["r"]))
        lists.append(('%s["list"]' % name, lambda e, n=name: e[n]["list"]))
        return Op(code, lambda e, o: e.__setitem__(name, make(e)))

    def write_slot():
        text, get = rng.choice(lists)
        i = rng.randint(0, 2)
        value = new(rng.randint(100, 199))
        v = lin(value)
        name = fresh("w")
        code = rng.choice([
            "%s[%d] = %s" % (text, i, v),
            "set(%s, %d, %s)" % (text, i, v),
            "put(%s, %d, %s)" % (text, i, v),
            "val %s = (): Null => %s[%d] = %s\n%s()" % (name, text, i, v, name),
        ])

        def run(e, o):
            get(e)[i] = copy.deepcopy(value)
        return Op(code, run)

    def grow():
        text, get = rng.choice(lists)
        value = new(rng.randint(100, 199))
        return Op("if length(%s) < 9 then push(%s, %s)" % (text, text, lin(value)),
                  lambda e, o: get(e).append(copy.deepcopy(value)) if len(get(e)) < 9 else None)

    def sorted_copy():
        text, get = rng.choice(lists)
        name = fresh("s")
        code = rng.choice([
            "val %s: E[] = %s.sortBy(q => idOf(q))" % (name, text),
            "val %s: E[] = %s.sort((l, r) => idOf(l) - idOf(r))" % (name, text),
            "val %s: E[] = %s.reverse()" % (name, text),
            "val %s: E[] = %s.slice(0)" % (name, text),
        ])

        def run(e, o):
            items = list(get(e))
            if "sort" in code:
                items.sort(key=ident)
            elif "reverse" in code:
                items.reverse()
            e[name] = items
        lists.append((name, lambda e: e[name]))
        return Op(code, run)

    def write_field():
        text, get = any_record()
        k = rng.randint(200, 299)
        name = fresh("w")
        code = rng.choice([
            "setId(%s, %d)" % (text, k),
            "val %s = (): Null => setId(%s, %d)\n%s()" % (name, text, k, name),
            "val %s: E = %s\nsetId(%s, %d)" % (name, text, name, k),
        ])
        return Op(code, lambda e, o: set_id(get(e), k))

    def read():
        text, get = any_record()
        return Op("print(toString(%s))" % text, lambda e, o: o.append(show(get(e))))

    def loop():
        """A callback that writes the list, then reads the item it was given."""
        text, get = rng.choice(lists)
        i = rng.randint(0, 2)
        value = new(rng.randint(100, 199))
        v = lin(value)
        write = "set(%s, %d, %s)" % (text, i, v)
        q = fresh("q")
        form = rng.randint(0, 5)
        if form == 0:
            code = "%s.for(%s =>\n  %s\n  print(toString(%s))\n)" % (text, q, write, q)
        elif form == 1:
            code = "print(toString(%s.some(%s =>\n  %s\n  print(toString(%s))\n  return false\n)))" % (text, q, write, q)
        elif form == 2:
            code = "print(toString(%s.map(%s =>\n  %s\n  return idOf(%s)\n)))" % (text, q, write, q)
        elif form == 3:
            code = "print(toString(%s.reduce(0, (acc, %s) =>\n  %s\n  return acc + idOf(%s)\n)))" % (text, q, write, q)
        elif form == 4:
            code = "range(0, length(%s)).for(j%s =>\n  val %s = %s[j%s]\n  %s\n  print(toString(%s))\n)" % (
                text, q, q, text, q, write, q)
        else:
            code = "print(toString(%s.every(%s =>\n  %s\n  print(toString(%s))\n  return true\n)))" % (text, q, write, q)

        def run(e, o):
            items, seen = get(e), []
            for j in range(len(items)):
                item = items[j]
                items[i] = copy.deepcopy(value)
                seen.append(ident(item))
                if form in (0, 1, 4, 5):
                    o.append(show(item))
            if form == 1:
                o.append("false")
            elif form == 2:
                o.append(show(seen))
            elif form == 3:
                o.append(str(sum(seen)))
            elif form == 5:
                o.append("true")
        return Op(code, run)

    makers = [bind] * 4 + [container] * 3 + [write_slot] * 3 + [write_field] * 3 + [read] * 2 + [loop, grow, sorted_copy, view, view]
    ops = [bind(), bind()] + [rng.choice(makers)() for _ in range(count)]

    def dump(e, o):
        for name in ("xs", "m", "h", "t"):
            o.append(show(e[name]))
        for name in held:
            if name in e:
                o.append(show(e[name]))
        for name in e:
            if name[0] in "ns":
                o.append(show(e[name]))

    return ops, dump


# ---------------------------------------------------------------- share: literals narrower than their slot

# declared type -> (literals that are narrower than it, values written later); REC stands for the recursive type
NARROW_FIELDS = {
    "Int32": ([1], [7, 9]),
    "Int64": ([1], [7, 9]),
    "1 | 2": ([1], [2]),
    '"x" | "y"': (["x"], ["y"]),
    "Boolean": ([True], [False]),
    "String | Null": (["v", None], ["w", None]),
    "String | Int32": (["v", 1], ["w", 3]),
    "Int32 | Null": ([1, None], [5, None]),
    "REC[] | Int32": ([1, []], [5, []]),
    "REC[] | Boolean": ([False, []], [True, []]),
    "REC[] | Null": ([None, []], [None, []]),
    "REC[] | String": (["v", []], ["w", []]),
    "REC[]": ([[]], [[]]),
    "REC | Null": ([None], [None]),
    '{ "z": Int32 | REC[] }': ([{"z": 1}], [{"z": 2}, {"z": []}]),
    '{ "z": 1 | 2, "q": Int32 | Null }': ([{"z": 1, "q": None}], [{"z": 2, "q": 4}]),
}


def narrow_case(rng):
    """A literal whose fields are narrower than the declared ones, read through some name and written."""
    rec = rng.choice(["tagged", "tagged", "self", "none"])
    ty = {"tagged": "E", "self": "D", "none": "String"}[rec]
    names = ["f%d" % i for i in range(rng.randint(1, 3))]
    kinds = [rng.choice(sorted(NARROW_FIELDS)) for _ in names]
    lits = [copy.deepcopy(rng.choice(NARROW_FIELDS[k][0])) for k in kinds]
    decls = ["type D = { %s }" % ", ".join('"%s": %s' % (n, k.replace("REC", ty)) for n, k in zip(names, kinds))]
    decls += ['type One = { "t": "one", "d": D }', 'type Two = { "t": "two", "v": Int32 }']
    if rec == "tagged":
        decls.append("type E = One | Two")
    top = "E" if rec == "tagged" else "One"
    record = dict(zip(names, lits))
    value = {"t": "one", "d": record}
    literal = lin(value)

    # where the literal sits when it is built
    built = rng.choice(["val", "val", "argument", "element", "field", "returned"])
    build = {"val": ["val a: %s = %s" % (top, literal)],
             "argument": ["val same = (v: %s): %s => v" % (top, top), "val a = same(%s)" % literal],
             "element": ["val box: %s[] = [%s]" % (top, literal), "val a = box[0]"],
             "field": ['val box: { "w": %s } = { "w": %s }' % (top, literal), 'val a = box["w"]'],
             "mapvalue": ['val box: { String: %s } = { "k": %s }' % (top, literal), 'val a = box["k"] ?? %s' % lin({"t": "one", "d": record})],
             "returned": ["val make = (): %s => %s" % (top, literal), "val a = make()"]}[built]

    index = rng.randrange(len(names))
    name, kind = names[index], kinds[index]
    new = copy.deepcopy(rng.choice(NARROW_FIELDS[kind][1]))
    path, stored = '["%s"]' % name, new
    if kind.startswith("{"):
        path, stored = '["%s"]["z"]' % name, new["z"]
        record[name]["z"] = stored
    else:
        record[name] = new
    write = "d%s = %s" % (path, lin(stored))

    read = rng.choice(["local", "argument", "direct", "element", "mapvalue", "closure", "generic", "match"])
    how = rng.choice(["inline", "function", "closure"])
    funcs = []
    if how == "function":
        funcs += ["val wd = (d: D): Null =>", "  %s" % write, "  return null"]
        do = ["wd(d)"]
    elif how == "closure":
        do = ["val g = (): Null =>", "  %s" % write, "  return null", "g()"]
    else:
        do = [write]
    narrowed = rec == "tagged"

    def under(body, var="s"):
        if not narrowed:
            return body
        return ["if %s is One then" % var] + ["  " + l for l in body]

    if read == "local":
        body = under(['val d = s["d"]'] + do)
    elif read == "argument":
        funcs += ["val use = (d: D): Null =>"] + ["  " + l for l in do] + ["  return null"]
        body = under(['use(s["d"])'])
    elif read == "direct" and how == "inline":
        body = under(['s["d"]%s = %s' % (path, lin(stored))])
    elif read == "element":
        body = under(['val xs: D[] = [s["d"]]', "val d = xs[0]"] + do)
    elif read == "mapvalue":
        body = under(['val mm: { String: D } = { "k": s["d"] }', 'val got = mm["k"]', "if got != null then",
                      "  val d = got"] + ["  " + l for l in do])
    elif read == "closure":
        body = under(['val h = (): D => s["d"]', "val d = h()"] + do)
    elif read == "generic":
        funcs += ["val same2 = <T>(v: T): T => v"]
        body = ["val s2 = same2(s)"] + under(['val d = s2["d"]'] + do, "s2")
    elif read == "match" and narrowed:
        body = ["match s", "  is One =>", '    val d = s["d"]'] + ["    " + l for l in do] + ["  is Two =>", '    print("two")']
    else:
        body = under(['val d = s["d"]'] + do)
    lines = decls + funcs + ["val write = (s: %s): Null =>" % top] + ["  " + l for l in body] + ["  return null"]
    lines += ["val once = (): Null =>"] + ["  " + l for l in build] + ["  write(a)", "  print(a)", "  return null"]
    lines += ["once()", "once()"]
    out = show(value)
    return {"code": 'import { print } from "std/io"\n' + "\n".join(lines) + "\n", "expect": [([out, out], False)]}


def share_case(rng):
    model = Share(rng.choice("RRGU"))
    lines, env = model.initial(rng)
    ops, dump = share_ops(model, rng, rng.randint(2, 9))
    return {"header": model.header(), "setup": lines, "env": env, "ops": ops, "dump": dump,
            "wrap": rng.choice(["", "block", "params"])}


# ---------------------------------------------------------------- union

UNION_PRELUDE = """type Leaf = { "t": "leaf", "v": Int32 }
type Rc = { "n": Int32, "tags": Int32[] }
type All = { "t": "all", "c": T[] | Null, "m": { String: Int32 } | Null, "r": { "in": T[] | Null }, "u": Int32[] | String, "rec": Rc | Null, "w": { String: T } | Int32 }
type Nam = { "t": "nam", "s": String }
type T = Leaf | All | Nam
type Rec = { "kind": String, "n": Int32 }
type Ints = Int32[]
"""


def make_node(rng, depth):
    kind = rng.choice(["leaf", "all", "all", "nam"]) if depth else "leaf"
    if kind == "leaf":
        return {"t": "leaf", "v": rng.randint(0, 9)}
    if kind == "nam":
        return {"t": "nam", "s": "s%d" % rng.randint(0, 9)}
    return full_node(rng, depth)


def full_node(rng, depth):
    def kids():
        return [make_node(rng, depth - 1) for _ in range(rng.randint(1, 2))]
    return {
        "t": "all",
        "c": rng.choice([None, kids(), kids(), kids()]),
        "m": rng.choice([None, {}, {"k": 1}]),
        "r": {"in": rng.choice([None, [], kids()])},
        "u": rng.choice(["str", [1], [2, 3]]),
        "rec": rng.choice([None, {"n": 1, "tags": []}, {"n": 2, "tags": [4]}]),
        "w": rng.choice([0, {}, {"z": {"t": "leaf", "v": 1}}]),
    }


def union_ops(rng, count):
    names = [0]

    def fresh(prefix):
        names[0] += 1
        return "%s%d" % (prefix, names[0])

    def narrowed(body, path):
        """Run `body` inside a narrowing of the node at `path` (a child chain from `root`) to `All`."""
        name = fresh("s")
        how = rng.randint(0, 4)
        open_lines, expr = [], "root"
        for step in path:
            child = fresh("k")
            open_lines.append((child, expr, step))
            expr = child

        def block(lines, indent):
            return "\n".join(indent + part for line in lines for part in line.split("\n"))

        inner = body(name)
        test = {
            0: ["if %s is All then" % name] + [block(inner, "  ")],
            1: ['if %s["t"] == "all" then' % name] + [block(inner, "  ")],
            2: ["match %s" % name, "  is All =>", block(inner, "    "), "  else => null"],
            3: ['match %s' % name, '  has { "t": "all" } =>', block(inner, "    "), "  else => null"],
            4: ['match %s' % name, '  is { "t": "all" } =>', block(inner, "    "), "  else => null"],
        }[how]
        code = ["val %s: T = %s" % (name, expr)] + test
        fn = fresh("f")
        for child, parent, step in reversed(open_lines):
            c = fresh("c")
            code = ["if %s is All then" % parent,
                    block(['val %s = %s["c"]' % (c, parent),
                           "if %s != null then" % c,
                           block(["if length(%s) > %d then" % (c, step),
                                  block(["val %s: T = %s[%d]" % (child, c, step)] + code, "  ")], "  ")], "  ")]
        return "val %s = (): Null =>\n%s\n  return null\n%s()" % (fn, block(code, "  "), fn)

    def walk(root, path):
        node = root
        for step in path:
            if node["t"] != "all" or node["c"] is None or len(node["c"]) <= step:
                return None
            node = node["c"][step]
        return node if node["t"] == "all" else None

    def write():
        path = [rng.randint(0, 1) for _ in range(rng.choice([0, 0, 1, 1, 2]))]
        leaf = {"t": "leaf", "v": rng.randint(10, 99)}
        kind = rng.randint(0, 9)
        value = rng.randint(10, 99)
        v = fresh("x")

        def body(s):
            field = lambda f, lines: ['val %s = %s["%s"]' % (v, s, f), "if %s != null then" % v] + ["  " + l for l in lines]
            return {
                0: field("c", ["push(%s, %s)" % (v, lin(leaf))]),
                1: field("c", ["if length(%s) > 0 then %s[0] = %s" % (v, v, lin(leaf))]),
                2: field("c", ['%s["c"] = %s.append(%s)' % (s, v, lin(leaf))]),
                3: field("m", ['%s["k%d"] = %d' % (v, value, value)]),
                4: ['val %s = %s["r"]["in"]' % (v, s), "if %s != null then" % v, "  push(%s, %s)" % (v, lin(leaf))],
                5: ['val %s = %s["u"]' % (v, s), "match %s" % v, "  is String => null", "  is Null => null", "  else => push(%s, %d)" % (v, value)],
                6: field("rec", ['%s["n"] = %d' % (v, value), 'push(%s["tags"], %d)' % (v, value)]),
                7: ['val %s = %s["w"]' % (v, s), "match %s" % v, "  is Int32 => null", "  is Null => null", '  else => %s["y"] = %s' % (v, lin(leaf))],
                8: ['%s["r"]["in"] = [%s]' % (s, lin(leaf))],
                9: ['val %s = %s["u"]' % (v, s), "if %s is Ints then" % v, "  %s[0] = %d" % (v, value)],
            }[kind]

        def run(e, o):
            node = walk(e["root"], path)
            if node is None:
                return
            new = copy.deepcopy(leaf)
            if kind == 0 and node["c"] is not None:
                node["c"].append(new)
            elif kind == 1 and node["c"]:
                node["c"][0] = new
            elif kind == 2 and node["c"] is not None:
                node["c"] = node["c"] + [new]
            elif kind == 3 and node["m"] is not None:
                node["m"]["k%d" % value] = value
            elif kind == 4 and node["r"]["in"] is not None:
                node["r"]["in"].append(new)
            elif kind == 5 and not isinstance(node["u"], str):
                node["u"].append(value)
            elif kind == 6 and node["rec"] is not None:
                node["rec"]["n"] = value
                node["rec"]["tags"].append(value)
            elif kind == 7 and not isinstance(node["w"], int):
                node["w"]["y"] = new
            elif kind == 8:
                node["r"]["in"] = [new]
            elif kind == 9 and not isinstance(node["u"], str) and node["u"]:
                node["u"][0] = value

        op = Op(narrowed(body, path), run)
        return op

    def test():
        """`is`/`has` against a literal, type or object pattern, as an expression or a match arm."""
        value = rng.choice([1, 2, "rect", "circle", True, False, None, {"kind": "rect", "n": 1},
                            {"kind": "circle", "n": 2}, {"kind": "rect"}, {"n": 1}, {"kind": 5, "n": "x"}, [1, 2], ["a"], []])

        def integer(x):
            return isinstance(x, int) and not isinstance(x, bool)

        def literal(x, want):
            return type(x) is type(want) and x == want

        def shape(x, want):
            return isinstance(x, dict) and all(k in x and literal(x[k], w) for k, w in want.items())

        def record(x):
            return isinstance(x, dict) and "kind" in x and "n" in x

        def exact(x):
            return record(x) and isinstance(x["kind"], str) and integer(x["n"])

        ints = lambda x: isinstance(x, list) and all(integer(i) for i in x)
        common = [("1", lambda x: literal(x, 1)), ('"rect"', lambda x: literal(x, "rect")),
                  ("true", lambda x: literal(x, True)), ("null", lambda x: x is None),
                  ("Int32", integer), ("String", lambda x: isinstance(x, str)), ("Null", lambda x: x is None),
                  ('{ "kind": "rect" }', lambda x: shape(x, {"kind": "rect"})),
                  ('{ "n": 1 }', lambda x: shape(x, {"n": 1})),
                  ('{ "kind": "circle", "n": 2 }', lambda x: shape(x, {"kind": "circle", "n": 2}))]
        keyword = rng.choice(["is", "has", "has"])
        pattern, holds = rng.choice(common + [("Rec", exact if keyword == "is" else record), ("Ints", ints)])
        want = holds(value)
        name, fn = fresh("v"), fresh("f")
        form = rng.randint(0, 2)
        head = "val %s = (%s: AnyVal): String =>\n" % (fn, name)
        if form == 0:
            code = head + '  return "${%s %s %s}"\n' % (name, keyword, pattern)
            expected = "true" if want else "false"
        elif form == 1:
            code = head + '  if %s %s %s then return "yes"\n  return "no"\n' % (name, keyword, pattern)
            expected = "yes" if want else "no"
        else:
            code = head + '  return match %s\n    %s %s => "yes"\n    else => "no"\n' % (name, keyword, pattern)
            expected = "yes" if want else "no"
        code += "print(%s(%s))" % (fn, lin(value))
        return Op(code, lambda e, o: o.append(expected))

    def read():
        return Op("print(toString(root))", lambda e, o: o.append(show(e["root"])))

    makers = [write] * 6 + [test] * 2 + [read]
    return [rng.choice(makers)() for _ in range(count)]


def union_case(rng):
    root = full_node(rng, 3)
    ops = union_ops(rng, rng.randint(1, 6))
    return {"header": IMPORTS + UNION_PRELUDE, "setup": ["val root: T = %s" % lin(root)], "env": {"root": root},
            "ops": ops, "dump": lambda e, o: o.append(show(e["root"])), "wrap": False}


# ---------------------------------------------------------------- anyval

ANY_PRELUDE = """type R = { "x": Int32, "k": String }
type M = { String: R }
type L = R[]
type Ints = Int32[]
type Tu = [Int32, String]
type Rn = R | Null
type Ri = R | Int32
"""


def integer(v):
    return isinstance(v, int) and not isinstance(v, bool)


def conforms(v, t):
    if t == "R":
        return isinstance(v, dict) and integer(v.get("x")) and isinstance(v.get("k"), str)
    if t == "Int32":
        return integer(v)
    if t == "String":
        return isinstance(v, str)
    if t == "R[]" or t == "L":
        return isinstance(v, list) and all(conforms(i, "R") for i in v)
    if t == "Int32[]" or t == "Ints":
        return isinstance(v, list) and all(integer(i) for i in v)
    if t == "M":
        return isinstance(v, dict) and all(conforms(i, "R") for i in v.values())
    if t == "Tu":
        return isinstance(v, list) and len(v) == 2 and integer(v[0]) and isinstance(v[1], str)
    if t == "Rn":
        return v is None or conforms(v, "R")
    if t == "Ri":
        return integer(v) or conforms(v, "R")
    raise ValueError(t)


def any_value(rng):
    record = {"x": rng.randint(0, 9), "k": "a"}
    return rng.choice([
        record, {"x": 1, "k": "b", "z": True}, {"zz": 1}, {"x": "one", "k": "a"}, {"x": 1, "k": None}, {"x": 1},
        [record], [record, {"zz": 1}], [{"x": 1}], [], [1, 2], [1, "a"], ["a", "b"], [1, "a", 2], {"q": record},
        {"q": {"zz": 1}}, {}, rng.randint(0, 3), "s", "3", True, None, [None], [[1]],
    ])


TYPES = ["R", "Int32", "String", "L", "Ints", "M", "Tu", "Rn", "Ri"]
DEFAULTS = {"R": {"x": 0, "k": "d"}, "Int32": 0, "String": "d", "L": [], "Ints": [], "M": {}, "Tu": [0, "d"],
            "Rn": None, "Ri": 0}


def use(t, name):
    """Lines that read `name`, of type `t`, deeply enough that a wrong value shows."""
    one = 'print("${%s["x"] + 1} ${length(%s["k"])}")'
    if t == "R":
        return [one % (name, name)]
    if t == "Int32":
        return ['print("${%s + 1}")' % name]
    if t == "String":
        return ['print("${length(%s)} ${%s}!")' % (name, name)]
    if t == "L":
        return ['%s.for(q => print("${q["x"] + 1} ${length(q["k"])}"))' % name]
    if t == "Ints":
        return ['print("${%s.map(q => q + 1).sum()}")' % name]
    if t == "M":
        return ["print(toString(keys(%s).length()))" % name,
                'val got = %s["q"]' % name, "if got != null then " + one % ("got", "got")]
    if t == "Tu":
        return ['print("${%s[0] + 1} ${length(%s[1])}")' % (name, name)]
    if t == "Rn":
        return ['if %s != null then %s' % (name, one % (name, name))]
    return ['if %s is Int32 then print("${%s + 1}")' % (name, name), 'else %s' % (one % (name, name))]


def used(t, v):
    one = lambda r: "%d %d" % (r["x"] + 1, len(r["k"]))
    if t == "R":
        return [one(v)]
    if t == "Int32":
        return [str(v + 1)]
    if t == "String":
        return ["%d %s!" % (len(v), v)]
    if t == "L":
        return [one(r) for r in v]
    if t == "Ints":
        return [str(sum(i + 1 for i in v))]
    if t == "M":
        return [str(len(v))] + ([one(v["q"])] if "q" in v else [])
    if t == "Tu":
        return ["%d %d" % (v[0] + 1, len(v[1]))]
    if t == "Rn":
        return [] if v is None else [one(v)]
    return [str(v + 1)] if integer(v) else [one(v)]


def proven_case(rng):
    """Wider records kept by their own names while an `is` test proves them to be `R`."""
    holder, tested, read = rng.choice([("[w]", "R[]", "u[0]"), ('{ "q": w }', "M", 'u["q"]')])
    wide = "W[]" if tested == "R[]" else "{ String: W }"
    into = rng.choice([
        "    val u: %s = v\n" % tested,
        "    val kept: %s | Int32 = v\n    val u: %s = if kept is Int32 then %s else kept\n" % (
            tested, tested, "[]" if tested == "R[]" else "{}"),
    ])
    code = (
        'type W = { "x": Int32, "k": String | Null }\nval w: W = { "x": 1, "k": "a" }\nval l: %s = %s\n'
        'val f = (v: AnyVal): Null =>\n  if v is %s then\n%s    w["k"] = null\n    val r = %s\n'
        '    if r != null then\n      val s: String = r["k"]\n      print("len ${length(s)}")\n'
        '  else print("no")\n  return null\nf(l)\n') % (wide, holder, tested, into, read)
    return {"code": IMPORTS + ANY_PRELUDE + code, "expect": [(["len 1"], False), ([], True)]}


RECURSIVE_ANY = {
    "Tree": 'type Tree = { "n": Int32, "kids": Tree[] }\n',
    "Node": 'type Node = { "n": Int32, "next": Node | Null }\n',
    "Dir": 'type Dir = { "n": Int32, "sub": { String: Dir } }\n',
    "Ex": 'type Lit = { "t": "lit", "n": Int32 }\ntype Add = { "t": "add", "n": Int32, "l": Ex, "r": Ex }\ntype Ex = Lit | Add\n',
    "Knot": 'type P = { "t": "p", "n": Int32, "k": Knot | Null }\ntype Q = { "t": "q", "n": Int32 }\ntype Knot = P | Q\n',
}


def recursive_value(rng, name, depth):
    n = rng.randint(1, 9)
    again = lambda: recursive_value(rng, name, depth + 1)
    deep = depth >= 2
    if name == "Tree":
        return {"n": n, "kids": [] if deep else [again() for _ in range(rng.randint(0, 2))]}
    if name == "Node":
        return {"n": n, "next": None if deep or rng.random() < 0.3 else again()}
    if name == "Dir":
        return {"n": n, "sub": {} if deep else {k: again() for k in "ab"[:rng.randint(0, 2)]}}
    if name == "Ex":
        if deep or rng.random() < 0.3:
            return {"t": "lit", "n": n}
        return {"t": "add", "n": n, "l": again(), "r": again()}
    if deep or rng.random() < 0.3:
        return {"t": "q", "n": n}
    return {"t": "p", "n": n, "k": None if rng.random() < 0.3 else again()}


def nodes(v):
    if isinstance(v, dict):
        if "n" in v:
            yield v
        for x in v.values():
            yield from nodes(x)
    elif isinstance(v, list):
        for x in v:
            yield from nodes(x)


def recursive_case(rng):
    """A recursive type proven on an AnyVal, then read and written under the proof."""
    name = rng.choice(sorted(RECURSIVE_ANY))
    value = recursive_value(rng, name, 0)
    ok = rng.random() > 0.3
    if not ok:
        rng.choice(list(nodes(value)))["n"] = "bad"
    field = {"Tree": "kids", "Node": "next", "Dir": "sub", "Knot": "k"}.get(name)
    member, narrowed = name, name
    if name == "Ex":
        narrowed = "Add" if value["t"] == "add" else "Lit"
        field = "l" if value["t"] == "add" else None
    if name == "Knot":
        narrowed = "P" if value["t"] == "p" else "Q"
        field = "k" if value["t"] == "p" else None
    if rng.random() < 0.5:
        member = narrowed
    ftype = {"Tree": "Tree[]", "Node": "Node | Null", "Dir": "{ String: Dir }", "Ex": "Ex", "Knot": "Knot | Null"}[name]
    lines, out = [], []
    after = copy.deepcopy(value)
    if field and member != "Ex" and member != "Knot" and rng.random() < 0.6:
        lines += ["val r: %s = u[\"%s\"]" % (ftype, field), "print(toString(r))"]
        out.append(show(value[field]))
    if rng.random() < 0.4:
        lines += ["val w: %s = u" % member, "print(toString(w))"]
        out.append(show(value))
        target = "w"
    else:
        target = "u"
    write = rng.choice(["n", "n", "field", "none"]) if member not in ("Ex", "Knot") else "none"
    if write == "n":
        after["n"] = 77
        lines.append('%s["n"] = 77' % target)
    elif write == "field" and field:
        after[field] = recursive_value(rng, name, 3)
        if name in ("Tree", "Dir"):
            after[field] = after[field][field]
        lines.append("%s[\"%s\"] = %s" % (target, field, lin(after[field])))
    lines.append("print(toString(u))")
    out.append(show(after))
    form = rng.choice(["if", "match", "not"])
    body = "\n".join("    " + l for l in lines)
    if form == "if":
        code = "  if u is %s then\n%s\n  else print(\"no\")\n" % (member, body)
    elif form == "not":
        code = "  if !(u is %s) then print(\"no\")\n  else\n%s\n" % (member, body)
    else:
        code = "  match u\n    is %s =>\n%s\n    else => print(\"no\")\n" % (
            member, "\n".join("      " + l for l in lines))
    text = "%s%sval source: %s = %s\nval f = (u: AnyVal): Null =>\n%s  return null\n" % (
        IMPORTS, RECURSIVE_ANY[name], "AnyVal" if not ok else name, lin(value), code)
    # The write shows through the name the value was declared under.
    text += "f(source)\nprint(toString(source))\n"
    shown = out if ok else ["no"]
    # A tagged sum becomes a copy as an AnyVal. Remove #1218 from KNOWN_OPEN to check these writes.
    copied = ok and name in ("Ex", "Knot") and after != value
    return {"code": text, "expect": [(shown + [show(after if ok else value)], False)],
            "known": lambda keep: ["#1218"] if copied else []}


BOOL_SHAPES = {
    "Boolean[]": ("list", "bool"),
    "(Boolean | Null)[]": ("list", "maybe"),
    "Boolean[][]": ("list", ("list", "bool")),
    "Boolean[][][]": ("list", ("list", ("list", "bool"))),
    "{ String: Boolean[] }": ("map", ("list", "bool")),
    "{ String: Boolean[][] }": ("map", ("list", ("list", "bool"))),
    "B": ("record", {"b": ("list", "bool"), "n": "int"}),
    "B[]": ("list", ("record", {"b": ("list", "bool"), "n": "int"})),
    "[Boolean[], Int32]": ("tuple", [("list", "bool"), "int"]),
    "(Boolean[] | Null)[]": ("list", ("list", "bool")),
}


def bool_value(rng, shape):
    if shape == "bool":
        return rng.random() < 0.5
    if shape == "maybe":
        return rng.choice([True, False, None])
    if shape == "int":
        return rng.randint(0, 9)
    kind, of = shape
    if kind == "list":
        return [bool_value(rng, of) for _ in range(rng.randint(1, 3))]
    if kind == "map":
        return {k: bool_value(rng, of) for k in "pq"[:rng.randint(1, 2)]}
    if kind == "record":
        return {k: bool_value(rng, v) for k, v in of.items()}
    return [bool_value(rng, v) for v in of]


def bool_places(shape, value, path=()):
    """Every place under `value` that holds a Boolean or a list of them, with its shape."""
    if path and shape != "int":
        yield path, shape
    if isinstance(shape, str):
        return
    kind, of = shape
    if kind == "list":
        items = [(i, of) for i in range(len(value))]
    elif kind == "map":
        items = [(k, of) for k in value]
    elif kind == "record":
        items = list(of.items())
    else:
        items = list(enumerate(of))
    for key, inner in items:
        yield from bool_places(inner, value[key], path + (key,))


def index(name, path):
    return name + "".join("[%s]" % lin(k) for k in path)


def bool_any_case(rng):
    """Booleans and Boolean lists, at any depth, written through an AnyVal name."""
    name = rng.choice(sorted(BOOL_SHAPES))
    shape = BOOL_SHAPES[name]
    value = bool_value(rng, shape)
    start = copy.deepcopy(value)
    lines, out, fault = [], [], False
    for n in range(rng.randint(1, 5)):
        path, inner = rng.choice(list(bool_places(shape, value)))
        wrong = rng.random() < 0.12
        if wrong:
            bad = [1, "s", {}, [1]] + ([] if inner == "maybe" else [None])
            if not isinstance(inner, str):
                bad = [1, "s", True, [1], [["s"]]]
            # A nullable list element accepts null.
            put = rng.choice(bad)
        else:
            put = bool_value(rng, inner)
        form = rng.choice(["chain", "hop", "closure", "call", "tested", "boxed"])
        h = "h%d" % n
        if form == "tested" and not wrong:
            lines.append("if a is %s then %s = %s" % (name, index("a", path), lin(put)))
        elif form == "hop":
            at = "a"
            for d, key in enumerate(path[:-1]):
                lines.append("val %s_%d: AnyVal = %s[%s]" % (h, d, at, lin(key)))
                at = "%s_%d" % (h, d)
            lines.append("%s[%s] = %s" % (at, lin(path[-1]), lin(put)))
        elif form == "closure":
            lines += ["val %s = (): Null => %s = %s" % (h, index("a", path), lin(put)), "%s()" % h]
        elif form == "call":
            lines += ["val %s: AnyVal = %s" % (h, index("a", path[:-1])), "set_(%s, %s, %s)" % (h, lin(path[-1]), lin(put))
                      if isinstance(path[-1], str) else "at_(%s, %d, %s)" % (h, path[-1], lin(put))]
        elif form == "boxed":
            lines += ["val %s: AnyVal = %s" % (h, lin(put)), "%s = %s" % (index("a", path), h)]
        else:
            lines.append("%s = %s" % (index("a", path), lin(put)))
        if wrong:
            fault = True
            break
        target = value
        for key in path[:-1]:
            target = target[key]
        target[path[-1]] = put
        lines.append("print(toString(source))")
        out.append(show(value))
    if not fault and rng.random() < 0.7 and name not in ("(Boolean[] | Null)[]",):
        # A typed read of every Boolean shows that each is still one.
        for path, inner in bool_places(shape, value):
            if inner == "bool":
                got = value
                for key in path:
                    got = got[key]
                if name.startswith("{"):
                    # A map lookup is nullable.
                    lines.append("print(toString(%s))" % index("source", path))
                    out.append(show(got))
                else:
                    lines.append('print(if %s then "y" else "n")' % index("source", path))
                    out.append("y" if got else "n")
    decls = 'type B = { "b": Boolean[], "n": Int32 }\n'
    decls += "val set_ = (x: AnyVal, k: String, v: AnyVal): Null => x[k] = v\n"
    decls += "val at_ = (x: AnyVal, k: Int32, v: AnyVal): Null => x[k] = v\n"
    code = "%sval source: %s = %s\nval f = (a: AnyVal): Null =>\n  print(\"go\")\n%s\n  return null\nf(source)\n" % (
        decls, name, lin(start), "\n".join("  " + l for l in lines))
    stray = fault and name == "[Boolean[], Int32]"
    return {"code": IMPORTS + code, "expect": [(["go"] + out, fault)], "faults_ok": True,
            "known": lambda keep: ["#1257"] if stray else []}


AFTER_PROOF = {
    "Int32": ("Int32", [1, 2, 3], '"s"'),
    "String": ("String", ["a", "bb", "c"], "7"),
    "Boolean[]": ("Boolean[]", [[True], [False, True], []], "[1]"),
    "Int32[]": ("Int32[]", [[1], [2, 3], []], '["s"]'),
    "R": ("R", [{"x": 1, "k": "a"}, {"x": 2, "k": "b"}], '{ "zz": 1 }'),
    "R | Null": ("R | Null", [{"x": 3, "k": "c"}, None], '"s"'),
    "Int32 | Null": ("Int32 | Null", [4, None, 5], '"s"'),
    "R[]": ("R[]", [[{"x": 4, "k": "d"}], []], "[1]"),
}


def after_proof_case(rng):
    """A field of a proven AnyVal read as its declared type, after another name has changed it."""
    ftype, values, outside = AFTER_PROOF[rng.choice(sorted(AFTER_PROOF))]
    first, second = rng.choice(values), rng.choice(values)
    read = ftype if ftype.endswith("Null") or rng.random() < 0.4 else ftype + " | Null"
    stray = rng.random() < 0.15
    other = rng.choice(["source", "alias", "closure", "call", "self", "listed", "none"])
    if stray:
        other = "wide"
    change = {
        "source": ['source["f"] = %s' % lin(second)],
        "alias": ["val other: T = source", 'other["f"] = %s' % lin(second)],
        "closure": ['val g = (): Null => source["f"] = %s' % lin(second), "g()"],
        "call": ["change(source, %s)" % lin(second)],
        "self": ['u["f"] = %s' % lin(second)],
        "listed": ["val list: T[] = [source]", 'list[0]["f"] = %s' % lin(second)],
        "wide": ["val wide: AnyVal = source", 'wide["f"] = %s' % outside],
        "none": [],
    }[other]
    now = first if other in ("none", "wide") else second
    lines = change + ["val r: %s = u[\"f\"]" % read, "print(toString(r))"]
    out = [show(now)]
    after = copy.deepcopy(now)
    if not stray and after is not None and ftype in ("R", "R | Null") and rng.random() < 0.5:
        lines.append("if r != null then r[\"x\"] = 9")
        after["x"] = 9
    lines.append("print(toString(source))")
    out.append(show({"f": after, "n": 1}))
    form = rng.choice(["if", "not", "match"])
    body = "\n".join("    " + l for l in lines)
    if form == "if":
        test = "  if u is T then\n%s\n  else print(\"no\")\n" % body
    elif form == "not":
        test = "  if !(u is T) then print(\"no\")\n  else\n%s\n" % body
    else:
        test = "  match u\n    is T =>\n%s\n    else => print(\"no\")\n" % "\n".join("      " + l for l in lines)
    code = 'type T = { "f": %s, "n": Int32 }\nval source: T = { "f": %s, "n": 1 }\n' % (ftype, lin(first))
    code += 'val change = (t: T, v: %s): Null => t["f"] = v\n' % ftype
    code += "val f = (u: AnyVal): Null =>\n%s  return null\nf(source)\n" % test
    # The write through the wider name may be refused; reading the stray value may only fault.
    expect = [([], True)] if stray else [(out, False)]
    return {"code": IMPORTS + ANY_PRELUDE + code, "expect": expect, "faults_ok": True,
            "known": lambda keep: ["batch21-stray-field"] if stray else []}


def element_type(v):
    if isinstance(v, list) and v:
        for ty, holds in (("Int32", integer), ("String", lambda i: isinstance(i, str)), ("Boolean", lambda i: i is True or i is False)):
            if all(holds(i) for i in v):
                return ty
    return None


def any_case(rng):
    """One sink. `expect` is a list of (lines of output, ends in a fault)."""
    v = any_value(rng)
    t = rng.choice(TYPES)
    ok = conforms(v, t)
    if rng.random() < 0.1:
        return proven_case(rng)
    if rng.random() < 0.15:
        return recursive_case(rng)
    if rng.random() < 0.15:
        return bool_any_case(rng)
    if rng.random() < 0.15:
        return after_proof_case(rng)
    sink = rng.choice(["is", "isGeneric", "isGeneric", "pass", "pass", "convert", "order", "order", "library", "library"])
    body = lambda name: "\n".join("  " + line for line in use(t, name))
    d = lin(DEFAULTS[t]) if t != "Rn" else "null"
    if sink == "is":
        code = "val f = (v: AnyVal): Null =>\n  if v is %s then\n%s\n  else print(\"no\")\n  return null\nf(%s)" % (
            t, "\n".join("    " + line for line in use(t, "v")), lin(v))
        expect = [(used(t, v) if ok else ["no"], False)]
    elif sink == "isGeneric":
        form = rng.choice([
            "  if v is T then return v\n  return d\n",
            "  return match v\n    is T => v\n    else => d\n",
            "  if !(v is T) then return d\n  return v\n",
        ])
        code = "val pick = <T>(v: AnyVal, d: T): T =>\n%sval d: %s = %s\nval f = (): Null =>\n  val got = pick(%s, d)\n%s\n  return null\nf()" % (
            form, t, d, lin(v), body("got"))
        expect = [(used(t, v if ok else DEFAULTS[t]), False)]
    elif sink == "pass":
        code = "val pass = <T>(v: AnyVal, d: T): T => v\nval d: %s = %s\nval raw: AnyVal = %s\nval got = pass(raw, d)\n%s" % (
            t, d, lin(v), "\n".join(use(t, "got")))
        expect = [(used(t, v), False)] if ok else [([], True)]
    elif sink == "convert":
        code = "val take = (got: %s): Null =>\n%s\n  return null\nval f = (v: AnyVal): Null =>\n  if v is %s then take(v)\n  else print(\"no\")\n  return null\nf(%s)" % (
            t, body("got"), t, lin(v))
        expect = [(used(t, v) if ok else ["no"], False)]
    elif sink == "order":
        op = rng.choice(["<", "<=", ">", ">="])
        other = rng.choice([0, 2, "3"])
        left = rng.random() < 0.5
        a, b = (v, other) if left else (other, v)
        text = "v %s %s" % (op, lin(other)) if left else "%s %s v" % (lin(other), op)
        code = "val f = (v: AnyVal): Null =>\n  print(\"go\")\n  print(toString(%s))\n  return null\nf(%s)" % (text, lin(v))
        ordered = (integer(a) and integer(b)) or (isinstance(a, str) and isinstance(b, str))
        compare = {"<": lambda: a < b, "<=": lambda: a <= b, ">": lambda: a > b, ">=": lambda: a >= b}
        expect = [(["go", show(compare[op]())], False)] if ordered else [(["go"], True)]
    else:
        ls = lambda x: isinstance(x, list)
        strings = lambda x: ls(x) and all(isinstance(i, str) for i in x)
        ints = lambda x: conforms(x, "Int32[]")
        obj = lambda x: isinstance(x, dict)
        source = {"a": 1, "b": 2, "s": 3}
        if rng.random() < 0.3:
            v = rng.choice([[1, 2], ["a"], ["a", "b"], [True]])
        text, accepts, result = rng.choice([
            ("toString(length(v))", lambda x: True, lambda x: len(x) if isinstance(x, (str, list, dict)) else 0),
            ("toString(sum(v))", ints, lambda x: sum(x)),
            ('join(v, ",")', strings, lambda x: ",".join(x)),
            ("toString(omit({ \"a\": 1, \"b\": 2, \"s\": 3 }, v))", strings, lambda x: {k: i for k, i in source.items() if k not in x}),
            ("toString(pick({ \"a\": 1, \"b\": 2, \"s\": 3 }, v))", strings, lambda x: {k: source[k] for k in x if k in source}),
            ("toString(keys(v))", obj, lambda x: list(x.keys())),
            ('repeat("ab", v)', integer, lambda x: "ab" * x),
            ("toString(range(0, v))", integer, lambda x: list(range(x))),
            ("toString([5, 6, 7].take(v))", integer, lambda x: [5, 6, 7][:max(x, 0)]),
            ("toString([5, 6, 7, 8][v])", lambda x: integer(x) and x < 4, lambda x: [5, 6, 7, 8][x]),
            ("toString(parseInt32(v))", lambda x: isinstance(x, str), lambda x: 3 if x == "3" else 0),
        ])
        if rng.random() < 0.4:
            # The argument may be the result of a call rather than a name.
            text = re.sub(r"\bv\b", "same(v)", text)
        code = "val same = (x: AnyVal): AnyVal => x\nval f = (v: AnyVal): Null =>\n  print(\"go\")\n  print(%s)\n  return null\nf(%s)" % (text, lin(v))
        expect = [(["go", show(result(v))], False)] if accepts(v) else [(["go"], True)]
        if "keys(" in text and not obj(v):
            expect.append((["go", "[]"], False))
    typed = element_type(v)
    if typed and rng.random() < 0.4 and code.endswith("(%s)" % lin(v)):
        # A packed list, rather than a literal, reaching the AnyVal.
        code = "%sval typed: %s[] = %s\n%s(typed)" % (
            code[:code.rindex("val f =")], typed, lin(v), code[code.rindex("val f ="):code.rindex("(")])
    return {"code": IMPORTS + ANY_PRELUDE + code + "\n", "expect": expect}


# ---------------------------------------------------------------- shape

SHAPE_IMPORTS = """import { print } from "std/io"
import { toString } from "std/string"
import { toJson } from "std/json"
import { push, set } from "std/array"
"""

SCALARS = ["Boolean", "Int32", "Int64", "Float64", "String"]


def shape_case(rng):
    """A recursive union of 2-4 members whose fields differ in type and size, seen every way."""
    tags = ["a", "b", "c", "d"][:rng.randint(2, 4)]
    names = ["M%s" % t.upper() for t in tags]
    members = {}
    for tag in tags:
        fields = {}
        for _ in range(rng.randint(1, 4)):
            name = rng.choice(["n", "f", "s", "b", "k", "j", "xs", "r", "l"])
            fields[name] = rng.choice(SCALARS + ["child", "child", "children", "ints", "record", "pair"])
        members[tag] = fields
    members[tags[-1]]["k"] = "child"
    spelled = {"child": "T | Null", "children": "T[]", "ints": "Int32[]",
               "record": '{ "s": String, "j": T | Null }', "pair": '{ "a": Int64, "b": Boolean }'}
    decls = ""
    for tag, name in zip(tags, names):
        body = ", ".join('"%s": %s' % (f, spelled.get(ty, ty)) for f, ty in members[tag].items())
        decls += 'type %s = { "t": "%s", %s }\n' % (name, tag, body)
    decls += "type T = %s\n" % " | ".join(names)

    def scalar(ty):
        if ty == "Boolean":
            return rng.random() < 0.5
        if ty == "Int32":
            return rng.randint(-9, 99)
        if ty == "Int64":
            return rng.choice([rng.randint(0, 9), 5000000000 + rng.randint(0, 9)])
        if ty == "Float64":
            return rng.randint(0, 9) + 0.5
        return rng.choice(["", "q", "hello there"])

    def value(depth):
        tag = rng.choice(tags)
        out = {"t": tag}
        for name, ty in members[tag].items():
            if ty == "child":
                out[name] = value(depth - 1) if depth and rng.random() < 0.7 else None
            elif ty == "children":
                out[name] = [value(depth - 1) for _ in range(rng.randint(0, 2))] if depth else []
            elif ty == "ints":
                out[name] = [rng.randint(0, 9) for _ in range(rng.randint(0, 3))]
            elif ty == "record":
                out[name] = {"s": scalar("String"), "j": value(depth - 1) if depth and rng.random() < 0.6 else None}
            elif ty == "pair":
                out[name] = {"a": scalar("Int64"), "b": scalar("Boolean")}
            else:
                out[name] = scalar(ty)
        return out

    def shuffled(v):
        if isinstance(v, dict):
            keys = list(v)
            rng.shuffle(keys)
            return {k: shuffled(v[k]) for k in keys}
        return [shuffled(i) for i in v] if isinstance(v, list) else v

    x = value(rng.randint(1, 3))
    other = value(2)

    walk, order = ["val walk = (v: T): Null =>", "  match v"], []
    for tag, name in zip(tags, names):
        walk.append("    is %s =>" % name)
        walk.append("      print(toJson(v[\"t\"]))")
        for f, ty in members[tag].items():
            read = 'v["%s"]' % f
            if ty == "child":
                walk += ['      val c_%s = %s' % (f, read), '      if c_%s != null then walk(c_%s)' % (f, f)]
            elif ty == "children":
                walk.append("      %s.for(walk)" % read)
            elif ty == "record":
                walk += ['      print(toJson(%s["s"]))' % read, '      val j_%s = %s["j"]' % (f, read),
                         "      if j_%s != null then walk(j_%s)" % (f, f)]
            elif ty == "pair":
                walk += ['      print(toJson(%s["a"]))' % read, '      print(toJson(%s["b"]))' % read]
            else:
                walk.append("      print(toJson(%s))" % read)
    walk.append("  return null")

    def walked(v):
        yield v["t"]
        for f, ty in members[v["t"]].items():
            item = v[f]
            if ty == "child":
                if item is not None:
                    yield from walked(item)
            elif ty == "children":
                for i in item:
                    yield from walked(i)
            elif ty == "record":
                yield item["s"]
                if item["j"] is not None:
                    yield from walked(item["j"])
            elif ty == "pair":
                yield item["a"]
                yield item["b"]
            else:
                yield item

    imports, setup, expect = SHAPE_IMPORTS + "import { for } from \"std/iter\"\n", [], []
    body = ["val x: T = %s" % lin(shuffled(x)), "val y: T = %s" % lin(shuffled(x)), "val z: T = %s" % lin(other),
            "val v: AnyVal = x"]
    looks = {
        "print": ("print(x)", [x]),
        "interpolation": ('print("${x}")', [x]),
        "toString": ("print(toString(x))", [x]),
        "toJson": ("print(toJson(x))", [x]),
        "equal": ("print(toString(x == y))\nprint(toString(x == z))\nprint(toString(x == x))", [True, x == other, True]),
        "anyval": ("print(toString(v))\nprint(toString(v == y))\nprint(toJson(v))", [x, True, x]),
        "walk": ("walk(x)", list(walked(x))),
        "list": ("val xs: T[] = [x, z]\nprint(xs)\nwalk(xs[0])", [[x, other]] + list(walked(x))),
        "map": ('val m: { String: T } = { "q": x }\nprint(m)\nval got = m["q"]\nif got != null then walk(got)',
                [{"q": x}] + list(walked(x))),
        "tuple": ("val p: [T, Int32] = [x, 1]\nprint(p)\nwalk(p[0])", [[x, 1]] + list(walked(x))),
        "record": ('val h: { "in": T, "o": T | Null } = { "in": x, "o": z }\nprint(h)\nwalk(h["in"])',
                   [{"in": x, "o": other}] + list(walked(x))),
        "generic": ("val same = <U>(u: U): U => u\nprint(same(x))\nwalk(same(x))", [x] + list(walked(x))),
        "fromJson": ('match T.fromJson(v)\n  is Error => print("error")\n  else => print("decoded")', ["decoded"]),
        "is": ('if v is T then\n  print(v)\n  walk(v)\nelse print("not T")', [x] + list(walked(x))),
        "worker": ("val w = worker((msg: T) => msg, () => null)\nprint(request(w, x))\nclose(w)", [x]),
    }
    chosen = rng.sample(sorted(looks), rng.randint(3, 7))
    if "worker" in chosen:
        imports += 'import { worker, request, close } from "std/async"\n'
    for name in chosen:
        code, lines = looks[name]
        body.append(code)
        expect += lines
    text = imports + decls + "\n".join(walk) + "\n" + "\n".join(body) + "\n"
    return {"code": text, "expect": [([canonical(json.dumps(e)) for e in expect], False)], "json": True}


def canonical(line):
    """A printed value with the order of its fields ignored; strings print unquoted."""
    try:
        parsed = json.loads(line)
    except ValueError:
        return json.dumps(line)
    return json.dumps(parsed, sort_keys=True)


# ---------------------------------------------------------------- effects

# A program is data (a spec), so that it can be both emitted and interpreted, and shrunk. Kinds are
# "int", "str", "rec", ("list", K) and ("pair", A, B). Nothing is generated whose meaning the
# specification leaves open: a list is never grown while a step walks it.

EFFECT_FORMS = ["literal", "local", "global", "parameter", "field", "element", "module", "nested", "partial"]
STATE_KINDS = ["int", "str", "rec", ("list", "int")]


class Invalid(Exception):
    """The spec is ill-typed, or reaches behaviour the specification does not define."""


def kind_type(kind):
    if isinstance(kind, str):
        return {"int": "Int32", "str": "String", "rec": "R"}[kind]
    if kind[0] == "list":
        return "%s[]" % kind_type(kind[1])
    return "[%s, %s]" % (kind_type(kind[1]), kind_type(kind[2]))


def kind_name(kind):
    if isinstance(kind, str):
        return kind
    return "_".join(kind_name(k) if i else k for i, k in enumerate(kind))


def make(kind, n):
    """A fresh value of a state kind made from a non-negative number."""
    if kind == "int":
        return n % 100
    if kind == "str":
        return "w%d" % (n % 7)
    if kind == "rec":
        return {"n": n % 100, "s": "w%d" % (n % 7)}
    if kind == ("list", "int"):
        return [n % 100]
    raise Invalid


def number(kind, v):
    if kind == "int":
        return v
    if kind == "str":
        return len(v)
    if kind == "rec":
        return v["n"]
    if kind[0] == "list":
        return len(v)
    return number(kind[1], v[0])


def number_helpers(kind, seen):
    """Lin definitions of num_<kind> and, for state kinds, mk_<kind>."""
    name = kind_name(kind)
    if name in seen:
        return []
    out = []
    if not isinstance(kind, str) and kind[0] == "pair":
        out += number_helpers(kind[1], seen)
    body = {"int": "v", "str": "length(v)", "rec": 'v["n"]'}.get(kind if isinstance(kind, str) else None)
    if body is None:
        body = "length(v)" if kind[0] == "list" else "num_%s(v[0])" % kind_name(kind[1])
    seen.add(name)
    out.append("val num_%s = (v: %s): Int32 => %s" % (name, kind_type(kind), body))
    return out


MAKERS = [
    "val mk_int = (n: Int32): Int32 => n % 100",
    'val mk_str = (n: Int32): String => "w${n % 7}"',
    'val mk_rec = (n: Int32): R => { "n": n % 100, "s": "w${n % 7}" }',
    "val mk_list_int = (n: Int32): Int32[] => [n % 100]",
    'val mk_entry = (n: Int32): [String, Int32] => ["k${n % 3}", n]',
]


class World:
    def __init__(self, state):
        self.vars = copy.deepcopy(state)
        self.vars["log"] = []
        self.count = 0
        self.module_log = []
        self.out = []
        self.walking = []

    def walk(self, items):
        """(index, element) pairs, each element read when it is reached."""
        self.walking.append(items)
        try:
            for i in range(len(items)):
                yield items[i]
        finally:
            self._done(items)

    def _done(self, items):
        for i in range(len(self.walking) - 1, -1, -1):
            if self.walking[i] is items:
                del self.walking[i]
                return

    def busy(self, items):
        return any(w is items for w in self.walking)


def apply_effect(world, effect, kind, x, kinds, target, frozen):
    """Run one effect of a callback given `x`. `target` is the list it writes, if it writes one."""
    op = effect[0]
    if op == "print":
        world.out.append("%s %s" % (effect[1], show(x)))
    elif op == "count":
        world.count = (world.count + number(kind, x)) % 100003
    elif op in ("set", "push"):
        name, k = effect[1], kinds[effect[1]]
        items = target
        if frozen is not None and items is frozen:
            raise Invalid
        if op == "set":
            if items:
                items[number(kind, x) % len(items)] = make(k, number(kind, x) + effect[2])
        else:
            if world.busy(items):
                raise Invalid
            if len(items) < 7:
                items.append(make(k, number(kind, x) + effect[2]))
    elif op == "assign":
        n = number(kind, x)
        world.vars[effect[1]] = [make(kinds[effect[1]], n + effect[2]), make(kinds[effect[1]], n)]
    elif op == "field":
        if kind != "rec":
            raise Invalid
        x["n"] = (x["n"] + effect[1]) % 100
    elif op == "modlog":
        if len(world.module_log) < 40:
            world.module_log.append(number(kind, x))


def effect_code(effect, kind, x, kinds, listname):
    op = effect[0]
    n = "num_%s(%s)" % (kind_name(kind), x)
    if op == "print":
        return ['print("%s ${toString(%s)}")' % (effect[1], x)]
    if op == "count":
        return ["c = (c + %s) %% 100003" % n]
    if op == "set":
        mk = "mk_%s(%s + %d)" % (kind_name(kinds[effect[1]]), n, effect[2])
        return ["if length(%s) > 0 then %s[%s %% length(%s)] = %s" % (listname, listname, n, listname, mk)]
    if op == "push":
        return ["if length(%s) < 7 then push(%s, mk_%s(%s + %d))" % (
            listname, listname, kind_name(kinds[effect[1]]), n, effect[2])]
    if op == "assign":
        k = kind_name(kinds[effect[1]])
        return ["%s = [mk_%s(%s + %d), mk_%s(%s)]" % (effect[1], k, n, effect[2], k, n)]
    if op == "field":
        return ['%s["n"] = (%s["n"] + %d) %% 100' % (x, x, effect[1])]
    if op == "modlog":
        return ["if length(mlog) < 40 then push(mlog, %s)" % n]
    raise Invalid


def result_kind(ret, kind):
    if ret[0] == "same":
        return kind
    if ret[0] == "make":
        return ret[1]
    if ret[0] in ("test", "never"):
        return "bool"
    if ret[0] == "twice":
        return ("list", kind)
    if ret[0] == "mod":
        return "int"
    if ret[0] == "word":
        return "str"
    if ret[0] == "entry":
        return ("pair", "str", "int")
    if ret[0] == "none":
        return "null"
    raise Invalid


def result_type(ret, kind):
    k = result_kind(ret, kind)
    return {"bool": "Boolean", "null": "Null"}.get(k if isinstance(k, str) else None) or kind_type(k)


def result_code(ret, kind, x):
    n = "num_%s(%s)" % (kind_name(kind), x)
    op = ret[0]
    if op == "same":
        return x
    if op == "make":
        return "mk_%s(%s + %d)" % (kind_name(ret[1]), n, ret[2])
    if op == "test":
        return "%s %% %d != %d" % (n, ret[1], ret[2])
    if op == "never":
        return "%s < 0" % n
    if op == "twice":
        return "[%s, %s]" % (x, x)
    if op == "mod":
        return "%s %% %d" % (n, ret[1])
    if op == "word":
        return '"k${%s %% 3}"' % n
    if op == "entry":
        return "mk_entry(%s)" % n
    return "null"


def result_value(ret, kind, x):
    op = ret[0]
    if op == "same":
        return x
    n = number(kind, x)
    if op == "make":
        return make(ret[1], n + ret[2])
    if op == "test":
        return n % ret[1] != ret[2]
    if op == "never":
        return n < 0
    if op == "twice":
        return [x, x]
    if op == "mod":
        return n % ret[1]
    if op == "word":
        return "k%d" % (n % 3)
    if op == "entry":
        return ["k%d" % (n % 3), n]
    return None


# State held in an imported module, written through its functions: by name, through a lambda, a partial
# application or a third module, over its own lists, and calling back into functions of the main module.
LIB_WRITERS = {
    "push": ["if length(mlist) < 7 then push(mlist, (x + k) % 100)", "return sum(mlist)"],
    "set": ["if length(mlist) > 0 then mlist[x % length(mlist)] = (x + k) % 100", "return sum(mlist)"],
    "assign": ["mlist = [(x + k) % 100, x % 100]", "return sum(mlist)"],
    "text": ["if length(mtext) > 6 then mtext = \"\"", "mtext = \"${mtext}${(x + k) % 10}\"", "return length(mtext)"],
    "field": ['mrec["n"] = (mrec["n"] + x + k) % 100', 'return mrec["n"]'],
    "record": ['mrec = { "n": (x + k) % 100, "s": "q" }', 'return mrec["n"]'],
    "key": ['mmap["k${x % 3}"] = x + k', 'return mmap["k0"] ?? 0'],
    "map": ['mmap = { "k1": x + k }', 'return mmap["k1"] ?? 0'],
    "read": ["return sum(mlist) + length(mtext) + mrec[\"n\"] + k + x"],
}

LIB_HEADER = """import { push, sum } from "std/array"
import { length } from "std/array"
import { map, for, take } from "std/iter"
type R = { "n": Int32, "s": String }
var mlist: Int32[] = %s
var mtext = ""
var mrec: R = { "n": 1, "s": "a" }
var mmap: { String: Int32 } = { "k0": 5 }
export val getList = (): Int32[] => mlist
export val getText = (): String => mtext
export val getRec = (): R => mrec
export val getMap = (): { String: Int32 } => mmap
export val runOn = (l: Int32[], f: (Int32) => Int32): Int32[] => l.map(f)
export val own = (f: (Int32) => Int32): Int32[] => mlist.map(f)
export val ownTake = (n: Int32, f: (Int32) => Int32): Int32[] => mlist.take(n).map(f)
"""


def lib_files(initial):
    lib = LIB_HEADER.replace("import { push, sum } from \"std/array\"\nimport { length }", "import { push, sum, length }") % lin(initial)
    mid = []
    for op, lines in LIB_WRITERS.items():
        lib += "export val k_%s = (k: Int32, x: Int32): Int32 =>\n%s\n" % (op, "\n".join("  " + l for l in lines))
        lib += "export val w_%s = (x: Int32): Int32 => k_%s(1, x)\n" % (op, op)
        mid.append('import { w_%s } from "lib"' % op)
    for op in LIB_WRITERS:
        mid.append("export val mid_%s = (x: Int32): Int32 => w_%s(x)" % (op, op))
        mid.append("export val also_%s = w_%s" % (op, op))
    return {"lib.lin": lib, "mid.lin": "\n".join(mid) + "\n"}


def lib_write(state, op, k, x, walked):
    """The model of the writer `op`; `walked` is the list a step is reading."""
    items = state["list"]
    if op == "push":
        if len(items) < 7:
            if items is walked:
                raise Invalid
            items.append((x + k) % 100)
        return sum(items)
    if op == "set":
        if items:
            items[x % len(items)] = (x + k) % 100
        return sum(items)
    if op == "assign":
        state["list"] = [(x + k) % 100, x % 100]
        return sum(state["list"])
    if op == "text":
        if len(state["text"]) > 6:
            state["text"] = ""
        state["text"] += str((x + k) % 10)
        return len(state["text"])
    if op == "field":
        state["rec"]["n"] = (state["rec"]["n"] + x + k) % 100
        return state["rec"]["n"]
    if op == "record":
        state["rec"] = {"n": (x + k) % 100, "s": "q"}
        return state["rec"]["n"]
    if op == "key":
        state["map"]["k%d" % (x % 3)] = x + k
        return state["map"].get("k0", 0)
    if op == "map":
        state["map"] = {"k1": x + k}
        return state["map"].get("k1", 0)
    return sum(items) + len(state["text"]) + state["rec"]["n"] + k + x


def lib_spec(rng):
    calls = []
    for _ in range(rng.randint(1, 3)):
        form = rng.choice(["name", "name", "lambda", "partial", "mid", "midval", "midlambda", "main"])
        calls.append({"over": rng.choice(["getter", "getter", "own", "main"]), "take": rng.choice([None, None, 1, 2, 3]),
                      "op": rng.choice(sorted(LIB_WRITERS)), "k": rng.randint(1, 9), "form": form,
                      "by_lib": rng.random() < 0.4, "then": rng.choice([None, None] + sorted(LIB_WRITERS))})
    return {"list": [rng.randint(0, 60) for _ in range(rng.randint(1, 5))],
            "main": [rng.randint(0, 60) for _ in range(rng.randint(1, 5))], "calls": calls}


# Steps with a callback that give another list, those without one, and those that end a chain.
CALLING = ["map", "filter", "flatMap", "sortBy"]
PLAIN = ["take", "drop", "slice", "concat", "spread", "reverse", "zip", "chunk", "unique"]
ENDING = ["for", "reduce", "some", "every", "find", "findIndex", "sum", "min", "max", "minBy", "maxBy", "join",
          "indexOf", "fromEntries", "groupBy"]
CALLBACK_STEPS = CALLING + ["for", "reduce", "some", "every", "find", "findIndex", "minBy", "maxBy", "groupBy"]


class Effects:
    """Emits and interprets one spec."""

    def __init__(self, spec):
        self.spec = spec
        self.kinds = dict(spec["kinds"])
        self.kinds["log"] = "int"

    def run(self):
        spec = self.spec
        self.world = world = World(spec["state"])
        self.module = []
        self.tops = []
        self.setup = []
        self.body = []
        self.helpers = set()
        self.helper_lines = []
        self.number = 0
        self.scoped = spec["scope"] == "local"
        for name, kind in self.kinds.items():
            self.need(kind)
        for statement in spec["statements"]:
            self.statement(statement)
        for name in spec["kinds"]:
            self.body.append("print(toString(%s))" % name)
            world.out.append(show(world.vars[name]))
        self.body += ["print(toString(log))", "print(toString(c))"]
        world.out += [show(world.vars["log"]), str(world.count)]
        if self.module:
            self.body.append("print(toString(mlog))")
            world.out.append(show(world.module_log))
        self.fault = False
        self.lib = spec.get("lib")
        if self.lib:
            self.lib_calls(self.lib)
        if spec.get("probe") and not self.fault:
            self.probe(spec["probe"])
        return self

    def lib_calls(self, lib):
        state = {"list": list(lib["list"]), "text": "", "rec": {"n": 1, "s": "a"}, "map": {"k0": 5}}
        main = {"list": list(lib["main"])}
        out = self.world.out
        self.body.append("var mv: Int32[] = %s" % lin(lib["main"]))
        for call in lib["calls"]:
            self.number += 1
            op, k, form = call["op"], call["k"], call["form"]
            if form == "main":
                # A main-module function that reassigns a main var and calls into the library.
                name = "mf%d" % self.number
                self.body.append("val %s = (x: Int32): Int32 =>\n  mv = [(x + %d) %% 100, x %% 100]\n  return w_%s(x) + length(mv)"
                                 % (name, k, op))
            else:
                name = {"name": "w_" + op, "lambda": "x => w_%s(x)" % op, "partial": "k_%s(%d,)" % (op, k),
                        "mid": "mid_" + op, "midval": "also_" + op, "midlambda": "x => mid_%s(x)" % op}[form]

            def invoke(x, walked):
                if form == "main":
                    main["list"] = [(x + k) % 100, x % 100]
                    return lib_write(state, op, 1, x, walked) + 2
                return lib_write(state, op, k if form == "partial" else 1, x, walked)

            def walk(items, walked):
                results = []
                for i in range(len(items)):
                    results.append(invoke(items[i], walked))
                return results

            take = call["take"]
            if call["over"] == "own":
                walked = state["list"]
                items = walked if take is None else walked[:take]
                text = "own(%s)" % name if take is None else "ownTake(%d, %s)" % (take, name)
            else:
                source, expression = (state, "getList()") if call["over"] == "getter" else (main, "mv")
                walked = source["list"]
                items = walked if take is None else walked[:take]
                if take is not None:
                    expression += ".take(%d)" % take
                text = ("runOn(%s, %s)" if call["by_lib"] else "%s.map(%s)") % (expression, name)
            results = walk(items, walked if take is None else None)
            if call["then"]:
                text += ".map(w_%s)" % call["then"]
                results = [lib_write(state, call["then"], 1, x, None) for x in results]
            self.body.append("print(toString(%s))" % text)
            out.append(show(results))
            for reader, value in (("getList()", state["list"]), ("getText()", state["text"]),
                                  ('getRec()', state["rec"]), ('getMap()["k0"]', state["map"].get("k0")),
                                  ('getMap()["k1"]', state["map"].get("k1")), ("mv", main["list"])):
                self.body.append("print(toString(%s))" % reader)
                out.append(show(value))

    def probe(self, probe):
        """A function that indexes by one of its arguments, partially applied over that argument."""
        name, write = probe["list"], probe["write"]
        items, kind = self.state_list(name), self.kinds[name]
        t = kind_type(kind)
        k = kind_name(kind)
        if write:
            self.tops.append("val poke_at = (l: %s[], n: Int32, i: Int32): Int32 =>\n  l[i] = mk_%s(n)\n  return i" % (t, k))
        else:
            self.tops.append("val pick_at = (l: %s[], i: Int32): %s => l[i]" % (t, t))
        if probe["direct"]:
            # Every complete call is in range.
            if write:
                self.body.append("print(toString(range(0, length(%s)).map(i => poke_at(%s, i, i))))" % (name, name))
                for i in range(len(items)):
                    items[i] = make(kind, i)
                self.world.out.append(show(list(range(len(items)))))
            else:
                self.body.append("print(toString(range(0, length(%s)).map(i => pick_at(%s, i))))" % (name, name))
                self.world.out.append(show(items))
        self.body.append("val open_at = %s" % ("poke_at(%s, 5,)" % name if write else "pick_at(%s,)" % name))
        self.body.append("print(toString(%s.map(open_at)))" % lin(probe["args"]) if probe["args"] else "print(1)")
        results = []
        for i in probe["args"]:
            if not 0 <= i < len(items):
                self.fault = True
                return
            if write:
                items[i] = make(kind, 5)
                results.append(i)
            else:
                results.append(items[i])
        self.world.out.append(show(results) if probe["args"] else "1")
        self.body.append("print(toString(%s))" % name)
        self.world.out.append(show(items))

    def need(self, kind):
        self.helper_lines += number_helpers(kind, self.helpers)

    def statement(self, statement):
        source = statement["source"]
        if source not in self.spec["kinds"]:
            raise Invalid
        kind = self.kinds[source]
        items = self.world.vars[source]
        text = source
        steps = statement["steps"]
        for position, step in enumerate(steps):
            last = position == len(steps) - 1
            if (step["op"] in ENDING) != last and step["op"] in ENDING:
                raise Invalid
            code, kind, items = self.step(step, kind, items)
            text += "." + code
            if not last and step.get("name"):
                self.number += 1
                self.body.append("val v%d = %s" % (self.number, text))
                text = "v%d" % self.number
        if steps[-1]["op"] == "for":
            self.body.append(text)
        else:
            self.number += 1
            self.body.append("val r%d = %s" % (self.number, text))
            if steps[-1]["op"] in ("fromEntries", "groupBy"):
                for key in ("k0", "k1", "k2"):
                    self.body.append('print(toString(r%d["%s"]))' % (self.number, key))
                    self.world.out.append(show(items.get(key)))
            else:
                self.body.append("print(toString(r%d))" % self.number)
                self.world.out.append(show(items))

    def state_list(self, name, kind=None):
        if name not in self.kinds or (kind is not None and self.kinds[name] != kind):
            raise Invalid
        return self.world.vars[name]

    def step(self, step, kind, items):
        """(code, kind, value) of applying `step` to `items`; callbacks run now."""
        op, world = step["op"], self.world
        self.need(kind)
        if op in ("take", "drop"):
            n = step["n"]
            out = items[:n] if op == "take" else items[n:]
            return "%s(%d)" % (op, n), kind, list(out)
        if op == "slice":
            return "slice(%d, %d)" % (step["a"], step["b"]), kind, items[step["a"]:step["b"]]
        if op == "concat":
            other = self.state_list(step["other"], kind)
            return "concat(%s)" % step["other"], kind, items + other
        if op == "spread":
            other = self.state_list(step["other"], kind)
            helper = "spread_%s" % kind_name(kind)
            line = "val %s = (a: %s[], b: %s[]): %s[] => [...a, ...b]" % ((helper,) + (kind_type(kind),) * 3)
            if line not in self.helper_lines:
                self.helper_lines.append(line)
            return "%s(%s)" % (helper, step["other"]), kind, items + other
        if op == "reverse":
            return "reverse()", kind, items[::-1]
        if op == "zip":
            other = self.state_list(step["other"])
            pair = ("pair", kind, self.kinds[step["other"]])
            return "zip(%s)" % step["other"], pair, [[a, b] for a, b in zip(items, other)]
        if op == "chunk":
            size = step["n"]
            return "chunk(%d)" % size, ("list", kind), [items[i:i + size] for i in range(0, len(items), size)]
        if op == "unique":
            out = []
            for v in items:
                if v not in out:
                    out.append(v)
            return "unique()", kind, out
        if op == "sum":
            if kind != "int":
                raise Invalid
            return "sum()", "int", sum(items)
        if op in ("min", "max"):
            if kind != "int" or not items:
                raise Invalid
            return "%s()" % op, "int", (min if op == "min" else max)(items)
        if op == "join":
            if kind != "str":
                raise Invalid
            return 'join("-")', "str", "-".join(items)
        if op == "indexOf":
            if kind not in ("int", "str"):
                raise Invalid
            target = make(kind, step["n"])
            return "indexOf(%s)" % lin(target), "int", items.index(target) if target in items else -1
        if op == "fromEntries":
            if kind != ("pair", "str", "int"):
                raise Invalid
            return "fromEntries()", "map", {k: v for k, v in items}
        return self.calling(step, kind, items)

    def calling(self, step, kind, items):
        op, world, call = step["op"], self.world, step["call"]
        ret = call["ret"]
        produced = result_kind(ret, kind)
        wanted = {"filter": "bool", "some": "bool", "every": "bool", "find": "bool", "findIndex": "bool",
                  "sortBy": "int", "minBy": "int", "maxBy": "int", "groupBy": "str"}.get(op)
        if wanted and produced != wanted:
            raise Invalid
        if op in ("map", "flatMap") and produced in ("bool", "null"):
            raise Invalid
        if op == "flatMap" and (isinstance(produced, str) or produced[0] != "list"):
            raise Invalid
        if op == "reduce" and produced != "int":
            raise Invalid
        if produced not in ("bool", "null"):
            self.need(produced)
        frozen = items if op in ("sortBy", "minBy", "maxBy") else None
        code, invoke = self.callback(call, kind, op == "reduce", frozen)

        f = invoke
        if op == "map":
            return "%s(%s)" % self.named(op, step, kind, ret, code), produced, [f(x) for x in world.walk(items)]
        if op == "filter":
            out = [x for x in world.walk(items) if f(x)]
            return "%s(%s)" % self.named(op, step, kind, ret, code), kind, out
        if op == "flatMap":
            out = []
            for x in world.walk(items):
                out += f(x)
            return "%s(%s)" % self.named(op, step, kind, ret, code), produced[1], out
        if op == "for":
            for x in world.walk(items):
                f(x)
            return "%s(%s)" % self.named(op, step, kind, ret, code), "null", None
        if op in ("some", "every", "find", "findIndex"):
            result = {"some": False, "every": True, "find": None, "findIndex": -1}[op]
            walker = world.walk(items)
            index = 0
            for x in walker:
                hit = f(x)
                if op == "some" and hit:
                    result = True
                elif op == "every" and not hit:
                    result = False
                elif op == "find" and hit:
                    result = x
                elif op == "findIndex" and hit:
                    result = index
                else:
                    index += 1
                    continue
                break
            walker.close()
            return "%s(%s)" % self.named(op, step, kind, ret, code), "value", result
        if op == "reduce":
            acc = step["init"]
            for x in world.walk(items):
                acc = (acc * 3 + f(x)) % 100003
            return "reduce(%d, %s)" % (step["init"], code), "int", acc
        if op == "sortBy":
            keys = [f(x) for x in world.walk(items)]
            out = [items[i] for i in sorted(range(len(keys)), key=lambda i: keys[i])]
            return "%s(%s)" % self.named(op, step, kind, ret, code), kind, out
        if op in ("minBy", "maxBy"):
            if not items:
                raise Invalid
            best, key = None, None
            for i, x in enumerate(world.walk(items)):
                k = f(x)
                if i == 0 or (k < key if op == "minBy" else k > key):
                    best, key = x, k
            return "%s(%s)" % self.named(op, step, kind, ret, code), "value", best
        if op == "groupBy":
            groups = {}
            for x in world.walk(items):
                groups.setdefault(f(x), []).append(x)
            return "%s(%s)" % self.named(op, step, kind, ret, code), "map", groups
        raise Invalid

    def named(self, op, step, kind, ret, code):
        """How the step is spelled: directly, or through a function that receives the callback."""
        if step["call"]["form"] != "parameter":
            return op, code
        self.number += 1
        name = "via%d" % self.number
        self.tops.append("val %s = (l: %s[], f: (%s) => %s) =>\n  return l.%s(f)" % (
            name, kind_type(kind), kind_type(kind), result_type(ret, kind), op))
        return name, code

    def callback(self, call, kind, reducing, frozen):
        """(Lin expression for the callback, the model's function of one element)."""
        form, effects, ret = call["form"], call["effects"], call["ret"]
        world = self.world
        self.number += 1
        name = "cb%d" % self.number
        writes = [e for e in effects if e[0] in ("set", "push")]
        lists = sorted({e[1] for e in writes})
        if form == "global" and self.scoped:
            raise Invalid
        if form in ("module", "partial") and len(lists) > 1:
            raise Invalid
        if form == "module":
            if any(e[0] in ("count", "assign") for e in effects) or reducing:
                raise Invalid
        elif any(e[0] == "modlog" for e in effects):
            raise Invalid
        for e in effects:
            if e[0] in ("set", "push"):
                self.state_list(e[1])
            if e[0] == "assign" and (e[1] not in self.spec["vars"]):
                raise Invalid
            if e[0] in ("set", "push", "assign"):
                self.need(self.kinds[e[1]])

        # A partial or imported callback takes the list it writes as an argument, bound where it is made.
        bound = lists[0] if form in ("module", "partial") and lists else None
        if bound is not None:
            if bound in self.spec["vars"]:
                raise Invalid
            bound_items = world.vars[bound]

        def invoke(x):
            for e in effects:
                target = None
                if e[0] in ("set", "push"):
                    target = bound_items if bound is not None else world.vars[e[1]]
                apply_effect(world, e, kind, x, self.kinds, target, frozen)
            return result_value(ret, kind, x)

        def lines(x, listname):
            out = []
            for e in effects:
                out += effect_code(e, kind, x, self.kinds, listname or e[1] if e[0] in ("set", "push") else None)
            return out

        returns = result_type(ret, kind)
        parameters = "x: %s" % kind_type(kind)
        if reducing:
            parameters = "a: Int32, " + parameters
        tail = result_code(ret, kind, "x")
        if reducing:
            tail = "(a * 3 + %s) %% 100003" % tail

        def definition(extra):
            body = lines("x", "l" if bound is not None else None) + ["return %s" % tail]
            return "val %s = (%s%s): %s =>\n%s" % (
                name, extra, parameters, "Int32" if reducing else returns, "\n".join("  " + l for l in body))

        argument = "a, x" if reducing else "x"
        if form == "literal":
            body = lines("x", None) + ["return %s" % tail]
            text = "%s =>\n%s\n" % ("(a, x)" if reducing else "x", "\n".join("    " + l for l in body))
            return text, invoke
        place = self.tops if form == "global" else self.setup
        if form == "module":
            extra = "l: %s[], " % kind_type(self.kinds[bound]) if bound is not None else ""
            self.module.append("export " + definition(extra))
            place = None
        elif form == "partial":
            extra = "l: %s[], " % kind_type(self.kinds[bound]) if bound is not None else "n: Int32, "
            place.append(definition(extra))
        else:
            place.append(definition(""))
        if form in ("module", "partial"):
            if bound is not None:
                self.setup.append("val p%s = %s(%s,)" % (name, name, bound))
                return "p" + name, invoke
            if form == "partial":
                self.setup.append("val p%s = %s(7,)" % (name, name))
                return "p" + name, invoke
            return name, invoke
        types = "(%s) => %s" % (", ".join(p.split(": ", 1)[1] for p in parameters.split(", ", 1 if reducing else 0)),
                                "Int32" if reducing else returns)
        if form == "field":
            self.setup.append('val h%s: { "f": %s } = { "f": %s }' % (name, types, name))
            return 'h%s["f"]' % name, invoke
        if form == "element":
            self.setup.append("val l%s: (%s)[] = [%s]" % (name, types, name))
            return "l%s[0]" % name, invoke
        if form == "nested":
            return "(%s) => %s(%s)" % (argument, name, argument), invoke
        return name, invoke

    def files(self):
        """The program's files, by name."""
        spec = self.spec
        record = 'type R = { "n": Int32, "s": String }'
        state = []
        for name, value in spec["state"].items():
            state.append("%s %s: %s[] = %s" % ("var" if name in spec["vars"] else "val", name,
                                               kind_type(spec["kinds"][name]), lin(value)))
        state += ["val log: Int32[] = []", "var c = 0"]
        helpers = MAKERS + self.helper_lines
        parts = [EFFECT_IMPORTS, record] + helpers
        if self.module:
            exported = [re.match(r"export val (\w+)", line).group(1) for line in self.module]
            parts.insert(1, 'import { %s, mlog } from "m"' % ", ".join(exported))
        if self.lib:
            ops = sorted(LIB_WRITERS)
            imports = ["getList", "getText", "getRec", "getMap", "runOn", "own", "ownTake"]
            imports += ["%s_%s" % (prefix, op) for prefix in ("w", "k") for op in ops]
            parts.insert(1, 'import { %s } from "lib"' % ", ".join(imports))
            parts.insert(2, 'import { %s } from "mid"' % ", ".join(
                "%s_%s" % (prefix, op) for prefix in ("mid", "also") for op in ops))
        statements = self.setup + self.body
        if self.scoped:
            inner = "\n".join("  " + l for block in state + statements for l in block.split("\n"))
            parts += self.tops + ["val main = (): Null =>\n%s\n  return null" % inner, "main()"]
        else:
            parts += state + self.tops + statements
        files = {"a.lin": "\n".join(parts) + "\n"}
        if self.module:
            files["m.lin"] = "\n".join([EFFECT_IMPORTS, record] + helpers
                                       + ["export val mlog: Int32[] = []"] + self.module) + "\n"
        if self.lib:
            files.update(lib_files(self.lib["list"]))
        return files


EFFECT_IMPORTS = """import { print } from "std/io"
import { toString, join } from "std/string"
import { range, map, filter, reduce, for, find, some, every, take, drop, concat, flatMap } from "std/iter"
import { push, length, slice, reverse, zip, chunk, sum, min, max, minBy, maxBy, sortBy, unique, indexOf, findIndex, groupBy } from "std/array"
import { fromEntries } from "std/object\""""


def effects_spec(rng):
    kinds, state, variables = {}, {}, []
    for name in ("xs", "ys", "zs"):
        kind = rng.choice(STATE_KINDS + ["str", "rec"])
        if name == "ys" and rng.random() < 0.5:
            kind = kinds["xs"]
        kinds[name] = kind
        state[name] = [make(kind, rng.randint(0, 60)) for _ in range(rng.randint(1, 5))]
        if rng.random() < (0.7 if name == "xs" else 0.4):
            variables.append(name)
    return {"kinds": kinds, "state": state, "vars": variables,
            "scope": rng.choice(["top", "top", "local"]), "statements": []}


def effects_call(rng, spec, kind, op, source):
    form = rng.choice(EFFECT_FORMS + ["partial"] * 3)
    if form == "global" and spec["scope"] == "local":
        form = "local"
    modulus = rng.randint(2, 4)
    test = ("test", modulus, rng.randrange(modulus))
    if op in ("filter", "every"):
        ret = test
    elif op in ("some", "find", "findIndex"):
        ret = test if rng.random() < 0.8 else ("never",)
    elif op in ("sortBy", "minBy", "maxBy", "reduce"):
        ret = ("mod", rng.randint(2, 9))
    elif op == "groupBy":
        ret = ("word",)
    elif op == "for":
        ret = ("none",)
    elif op == "flatMap":
        ret = ("twice",)
    else:
        ret = rng.choice([("same",), ("same",), ("make", rng.choice(STATE_KINDS), rng.randint(1, 9)), ("entry",)])
    effects = []
    listnames = list(spec["kinds"]) + ["log"]
    one = rng.choice(listnames)
    for _ in range(rng.choice([0, 1, 1, 1, 2, 2, 3])):
        choice = rng.choice(["print", "count", "set", "set", "push", "push", "assign", "field", "modlog"])
        target = one if form in ("module", "partial") else rng.choice(listnames)
        if choice == "print":
            effects.append(("print", "t%d" % rng.randint(0, 99)))
        elif choice == "count" and form != "module":
            effects.append(("count",))
        elif choice in ("set", "push"):
            effects.append((choice, target, rng.randint(1, 9)))
        elif choice == "assign" and form != "module" and spec["vars"]:
            effects.append(("assign", rng.choice(spec["vars"]), rng.randint(1, 9)))
        elif choice == "field" and kind == "rec":
            effects.append(("field", rng.randint(1, 9)))
        elif choice == "modlog" and form == "module":
            effects.append(("modlog",))
    if form != "module" and source in spec["vars"] and rng.random() < 0.3:
        effects.append(("assign", source, rng.randint(1, 9)))
    return {"form": form, "effects": effects, "ret": ret}


def effects_step(rng, spec, kind, final, source):
    names = list(spec["kinds"])
    if final:
        choices = ["for", "for", "reduce", "some", "every", "find", "findIndex", "groupBy"]
        if kind == "int":
            choices += ["sum", "min", "max", "indexOf", "minBy", "maxBy"]
        else:
            choices += ["minBy", "maxBy"]
        if kind == "str":
            choices += ["join", "join", "indexOf"]
        if kind == ("pair", "str", "int"):
            choices += ["fromEntries"] * 8
        op = rng.choice(choices)
    else:
        op = rng.choice(["map", "map", "map", "filter", "filter", "flatMap", "sortBy", "take", "drop", "slice",
                         "concat", "spread", "reverse", "zip", "chunk", "unique"])
    step = {"op": op, "name": rng.random() < 0.3}
    if op in ("take", "drop"):
        step["n"] = rng.randint(0, 4)
    elif op == "slice":
        step["a"] = rng.randint(0, 3)
        step["b"] = rng.randint(step["a"], 6)
    elif op in ("concat", "spread"):
        same = [n for n in names if spec["kinds"][n] == kind]
        step["other"] = rng.choice(same or names)
    elif op == "zip":
        step["other"] = rng.choice(names)
    elif op == "chunk":
        step["n"] = rng.randint(1, 3)
    elif op == "indexOf":
        step["n"] = rng.randint(0, 9)
    elif op == "reduce":
        step["init"] = rng.randint(0, 9)
    if op in CALLBACK_STEPS:
        step["call"] = effects_call(rng, spec, kind, op, source)
    return step


def effects_case(rng):
    spec = effects_spec(rng)
    wanted = rng.randint(2, 3)
    for _ in range(wanted):
        source = rng.choice(list(spec["kinds"]) + ["xs"])
        steps, length_wanted = [], rng.randint(1, 4)
        for position in range(length_wanted):
            final = position == length_wanted - 1 and rng.random() < 0.8
            for _ in range(60):
                trial = dict(spec, statements=spec["statements"] + [{"source": source, "steps": steps}])
                kind = effects_kind(trial)
                step = effects_step(rng, spec, kind, final, source)
                trial = dict(spec, statements=spec["statements"] + [{"source": source, "steps": steps + [step]}])
                try:
                    Effects(trial).run()
                except Invalid:
                    continue
                steps.append(step)
                break
        if steps:
            spec["statements"].append({"source": source, "steps": steps})
    if rng.random() < 0.3:
        name = rng.choice(list(spec["kinds"]))
        size = len(spec["state"][name])
        spec["probe"] = {"list": name, "write": rng.random() < 0.4, "direct": rng.random() < 0.7,
                         "args": [rng.randrange(size) if rng.random() < 0.8 else rng.choice([-1, size, size + 3, 100000])
                                  for _ in range(rng.randint(1, 4))]}
    if rng.random() < 0.5:
        for _ in range(40):
            trial = dict(spec, lib=lib_spec(rng))
            try:
                return effects_render(trial)
            except Invalid:
                continue
    return effects_render(spec)


def effects_kind(spec):
    """The element kind the next step of the last statement receives."""
    statement = spec["statements"][-1]
    kind = spec["kinds"][statement["source"]]
    for step in statement["steps"]:
        op = step["op"]
        if op == "map":
            kind = result_kind(step["call"]["ret"], kind)
        elif op == "zip":
            kind = ("pair", kind, spec["kinds"][step["other"]])
        elif op == "chunk":
            kind = ("list", kind)
    return kind


def effects_render(spec):
    program = Effects(spec).run()
    files = program.files()
    return {"spec": spec, "files": files, "code": files["a.lin"], "expect": [(program.world.out, program.fault)]}


def smaller_specs(spec):
    """Specs one simplification away."""
    def edit(change):
        other = copy.deepcopy(spec)
        change(other)
        return other

    for i, statement in enumerate(spec["statements"]):
        if len(spec["statements"]) > 1:
            yield edit(lambda s: s["statements"].pop(i))
        for j, step in enumerate(statement["steps"]):
            if len(statement["steps"]) > 1:
                yield edit(lambda s: s["statements"][i]["steps"].pop(j))
            if step.get("name"):
                yield edit(lambda s: s["statements"][i]["steps"][j].update(name=False))
            call = step.get("call")
            if not call:
                continue
            for k in range(len(call["effects"])):
                yield edit(lambda s: s["statements"][i]["steps"][j]["call"]["effects"].pop(k))
            for form in ("literal", "local"):
                if call["form"] != form and (form == "literal" or call["form"] != "literal"):
                    yield edit(lambda s: s["statements"][i]["steps"][j]["call"].update(form=form))
    if spec["scope"] == "local":
        yield edit(lambda s: s.update(scope="top"))
    if spec.get("probe"):
        yield edit(lambda s: s.pop("probe"))
    if spec.get("lib"):
        yield edit(lambda s: s.pop("lib"))
        calls = spec["lib"]["calls"]
        for i, call in enumerate(calls):
            if len(calls) > 1:
                yield edit(lambda s: s["lib"]["calls"].pop(i))
            if call["then"]:
                yield edit(lambda s: s["lib"]["calls"][i].update(then=None))
            if call["take"] is not None:
                yield edit(lambda s: s["lib"]["calls"][i].update(take=None))
        if len(spec["statements"]) == 1:
            yield edit(lambda s: s.update(statements=[]))
    for name, value in spec["state"].items():
        if len(value) > 1:
            yield edit(lambda s: s["state"][name].pop())
    for name in spec["vars"]:
        yield edit(lambda s: s["vars"].remove(name))


# ---------------------------------------------------------------- writes

# Who sees a write. Values are passed through chains of holders and written through the names that
# come out. A holder gives back the same value, so every name sees every write, except where the
# specification documents a copy. A program may also be refused, or fault naming the copy.

# ---------------------------------------------------------------- proof

PROOF_IMPORTS = """import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { range, for } from "std/iter"
"""

PROOF_SCALARS = [("int",), ("str",), ("bool",), ("null",), ("lit", "a"), ("lit", "b"), ("lit", 1)]


def proof_union(members):
    flat = []
    for m in members:
        for x in (m[1] if m[0] == "union" else (m,)):
            if x not in flat:
                flat.append(x)
    return flat[0] if len(flat) == 1 else ("union", tuple(flat))


class Types:
    """Types as tuples; a record is ("rec", name) with its fields in `fields`."""

    def __init__(self, rng):
        self.rng, self.fields, self.names = rng, {}, {}

    def record(self, fields):
        key = tuple(fields)
        if key not in self.names:
            self.names[key] = "N%d" % len(self.names)
            self.fields[self.names[key]] = key
        return ("rec", self.names[key])

    def scalar(self):
        rng = self.rng
        if rng.random() < 0.3:
            return proof_union(rng.sample(PROOF_SCALARS, 2))
        return rng.choice(PROOF_SCALARS[:4] + PROOF_SCALARS[:2])

    def any(self, depth):
        rng = self.rng
        r = rng.random()
        if depth >= 2 or r < 0.4:
            return self.scalar()
        if r < 0.65:
            return self.record([(f, self.any(depth + 1)) for f in ["f", "g"][:rng.randint(1, 2)]])
        if r < 0.75:
            return ("list", self.any(depth + 1))
        if r < 0.83:
            return ("map", self.any(depth + 1))
        if r < 0.9:
            return ("tup", (self.any(depth + 1), self.any(depth + 1)))
        return proof_union([self.record([("f", self.any(depth + 1))]), ("null",)])

    def text(self, t):
        kind = t[0]
        if kind in ("int", "str", "bool", "null"):
            return {"int": "Int32", "str": "String", "bool": "Boolean", "null": "Null"}[kind]
        if kind == "lit":
            return lin(t[1])
        if kind in ("rec", "ref"):
            return t[1]
        if kind == "list":
            return "(%s)[]" % self.text(t[1])
        if kind == "map":
            return "{ String: %s }" % self.text(t[1])
        if kind == "tup":
            return "[%s]" % ", ".join(self.text(x) for x in t[1])
        return " | ".join(self.text(x) for x in t[1])

    def conforms(self, v, t):
        kind = t[0]
        if kind == "int":
            return type(v) is int
        if kind == "str":
            return isinstance(v, str)
        if kind == "bool":
            return isinstance(v, bool)
        if kind == "null":
            return v is None
        if kind == "lit":
            return type(v) is type(t[1]) and v == t[1]
        if kind == "ref":
            return self.conforms(v, self.refs[t[1]])
        if kind == "rec":
            return isinstance(v, dict) and all(f in v and self.conforms(v[f], x) for f, x in self.fields[t[1]])
        if kind == "list":
            return isinstance(v, list) and all(self.conforms(x, t[1]) for x in v)
        if kind == "map":
            return isinstance(v, dict) and all(self.conforms(x, t[1]) for x in v.values())
        if kind == "tup":
            return isinstance(v, list) and len(v) == len(t[1]) and all(map_all(self.conforms, v, t[1]))
        return any(self.conforms(v, x) for x in t[1])

    def value(self, t, depth=0):
        rng, kind = self.rng, t[0]
        if kind == "int":
            return rng.randint(1, 99)
        if kind == "str":
            return rng.choice(["a", "b", "cc", "ddd"])
        if kind == "bool":
            return rng.random() < 0.5
        if kind == "null":
            return None
        if kind == "lit":
            return t[1]
        if kind == "ref":
            return self.value(self.refs[t[1]], depth + 1)
        if kind == "rec":
            return {f: self.value(x, depth) for f, x in self.fields[t[1]]}
        if kind == "list":
            if t[1][0] == "ref" and depth > 1:
                return []
            return [self.value(t[1], depth) for _ in range(rng.randint(1, 2))]
        if kind == "map":
            if t[1][0] == "ref" and depth > 1:
                return {}
            return {"k": self.value(t[1], depth)}
        if kind == "tup":
            return [self.value(x, depth) for x in t[1]]
        members = t[1]
        if depth > 1 and ("null",) in members:
            return None
        return self.value(rng.choice(members), depth)

    def mutate(self, t, depth=0):
        """A type narrower, wider or overlapping `t` in one place."""
        rng, kind = self.rng, t[0]
        deeper = depth < 3 and rng.random() < 0.75
        if kind == "rec" and (deeper or depth == 0):
            fields = list(self.fields[t[1]])
            open_fields = [i for i, (f, x) in enumerate(fields) if not (f == "t" and x[0] == "lit")]
            if open_fields:
                i = rng.choice(open_fields)
                fields[i] = (fields[i][0], self.mutate(fields[i][1], depth + 1))
                return self.record(fields)
        if kind in ("list", "map") and deeper:
            return (kind, self.mutate(t[1], depth + 1))
        if kind == "tup" and deeper:
            i = rng.randrange(len(t[1]))
            return ("tup", tuple(self.mutate(x, depth + 1) if j == i else x for j, x in enumerate(t[1])))
        if kind == "union":
            members = list(t[1])
            r = rng.random()
            if r < 0.3:
                members.remove(rng.choice(members))
                return proof_union(members)
            if r < 0.45:
                members[rng.randrange(len(members))] = rng.choice(PROOF_SCALARS)
                return proof_union(members)
            if r < 0.85:
                i = rng.randrange(len(members))
                members[i] = self.mutate(members[i], depth + 1)
                return proof_union(members)
        if kind == "ref":
            options = self.refs[t[1]][1] if self.refs[t[1]][0] == "union" else []
            if options and rng.random() < 0.6:
                return self.mutate(proof_union(options), depth + 1) if rng.random() < 0.5 else rng.choice(options)
        if kind == "str" and rng.random() < 0.6:
            return ("lit", rng.choice("ab"))
        return proof_union([t, rng.choice(PROOF_SCALARS[:4])])


def map_all(f, a, b):
    return [f(x, y) for x, y in zip(a, b)]


def proof_case(rng):
    types = Types(rng)
    types.refs = {}
    shape = rng.choice(["tagged", "tagged", "untagged", "recursive", "selfrec"])
    members = []
    listed = False
    if shape == "selfrec":
        me = ("ref", "S")
        link = rng.choice([("list", me), proof_union([me, ("null",)]), ("map", me),
                           proof_union([("list", me), ("int",)]), proof_union([me, ("str",), ("null",)])])
        listed = link[0] == "list" or link[0] == "union" and any(x[0] == "list" for x in link[1])
        types.fields["S"] = (("t", ("lit", "s")), ("f", types.scalar()), ("k", link))
        types.refs["S"] = ("rec", "S")
        members = [("rec", "S"), rng.choice([types.record([("t", ("lit", "q"))]), ("null",),
                                             types.record([("t", ("lit", "q")), ("f", types.any(1))])])]
    elif shape == "recursive":
        tail = proof_union([("ref", "U"), ("null",)])
        p = types.record([("t", ("lit", "p")), ("k", tail)])
        q = types.record([("t", ("lit", "q")), ("z", rng.choice([("int",), ("str",), types.any(1)]))])
        members = [p, q]
        types.refs["U"] = ("union", (p, q))
    elif shape == "tagged":
        for tag in "pqr"[:rng.randint(2, 3)]:
            fields = [("t", ("lit", tag))]
            fields += [(f, types.any(1)) for f in ["f", "g"][:rng.randint(1, 2)]]
            members.append(types.record(fields))
        if rng.random() < 0.2:
            members.append(("null",))
    else:
        while len(members) < rng.randint(2, 3):
            m = rng.choice([types.record([("f", types.any(1))]),
                            types.record([("f", types.any(1)), ("g", types.any(1))]),
                            ("list", types.any(1)), ("map", types.any(1)), types.scalar(),
                            ("tup", (types.any(1), types.any(1)))])
            kinds = {x[0] for x in members}
            if {m[0], "list"} <= kinds | {m[0]} and m[0] == "tup" or m[0] == "list" and "tup" in kinds:
                continue
            for x in (m[1] if m[0] == "union" else (m,)):
                if x not in members:
                    members.append(x)
    union = proof_union(members)
    member = rng.choice(members)
    storage = member
    value = types.value(member)

    def tested_type():
        r = rng.random()
        if r < 0.15:
            return member
        if r < 0.25:
            return proof_union(rng.sample(members, min(2, len(members))))
        t = types.mutate(member)
        return types.mutate(t) if rng.random() < 0.25 else t

    tested = tested_type()
    if rng.random() < 0.6:
        for _ in range(8):
            candidate = types.value(member)
            if types.conforms(candidate, tested) == (rng.random() < 0.5):
                value = candidate
                break

    named = {}

    def name_of(t):
        if t[0] in ("int", "str", "bool", "null", "lit", "rec"):
            return types.text(t)
        if shape == "recursive" and t == types.refs["U"]:
            return "U"
        if t not in named:
            named[t] = "T%d" % len(named)
        return named[t]

    form = rng.choice(["if", "not", "return", "return-true", "and", "or", "match", "arms", "arms-all",
                       "callback", "generic"])
    arms = [tested]
    if form == "arms":
        arms.append(tested_type())
    if form == "arms-all":
        arms += rng.sample(members, len(members))
    elif form.startswith("arms") or form == "match":
        arms.append(None)
    else:
        arms.append(None)
    if len(arms) > 1 and arms[-1] is None and form not in ("match", "arms"):
        arms = [tested, None]
    dynamic = form != "arms-all" and rng.random() < 0.2
    u_name = "AnyVal" if dynamic else name_of(union)
    if dynamic:
        union = ("any",)
    arm_names = [None if a is None else name_of(a) for a in arms]
    subject = "x" if form == "generic" else "u"

    def taken_arm():
        for i, a in enumerate(arms):
            if a is None or types.conforms(value, a):
                return i
        return None

    probes = {}

    def paths(t, v, expr, steps):
        kind = t[0]
        if kind == "ref" and types.refs[t[1]][0] == "rec" and len(steps) < 3 and isinstance(v, dict):
            yield from paths(types.refs[t[1]], v, expr, steps)
        elif kind == "rec":
            for f, x in types.fields[t[1]]:
                yield from paths(x, v.get(f) if isinstance(v, dict) else None, '%s["%s"]' % (expr, f), steps + (f,))
        elif kind == "list" and len(steps) < 3:
            for i in range(len(v) if isinstance(v, list) else 1):
                yield from paths(t[1], v[i] if isinstance(v, list) and i < len(v) else None,
                                 "%s[%d]" % (expr, i), steps + (i,))
        elif kind == "tup":
            for i, x in enumerate(t[1]):
                yield from paths(x, v[i] if isinstance(v, list) and i < len(v) else None,
                                 "%s[%d]" % (expr, i), steps + (i,))
        elif kind == "map":
            yield proof_union([t[1], ("null",)]), (v.get("k") if isinstance(v, dict) else None), \
                '%s["k"]' % expr, steps + ("k",)
        else:
            yield t, v, expr, steps

    def storage_at(steps):
        t = storage
        for step in steps:
            options = []
            stack = [t]
            while stack:
                x = stack.pop()
                if x[0] == "union":
                    stack += x[1]
                elif x[0] == "ref":
                    stack.append(types.refs[x[1]])
                else:
                    options.append(x)
            found = None
            for x in options:
                if x[0] == "rec":
                    found = dict(types.fields[x[1]]).get(step, found)
                elif x[0] in ("list", "map"):
                    found = x[1]
                elif x[0] == "tup" and isinstance(step, int) and step < len(x[1]):
                    found = x[1][step]
            if found is None:
                return None
            t = found
        return t

    claimed = []
    for t in [a for a in arms if a is not None] + [tested] + ([] if dynamic else [union]) + members:
        if t not in claimed and t[0] not in ("null", "lit"):
            claimed.append(t)
    for i, a in enumerate(arms):
        for j, claim in enumerate(claimed):
            key = "%d_%d" % (i, j)
            conforming = types.conforms(value, claim)
            # An AnyVal converts to other types, checked when run, so accepting one claims nothing.
            if dynamic and not conforming:
                continue
            lines = ["val c%s: %s = %s" % (key, name_of(claim), subject)]
            output = []
            if conforming:
                for n, (t, v, expr, steps) in enumerate(paths(claim, value, "c%s" % key, ())):
                    if n == 8:
                        break
                    leaf = "p%s_%d" % (key, n)
                    lines.append("val %s: %s = %s" % (leaf, types.text(t), expr))
                    if t == ("int",):
                        lines.append("print(toString(%s + 1))" % leaf)
                        output.append(str(v + 1))
                    elif t == ("str",):
                        lines.append("print(toString(length(%s)))" % leaf)
                        output.append(str(len(v)))
                    else:
                        lines.append("print(toString(%s))" % leaf)
                        output.append(show(v))
            probes[key] = {"arm": i, "lines": lines, "out": output, "claim": claim, "sound": conforming}
        if a is not None and types.conforms(value, a):
            for n, (t, v, expr, steps) in enumerate(paths(a, value, subject, ())):
                if n == 4 or not steps:
                    break
                leaf = "r%d_%d" % (i, n)
                printed = str(len(v)) if t == ("str",) else str(v + 1) if t == ("int",) else show(v)
                using = {"str": "length(%s)", "int": "%s + 1"}.get(t[0], "%s") % leaf
                probes[leaf] = {"arm": i, "claim": a, "sound": True, "out": [printed],
                                "lines": ["val %s: %s = %s" % (leaf, types.text(t), expr),
                                          "print(toString(%s))" % using]}
            targets = [p for p in paths(a, value, subject, ()) if p[3]]
            if targets:
                t, v, expr, steps = rng.choice(targets)
                new = types.value(t, 1)
                after = copy.deepcopy(value)
                node = after
                for step in steps[:-1]:
                    node = node[step]
                node[steps[-1]] = new
                stored = storage_at(steps)
                probes["d%d" % i] = {"arm": i, "claim": a, "sound": True, "out": [],
                                     "write": (show(after), stored is not None and types.conforms(new, stored), True,
                                               show(value)),
                                     "lines": ["%s = %s" % (expr, lin(new)), "print(toString(%s))" % subject]}
        # One write through a claimed name, then the original.
        options = [c for c in claimed if types.conforms(value, c)]
        rng.shuffle(options)
        for j, claim in enumerate(options[:2]):
            targets = [p for p in paths(claim, value, "w%d_%d" % (i, j), ()) if p[3]]
            if not targets:
                continue
            t, v, expr, steps = rng.choice(targets)
            new = types.value(t, 1)
            after = copy.deepcopy(value)
            node = after
            for step in steps[:-1]:
                node = node[step]
            node[steps[-1]] = new
            stored = storage_at(steps)
            holds = stored is not None and types.conforms(new, stored)
            key = "w%d_%d" % (i, j)
            # An annotation of some other type than the member's or the union's takes a copy of its own.
            exact = claim == storage or claim == union
            probes[key] = {"arm": i, "claim": claim, "sound": True, "write": (show(after), holds, exact, show(value)),
                           "lines": ["val w%d_%d: %s = %s" % (i, j, name_of(claim), subject),
                                     "%s = %s" % (expr, lin(new)), "print(toString(%s))" % subject],
                           "out": []}

    order = sorted(probes, key=lambda k: (probes[k]["arm"], "write" in probes[k]))
    writes = [k for k in order if "write" in probes[k]]
    # A write is last in its branch, and only one per program: the lines after a write expect the old value.
    chosen = {}
    for k in writes:
        chosen.setdefault(probes[k]["arm"], []).append(k)
    for keys in chosen.values():
        for k in keys[1:]:
            if rng.random() < 0.5:
                keys[0], k = k, keys[0]
    single = {keys[0] for keys in chosen.values()}
    order = [k for k in order if "write" not in probes[k] or k in single]

    def build(keep):
        taken = taken_arm()
        unsound = []
        out, fault = ["A%d" % taken] if taken is not None else [], False

        def body(i, indent):
            lines = ['print("A%d")' % i]
            for k in keep:
                if probes[k]["arm"] == i:
                    lines += ["%s //@%s" % (l, k) for l in probes[k]["lines"]]
            return "\n".join(indent + l for l in lines)

        for k in keep:
            probe = probes[k]
            if probe["arm"] != taken:
                continue
            if not probe["sound"]:
                unsound.append("val %s = %s" % (name_of(probe["claim"]), show(value)))
            elif "write" not in probe:
                out.extend(probe["out"])
        outcomes = [(out, False)]
        written = [probes[k] for k in keep if probes[k]["arm"] == taken and "write" in probes[k]]
        if written:
            after, holds, exact, before = written[0]["write"]
            outcomes = [(out + [after], False)] if holds else [(out, True)]
            if not exact:
                outcomes.append((out + [before], False))
        decls = ["type %s = { %s }" % (name, ", ".join('"%s": %s' % (f, types.text(x)) for f, x in fields))
                 for name, fields in types.fields.items()]
        if shape == "recursive":
            decls.append("type U = %s" % " | ".join(types.text(x) for x in members))
        decls += ["type %s = %s" % (n, types.text(t)) for t, n in named.items()]
        t0 = arm_names[0]
        test = "%s is %s" % (subject, t0)
        lines = []
        if form in ("match", "arms", "arms-all"):
            lines.append("match %s" % subject)
            for i, a in enumerate(arm_names):
                lines.append("  %s =>" % ("else" if a is None else "is " + a))
                lines.append(body(i, "    "))
        elif form == "return":
            lines += ["if !(%s) then" % test, body(1, "  "), "  return null", body(0, "")]
        elif form == "return-true":
            lines += ["if %s then" % test, body(0, "  "), "  return null", body(1, "")]
        else:
            condition, first, second = {
                "not": ("!(%s)" % test, 1, 0),
                "and": ("%s && length(\"y\") == 1" % test, 0, 1),
                "or": ("%s || length(\"y\") == 2" % test, 0, 1),
            }.get(form, (test, 0, 1))
            lines += ["if %s then" % condition, body(first, "  "), "else", body(second, "  ")]
        inner = "\n".join("  " + l for line in lines for l in line.split("\n"))
        if form == "callback":
            run = ("val f = (u: %s): Null =>\n  range(0, 1).for(z =>\n%s\n    return null\n  )\n  return null\nf(v)"
                   % (u_name, "\n".join("  " + l for l in inner.split("\n"))))
        elif form == "generic":
            run = "val f = <X>(x: X): Null =>\n%s\n  return null\nval g = (u: %s): Null => f(u)\ng(v)" % (inner, u_name)
        else:
            run = "val f = (u: %s): Null =>\n%s\n  return null\nf(v)" % (u_name, inner)
        start = "val s: %s = %s\nval v: %s = s" % (name_of(member), lin(value), u_name)
        if dynamic:
            start = "val s: %s = %s\nval v: AnyVal = s" % (name_of(member), lin(value))
        if decls_needed := ["type %s = %s" % (n, types.text(t)) for t, n in named.items()]:
            decls = [d for d in decls if d not in decls_needed] + decls_needed
        text = PROOF_IMPORTS + "\n".join(decls) + "\n" + start + "\n" + run + "\n"
        return text, outcomes, unsound

    def known(keep):
        taken = taken_arm()
        strays = [k for k in keep if probes[k]["arm"] == taken and "write" in probes[k] and not probes[k]["write"][1]]
        return ["#1258"] if listed and strays else []

    return {"known": known, "probe": order, "build": build, "form": form, "taken": lambda key: probes[key]["arm"] == taken_arm()}


# ---------------------------------------------------------------- windows

WINDOW_IMPORTS = """import { print } from "std/io"
import { toString } from "std/string"
import { range, map, filter, reduce, for, some, every, sliding, find, findMap, flatMap, takeWhile, dropWhile, take, drop, dedup, intersperse, pairwise, zipWith, concat } from "std/iter"
import { push, length, sum, product, chunk, findIndex, findLast, findLastIndex, slice, unique, zip, reverse, sortBy, sort, at, append, prepend, indexOf, partition, countBy, groupBy, min, max, minBy, maxBy } from "std/array"
import { async, await } from "std/async"
"""


class Outside(Exception):
    """A window index out of its range."""


def distinct(items, key):
    """The first item of each key, in order."""
    seen, out = [], []
    for x in items:
        if key(x) not in seen:
            seen.append(key(x))
            out.append(x)
    return out


def grouped(items, key):
    out = {}
    for x in items:
        out.setdefault(key(x), []).append(x)
    return out


def while_true(items, f):
    out = 0
    while out < len(items) and f(items[out]):
        out += 1
    return out


def combinators(elem, pred, holds, k):
    """name -> (expression over the window `w`, its value)."""
    s = show
    first = lambda w: next((x for x in w if holds(x)), None)
    index = lambda w: next((i for i, x in enumerate(w) if holds(x)), -1)
    last = lambda w: next((i for i in range(len(w) - 1, -1, -1) if holds(w[i])), -1)
    table = {
        "mapi": ('w.map((x, i) => "${i}${toString(x)}")', lambda w: ["%d%s" % (i, s(x)) for i, x in enumerate(w)]),
        "filteri": ("w.filter((x, i) => i %% 2 == %d)" % (k % 2), lambda w: w[abs(k) % 2::2]),
        "find": ("w.find(x => %s)" % pred, first),
        "findIndex": ("w.findIndex(x => %s)" % pred, index),
        "findLast": ("w.findLast(x => %s)" % pred, lambda w: None if last(w) < 0 else w[last(w)]),
        "findLastIndex": ("w.findLastIndex(x => %s)" % pred, last),
        "findMap": ("w.findMap(x => if %s then toString(x) else null)" % pred,
                    lambda w: None if first(w) is None else s(first(w))),
        "flatMap": ("w.flatMap(x => [x, x])", lambda w: [x for x in w for _ in range(2)]),
        "takeWhile": ("w.takeWhile(x => %s)" % pred, lambda w: w[:while_true(w, holds)]),
        "dropWhile": ("w.dropWhile(x => %s)" % pred, lambda w: w[while_true(w, holds):]),
        "take": ("w.take(%d)" % abs(k), lambda w: w[:abs(k)]),
        "drop": ("w.drop(%d)" % abs(k), lambda w: w[abs(k):]),
        "slice": ("w.slice(%d)" % min(abs(k), 1), lambda w: w[min(abs(k), 1):]),
        "dedup": ("w.dedup()", lambda w: [x for i, x in enumerate(w) if i == 0 or w[i - 1] != x]),
        "unique": ("w.unique()", lambda w: distinct(w, lambda x: x)),
        "intersperse": ("w.intersperse(w[0])", lambda w: [y for i, x in enumerate(w) for y in ([w[0], x] if i else [x])]),
        "pairwise": ("w.pairwise()", lambda w: [[a, b] for a, b in zip(w, w[1:])]),
        "sliding": ("w.sliding(2)", lambda w: [w[i:i + 2] for i in range(len(w) - 1)]),
        "chunk": ("w.chunk(2)", lambda w: [w[i:i + 2] for i in range(0, len(w), 2)]),
        "chunkMap": ("w.chunk(2).map(c => length(c))", lambda w: [len(w[i:i + 2]) for i in range(0, len(w), 2)]),
        "slidingMap": ("w.sliding(2).map(c => toString(c))", lambda w: [s(w[i:i + 2]) for i in range(len(w) - 1)]),
        "mapInner": ('w.map(x => w.map(y => "${toString(x)}${toString(y)}"))',
                     lambda w: [[s(x) + s(y) for y in w] for x in w]),
        "zip": ("w.zip(w.reverse())", lambda w: [[a, b] for a, b in zip(w, w[::-1])]),
        "zipWith": ('w.zipWith(w.drop(1), (a, b) => "${toString(a)}${toString(b)}")',
                    lambda w: [s(a) + s(b) for a, b in zip(w, w[1:])]),
        "concat": ("w.concat(w)", lambda w: w + w),
        "reverse": ("w.reverse()", lambda w: w[::-1]),
        "sortBy": ("w.sortBy(x => toString(x))", lambda w: sorted(w, key=s)),
        "at": ("w.at(%d)" % k, lambda w: w[k] if -len(w) <= k < len(w) else None),
        "append": ("w.append(w[0])", lambda w: w + [w[0]]),
        "prepend": ("w.prepend(w[0])", lambda w: [w[0]] + w),
        "indexOf": ("w.indexOf(w[length(w) - 1])", lambda w: w.index(w[-1])),
        "partition": ("w.partition(x => %s)" % pred,
                      lambda w: [[x for x in w if holds(x)], [x for x in w if not holds(x)]]),
        "countBy": ("w.countBy(x => toString(x))", lambda w: {key: len(v) for key, v in grouped(w, s).items()}),
        "groupBy": ("w.groupBy(x => toString(x))", lambda w: grouped(w, s)),
        "reducei": ('w.reduce("", (a, x, i) => "${a};${i}${toString(x)}")',
                    lambda w: "".join(";%d%s" % (i, s(x)) for i, x in enumerate(w))),
    }
    if elem in ("Int32", "Int64", "Float64", "String"):
        table["min"], table["max"] = ("w.min()", min), ("w.max()", max)
    if elem in ("Int32", "R"):
        field, get = ('x["n"]', lambda x: x["n"]) if elem == "R" else ("x", lambda x: x)
        table["minBy"] = ("w.minBy(x => %s)" % field, lambda w: min(w, key=get))
        table["maxBy"] = ("w.maxBy(x => %s)" % field, lambda w: max(w, key=get))
    if elem == "Int32":
        table["sort"] = ("w.sort((a, b) => a - b)", sorted)
    return table


def window_case(rng):
    elem = rng.choice(["Int32", "Int64", "String", "Float64", "R", "Int32 | String"])
    dynamic = elem in ("Int32", "R") and rng.random() < 0.3
    fresh_value = {
        "Int32": lambda: rng.randint(1, 9), "Int64": lambda: rng.randint(1, 9),
        "String": lambda: rng.choice(["a", "bb", "ccc", "d"]),
        "Float64": lambda: rng.choice([0.5, 1.0, 1.5, 2.0]),
        "R": lambda: {"n": rng.randint(1, 9), "s": rng.choice("xy")},
        "Int32 | String": lambda: rng.choice([1, 2, "a", "bb"]),
    }[elem]
    suffix = {"Int64": "i64"}.get(elem, "")

    def literal(v):
        return lin(v) + suffix

    source = [fresh_value() for _ in range(rng.choice([0, 1, 2, 3, 4, 5, 7]))]
    length_ = len(source)
    size = rng.choice([-2, 0, 1, 2, 2, 3, 3, length_, length_ + 1, 2147483647])
    how = rng.choice(["chunk", "sliding"])

    def windows(xs):
        width = max(1, size)
        if how == "chunk":
            return [xs[i:i + width] for i in range(0, len(xs), width)]
        return [xs[i:i + width] for i in range(len(xs) - width + 1)]

    text_of = show
    pred, holds = {
        "Int32": ("x % 2 == 0", lambda x: x % 2 == 0), "Int64": ("x % 2i64 == 0i64", lambda x: x % 2 == 0),
        "String": ('x != "a"', lambda x: x != "a"), "Float64": ("x > 1.0", lambda x: x > 1.0),
        "R": ('x["n"] % 2 == 0', lambda x: x["n"] % 2 == 0),
        "Int32 | String": ('toString(x) != "1"', lambda x: text_of(x) != "1"),
    }[elem]

    def concat(w):
        return "".join(";" + text_of(x) for x in w)

    def at(w, k):
        if not 0 <= k < len(w):
            raise Outside()
        return w[k]

    def body():
        """(statements, result expression, its value for a window)"""
        k = rng.choice([-1, 0, 0, 0, 1, 1, 2, 3])
        choices = ["index", "length", "reduce", "some", "every", "map", "filter", "window", "captured", "written", "for"]
        if elem in ("Int32", "Int64", "Float64"):
            choices += ["sum", "product", "sum"]
        table = combinators(elem, pred, holds, k)
        kind = rng.choice(choices + sorted(table))
        if kind in table and (kind not in choices or rng.random() < 0.5):
            expression, value = table[kind]
            return [], expression, value
        if kind == "index":
            return ["val k: Int32 = %d" % k], "w[k]", lambda w: at(w, k)
        if kind == "length":
            return [], "length(w)", len
        if kind == "reduce":
            return [], 'w.reduce("", (a, x) => "${a};${toString(x)}")', concat
        if kind in ("some", "every"):
            f = any if kind == "some" else all
            return [], "w.%s(x => %s)" % (kind, pred), lambda w: f(holds(x) for x in w)
        if kind == "map":
            return [], "w.map(x => toString(x))", lambda w: [text_of(x) for x in w]
        if kind == "filter":
            return [], "w.filter(x => %s)" % pred, lambda w: [x for x in w if holds(x)]
        if kind == "window":
            return [], "w", list
        if kind == "captured":
            return ["val k: Int32 = %d" % k, "val g = () => w[k]"], "g()", lambda w: at(w, k)
        if kind == "written":
            new = fresh_value()

            def written(w):
                at(w, k)
                return w[:k] + [new] + w[k + 1:]
            return ["val k: Int32 = %d" % k, "w[k] = %s" % literal(new)], "w", written
        if kind == "for":
            return ['var c = ""', 'w.for(x => c = "${c};${toString(x)}")'], "c", concat
        if kind == "sum":
            zero = 0.0 if elem == "Float64" else 0
            return [], "sum(w)", lambda w: sum(w, zero)

        def times(w):
            total = 1.0 if elem == "Float64" else 1
            for x in w:
                total *= x
            return total
        return [], "product(w)", times

    statements, result, value = body()
    step = rng.choice(["map", "map", "for", "for", "reduce", "some", "every", "async"])
    effect = rng.choice(["", "", "", "log", "reassign"]) if step == "for" else ""
    bool_body = step in ("some", "every")
    if bool_body:
        threshold = rng.randint(0, 3)
        result, value = 'length("${toString(%s)}") > %d' % (result, threshold), \
            (lambda inner, t: lambda w: len(show(inner(w))) > t)(value, threshold)

    def callback(params, extra, last):
        lines = extra + statements
        if not lines:
            return "%s => %s" % (params, last)
        return "%s =>\n%s\n    return %s\n  " % (params, "\n".join("    " + l for l in lines), last)

    def run(receiver):
        if step in ("map", "async"):
            return "print(toString(%s.map(%s)))" % (receiver, callback("w", [], result))
        if step == "for":
            before = {"": [], "log": ["push(log, length(w))"], "reassign": ["xs = []"]}[effect]
            lines = before + statements + ["print(toString(%s))" % result, "return null"]
            return "%s.for(w =>\n%s\n  )" % (receiver, "\n".join("    " + l for l in lines))
        if step == "reduce":
            return 'print(%s.reduce("", %s))' % (receiver, callback("(z, w)", [], '"${z}|${toString(%s)}"' % result))
        return "print(toString(%s.%s(%s)))" % (receiver, step, callback("w", [], result))

    def model():
        ws, out = windows(source), []
        try:
            if step in ("map", "async"):
                out.append(show([value(w) for w in ws]))
            elif step == "for":
                for w in ws:
                    out.append(show(value(w)))
            elif step == "reduce":
                acc = ""
                for w in ws:
                    acc += "|" + show(value(w))
                out.append(acc)
            else:
                out.append(show((any if step == "some" else all)(value(w) for w in ws)))
        except Outside:
            return out, True
        return out, False

    out, fault = model()
    call = "xs.%s(n)" % how
    forms = {"place": [run(call)], "bound": ["val ws = %s" % call, run("ws")]}
    if step == "async":
        if effect or "var c" in "".join(statements):
            step_form = None
        forms = {name: ["val r = await(async(() =>\n%s\n  return %s\n))" % (
            "\n".join("  " + l for l in ([] if name == "place" else ["val ws = %s" % call])),
            "%s.map(%s)" % (call if name == "place" else "ws", callback("w", [], result))),
            'print(if r is Error then "error" else toString(r))'] for name in forms}
        if fault:
            out, fault = ["error"], False
    if fault:
        order = [rng.choice(["place", "place", "bound"])]
    else:
        order = ["place", "bound"]
        rng.shuffle(order)
    lines, expect = [], []
    for index, name in enumerate(order):
        declare = "var" if effect == "reassign" else "val"
        inner = []
        if dynamic:
            inner += ["val raw: AnyVal = [%s]" % ", ".join(literal(v) for v in source), "%s xs: %s[] = raw" % (declare, elem)]
        else:
            inner += ["%s xs: (%s)[] = [%s]" % (declare, elem, ", ".join(literal(v) for v in source))]
        inner += ["val log: Int32[] = []", "val n: Int32 = %d" % size] + forms[name]
        expected = list(out)
        if effect == "log":
            inner.append("print(toString(log))")
            if not fault:
                expected.append(show([len(w) for w in windows(source)]))
        elif effect == "reassign":
            inner.append("print(toString(length(xs)))")
            if not fault:
                expected.append(str(0 if windows(source) else len(source)))
        expect += expected
        flat = "\n".join("  " + l for line in inner for l in line.split("\n"))
        lines.append("val run%d = (): Null =>\n%s\n  return null\nrun%d()" % (index, flat, index))
    decls = 'type R = { "n": Int32, "s": String }\n'
    return {"code": WINDOW_IMPORTS + decls + "\n".join(lines) + "\n", "expect": [(expect, fault)], "faults_ok": True}


# ---------------------------------------------------------------- fields

FIELD_IMPORTS = """import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, filter, reduce, find, some } from "std/iter"
import { push, set, length, sortBy, reverse } from "std/array"
import { async, await } from "std/async"
"""

FIELD_DECLS = """type N = { "n": Int32 }
type C = { "t": "c", "n": Int32 }
type Q = { "t": "q", "s": String }
"""


def field_kind(rng):
    """(type of the field, a new value for it, whether writing its record copies it)."""
    text = lambda: rng.choice(["a", "bb", "a longer string that lives on the heap %d" % rng.randint(0, 9)])
    num = lambda: rng.randint(0, 99)
    ints = lambda: [num() for _ in range(rng.randint(0, 3))]
    node = lambda: {"n": num()}
    table = lambda: {k: num() for k in "kj"[:rng.randint(1, 2)]}
    tagged = lambda: {"t": "c", "n": num()} if rng.random() < 0.5 else {"t": "q", "s": text()}
    pick = lambda *makers: lambda: rng.choice(makers)()
    null = lambda: None
    return rng.choice([
        ("Int32 | String", pick(num, text), False),
        ("Float64 | Null", pick(lambda: rng.choice([0.5, 1.5, 2.0]), null), False),
        ("Boolean | String | Null", pick(lambda: rng.random() < 0.5, text, null), False),
        ("Int32[] | Null", pick(ints, ints, null), False),
        ("String[] | Int32", pick(lambda: [text() for _ in range(rng.randint(0, 2))], num), False),
        ("N | Null", pick(node, node, null), False),
        ("N | String", pick(node, text), False),
        ("{ String: Int32 } | Null", pick(table, table, null), False),
        ("C | Q", tagged, True),
        ("C | Q | Null", pick(tagged, tagged, null), True),
        ("(Int32 | String)[] | N | Null", pick(lambda: [rng.choice([num(), text()]) for _ in range(rng.randint(0, 3))],
                                               node, null), False),
        ("Int32[][] | String", pick(lambda: [ints() for _ in range(rng.randint(1, 2))], text), False),
    ])


class Fault(Exception):
    pass


class FieldOp:
    def __init__(self, lines, run, known=None):
        self.lines, self.run, self.known = lines, run, known


def field_ops(rng, ftype, new, copies, size, reassignable):
    ops = []
    fresh = [0]

    def name(prefix):
        fresh[0] += 1
        return "%s%d" % (prefix, fresh[0])

    def stored(v):
        return copy.deepcopy(v)

    def record(env, rid, v):
        return {"id": rid, "f": stored(v)}

    def keep(env, label, value):
        env["kept"].append((label, value))

    def overwrite(i):
        """Code that replaces what element `i` holds, or the element, and its effect."""
        v = new()
        how = rng.choice(["field", "alias", "element", "set", "other", "reverse", "none"] +
                         (["list"] if reassignable else []))
        a = name("al")
        if how == "field":
            return ['rs[%d]["f"] = %s' % (i, lin(v))], lambda env: env["rs"][i].__setitem__("f", stored(v))
        if how == "alias":
            return (['val %s = rs[%d]' % (a, i), '%s["f"] = %s' % (a, lin(v))],
                    lambda env: env["rs"][i].__setitem__("f", stored(v)))
        if how == "element":
            return ['rs[%d] = { "id": %d, "f": %s }' % (i, i + 10, lin(v))], \
                lambda env: env["rs"].__setitem__(i, record(env, i + 10, v))
        if how == "set":
            return ['set(rs, %d, { "id": %d, "f": %s })' % (i, i + 10, lin(v))], \
                lambda env: env["rs"].__setitem__(i, record(env, i + 10, v))
        if how == "other":
            return ['val %s: R[] = rs' % a, '%s[%d] = { "id": %d, "f": %s }' % (a, i, i + 20, lin(v))], \
                lambda env: env["rs"].__setitem__(i, record(env, i + 20, v))
        if how == "list":
            return ['rs = [{ "id": 90, "f": %s }, { "id": 91, "f": %s }, { "id": 92, "f": %s }, { "id": 93, "f": %s }, { "id": 94, "f": %s }]'
                    % ((lin(v),) * 5)], lambda env: env.__setitem__("rs", [record(env, 90 + k, v) for k in range(5)])
        if how == "reverse":
            return ['val %s = reverse(rs)' % a, 'rs[%d]["f"] = %s' % (i, lin(v)), 'print(toString(%s[0]["f"]))' % a], \
                lambda env: (env["rs"].__setitem__(i, env["rs"][i]), mutate_reverse(env, i, v))
        return [], lambda env: None

    def mutate_reverse(env, i, v):
        first = env["rs"][-1]
        env["rs"][i]["f"] = stored(v)
        env["out"].append(show(first["f"]))

    for _ in range(rng.randint(2, 5)):
        i = rng.randrange(size)
        how = rng.choice(["val", "var", "push", "return", "capture", "pass", "for", "map", "filter", "reduce", "find",
                          "some", "sortBy", "during", "during", "during", "inside"])
        k = name("k")
        write, apply = overwrite(i)
        if how in ("val", "var"):
            lines = ['%s %s = rs[%d]["f"]' % (how, k, i)] + write
            run = lambda env, i=i, k=k, apply=apply: (keep(env, k, env["rs"][i]["f"]), apply(env))
        elif how == "push":
            lines = ['val %s: (%s)[] = []' % (k, ftype), 'push(%s, rs[%d]["f"])' % (k, i)] + write
            run = lambda env, i=i, k=k, apply=apply: (keep(env, k, [env["rs"][i]["f"]]), apply(env))
        elif how == "return":
            g = name("g")
            lines = ['val %s = (): %s => rs[%d]["f"]' % (g, ftype, i), 'val %s = %s()' % (k, g)] + write
            run = lambda env, i=i, k=k, apply=apply: (keep(env, k, env["rs"][i]["f"]), apply(env))
        elif how == "capture":
            g = name("g")
            lines = ['val %s = rs[%d]["f"]' % (g, i), 'val c%s = () => %s' % (k, g)] + write + ['val %s = c%s()' % (k, k)]
            run = lambda env, i=i, k=k, apply=apply: (keep(env, k, env["rs"][i]["f"]), apply(env))
        elif how == "pass":
            g = name("g")
            body = "\n".join("  " + l for l in write + ["return v"])
            lines = ['val %s = (v: %s): %s =>\n%s' % (g, ftype, ftype, body), 'val %s = %s(rs[%d]["f"])' % (k, g, i)]
            run = lambda env, i=i, k=k, apply=apply: (keep(env, k, env["rs"][i]["f"]), apply(env))
        elif how == "for":
            lines = ['val %s: (%s)[] = []' % (k, ftype), 'rs.for(x => push(%s, x["f"]))' % k] + write
            run = lambda env, k=k, apply=apply: (keep(env, k, [r["f"] for r in env["rs"]]), apply(env))
        elif how == "map":
            lines = ['val %s = rs.map(x => x["f"])' % k] + write
            run = lambda env, k=k, apply=apply: (keep(env, k, [r["f"] for r in env["rs"]]), apply(env))
        elif how == "filter":
            limit = rng.randrange(size)
            lines = ['val %s = rs.filter(x => x["id"] > %d).map(x => x["f"])' % (k, limit)] + write
            run = lambda env, k=k, apply=apply, limit=limit: (
                keep(env, k, [r["f"] for r in env["rs"] if r["id"] > limit]), apply(env))
        elif how == "reduce":
            init = new()
            lines = ['val i%s: %s = %s' % (k, ftype, lin(init)), 'val %s = rs.reduce(i%s, (a, x) => x["f"])' % (k, k)] + write
            run = lambda env, k=k, apply=apply, init=init: (
                keep(env, k, env["rs"][-1]["f"] if env["rs"] else init), apply(env))
        elif how == "find":
            lines = ['val h%s = rs.find(x => x["id"] == %d)' % (k, i),
                     'var %s: %s = %s' % (k, ftype, lin(new())), 'if h%s != null then %s = h%s["f"]' % (k, k, k)] + write
            default = lines[1].split(" = ", 1)[1]

            def run(env, i=i, k=k, apply=apply, default=default):
                found = [r for r in env["rs"] if r["id"] == i]
                value = found[0]["f"] if found else parsed(default)
                keep(env, k, value)
                apply(env)
        elif how == "some":
            lines = ['val %s: (%s)[] = []' % (k, ftype),
                     'print(toString(rs.some(x =>\n  val v = x["f"]\n  push(%s, v)\n  return x["id"] == %d\n)))' % (k, i)] + write

            def run(env, i=i, k=k, apply=apply):
                seen, hit = [], False
                for r in env["rs"]:
                    seen.append(r["f"])
                    if r["id"] == i:
                        hit = True
                        break
                env["out"].append(show(hit))
                keep(env, k, seen)
                apply(env)
        elif how == "sortBy":
            lines = ['val s%s = rs.sortBy(x => 0 - x["id"])' % k, 'val %s = s%s[0]["f"]' % (k, k)] + write + \
                ['print(toString(s%s[0]["f"]))' % k]

            def run(env, k=k, apply=apply):
                top = sorted(env["rs"], key=lambda r: -r["id"])[0]
                keep(env, k, top["f"])
                apply(env)
                env["out"].append(show(top["f"]))
        elif how == "during":
            # The element is overwritten while the value read from it is still in hand.
            v = new()
            walk = rng.choice(["for", "map", "plain"])
            target = rng.choice(['x["f"] = %s' % lin(v), 'rs[0]["f"] = %s' % lin(v)] +
                                (['rs = []'] if reassignable and walk != "plain" else []))
            body = ['val v = x["f"]', target, 'print(toString(v))']
            if walk == "for":
                lines = ['rs.for(x =>\n%s\n  return null\n)' % "\n".join("  " + l for l in body)]
            elif walk == "map":
                lines = ['val %s = rs.map(x =>\n%s\n  return v\n)' % (k, "\n".join("  " + l for l in body))]
            else:
                lines = ['range(0, length(rs)).for(j =>\n  val x = rs[j]\n%s\n  return null\n)' % "\n".join("  " + l for l in body)]

            def run(env, k=k, v=v, walk=walk, target=target):
                walked, seen = env["rs"], []
                for r in list(walked):
                    old = r["f"]
                    if target.startswith("x["):
                        r["f"] = stored(v)
                    elif target.startswith("rs[0]"):
                        env["rs"][0]["f"] = stored(v)
                    else:
                        env["rs"] = []
                    env["out"].append(show(old))
                    seen.append(old)
                if walk == "map":
                    keep(env, k, seen)
        else:
            # Change what is inside the value read, which every holder of it sees.
            kind = "list" if "[]" in ftype else "record" if ftype.startswith("N") else "map" if ftype.startswith("{") else None
            if kind is None or copies or ftype.startswith("Int32[][]") and rng.random() < 0.5:
                continue
            test, change = {
                "record": ("N", '%s["n"] = 77'), "map": ("{ String: Int32 }", '%s["k"] = 77'),
                "list": (ftype.rsplit(" | ", 2 if ftype.endswith("N | Null") else 1)[0], "push(%s, %s)"),
            }[kind]
            if kind == "list":
                item = "[7]" if test == "Int32[][]" else '"z"' if test.startswith("String") else "7"
                change = "push(%%s, %s)" % item
            lines = ['val %s = rs[%d]["f"]' % (k, i), 'if %s is %s then %s' % (k, test, change % k)] + write

            def run(env, i=i, k=k, apply=apply, kind=kind, test=test):
                value = env["rs"][i]["f"]
                if kind == "record" and isinstance(value, dict):
                    value["n"] = 77
                elif kind == "map" and isinstance(value, dict):
                    value["k"] = 77
                elif kind == "list" and isinstance(value, list):
                    value.append([7] if test == "Int32[][]" else "z" if test.startswith("String") else 7)
                keep(env, k, value)
                apply(env)
        ops.append(FieldOp(lines, run))
    return ops


def parsed(text):
    return json.loads(text)


def bool_ops(rng, size):
    """Stores into a Boolean[] reached by every kind of name."""
    ops = []
    for n in range(rng.randint(2, 6)):
        wrong = False
        holder = rng.choice(["plain", "alias", "any", "nullable", "nested", "field", "worker", "loop", "walk"])
        i = rng.choice([0, 1, size - 1, size - 1, -1, -2, size, size + 3]) if rng.random() < 0.35 else rng.randrange(size)
        value = rng.random() < 0.5
        h, j = "h%d" % n, "j%d" % n
        lines = ["val %s: Int32 = %d" % (j, i)]

        def store(target, i, value):
            if not 0 <= i < len(target):
                raise Fault()
            target[i] = value

        if holder == "plain":
            lines += ["bs[%s] = %s" % (j, lin(value))]
            run = lambda env, i=i, v=value: store(env["bs"], i, v)
        elif holder == "alias":
            lines += ["val %s: Boolean[] = bs" % h, "%s[%s] = !%s[%s]" % (h, j, h, j)]

            def run(env, i=i):
                if not 0 <= i < len(env["bs"]):
                    raise Fault()
                env["bs"][i] = not env["bs"][i]
        elif holder == "any":
            wrong = rng.random() < 0.15
            lines += ["val %s: AnyVal = bs" % h, "%s[%s] = %s" % (h, j, "1" if wrong else lin(value))]

            def run(env, i=i, v=value, wrong=wrong):
                if wrong:
                    raise Fault()
                store(env["bs"], i, v)
        elif holder == "nullable":
            v = rng.choice([True, False, None])
            lines += ["ns[%s] = %s" % (j, lin(v)), "print(toString(ns[0]))"]

            def run(env, i=i, v=v):
                store(env["ns"], i, v)
                env["out"].append(show(env["ns"][0]))
        elif holder == "nested":
            row = rng.randrange(2)
            lines += ["gs[%d][%s] = %s" % (row, j, lin(value))]
            run = lambda env, i=i, v=value, row=row: store(env["gs"][row], i, v)
        elif holder == "field":
            lines += ['held["b"][%s] = %s' % (j, lin(value))]
            run = lambda env, i=i, v=value: store(env["held"]["b"], i, v)
        elif holder == "worker":
            lines += ["val %s = await(async(() => [%s]))" % (h, ", ".join(["false"] * size)),
                      "if %s is Boolean[] then\n  %s[%s] = %s\n  print(toString(%s))" % (h, h, j, lin(value), h)]

            def run(env, i=i, v=value):
                local = [False] * size
                store(local, i, v)
                env["out"].append(show(local))
        elif holder == "loop":
            stop = rng.choice([size, size, size - 1, size + 1])
            lines += ["range(0, %d).for(x => bs[x] = x %% 2 == %d)" % (stop, n % 2)]

            def run(env, stop=stop, n=n):
                for x in range(stop):
                    store(env["bs"], x, x % 2 == n % 2)
        else:
            lines += ["bs.for((x, at) => bs[at] = !x)"]
            run = lambda env: env["bs"].__setitem__(slice(None), [not x for x in env["bs"]])
        lines.append("print(toString(bs))")

        def full(env, run=run):
            run(env)
            env["out"].append(show(env["bs"]))
        ops.append(FieldOp(lines, full, "#1249" if holder == "any" and wrong else None))
    return ops


def field_case(rng):
    scoped = rng.random() < 0.6
    if rng.random() < 0.25:
        size = rng.randint(2, 5)
        bits = [rng.random() < 0.5 for _ in range(size)]
        ops = bool_ops(rng, size)
        header = ["val bs: Boolean[] = %s" % lin(bits), "val ns: (Boolean | Null)[] = %s" % lin(bits),
                  "val gs: Boolean[][] = [bs, %s]" % lin(bits),
                  'val held: { "b": Boolean[] } = { "b": bs }']

        def start():
            bs = list(bits)
            return {"bs": bs, "ns": list(bits), "gs": [bs, list(bits)], "held": {"b": bs}, "kept": [], "out": []}
        finals = ["ns", "gs"]
        decls = ""
    else:
        ftype, new, copies = field_kind(rng)
        size = rng.randint(2, 5)
        reassignable = rng.random() < 0.5
        values = [new() for _ in range(size)]
        ops = field_ops(rng, ftype, new, copies, size, reassignable)
        header = ["%s rs: R[] = [%s]" % ("var" if reassignable else "val",
                                         ", ".join('{ "id": %d, "f": %s }' % (i, lin(v)) for i, v in enumerate(values)))]

        def start():
            return {"rs": [{"id": i, "f": copy.deepcopy(v)} for i, v in enumerate(values)], "kept": [], "out": []}
        finals = ["rs"]
        decls = 'type R = { "id": Int32, "f": %s }\n' % ftype

    def build(keep):
        env, lines, fault = start(), list(header), False
        for i in keep:
            lines += ops[i].lines
        try:
            for i in keep:
                ops[i].run(env)
            for label, value in env["kept"]:
                env["out"].append(show(value))
            for label in finals:
                env["out"].append(show(env[label]))
        except Fault:
            fault = True
        labels = [label for label, _ in env["kept"]] if not fault else []
        lines += ["print(toString(%s))" % label for label in labels + finals]
        if scoped:
            body = "\n".join("  " + l for line in lines for l in line.split("\n"))
            lines = ["val main = (): Null =>\n%s\n  return null" % body, "main()"]
        return FIELD_IMPORTS + FIELD_DECLS + decls + "\n".join(lines) + "\n", [(env["out"], fault)]

    return {"ops": ops, "build": build, "files": {}, "faults_ok": True,
            "known": lambda keep: sorted({ops[i].known for i in keep if ops[i].known})}


# ---------------------------------------------------------------- hold

HOLD_ELEMS = {
    "Int32": ("", lambda k: str(k % 90)),
    "String": ("", lambda k: '"s${%d}-%s"' % (k, "x" * (k % 40))),
    "R": ('type R = { "n": Int32, "s": String }\n', lambda k: '{ "n": %d, "s": "r${%d}" }' % (k, k)),
    "Int32[]": ("", lambda k: "[%d, %d]" % (k, k + 1)),
}


def hold_case(rng):
    """Writes into a list while what holds it lets it go. No model: a reference compiler gives the output."""
    elem = rng.choice(sorted(HOLD_ELEMS))
    decls, make = HOLD_ELEMS[elem]
    count = [0]

    def new():
        count[0] += 1
        return make(count[0])

    def fresh():
        return "[%s]" % ", ".join(new() for _ in range(rng.randint(1, 3)))

    # Lists and what holds them. Every list keeps at least one element.
    holders = ["g[0]", "g[1]", 'h["l"]', 'm["a"]', "v", "d[0][0]", 't["g"][0]']

    def replacer():
        """Statements after which some holder has let a list go, or has moved."""
        form = rng.choice(["slot", "slot", "outer", "grow", "field", "key", "keys", "var", "alias", "deep", "any", "record"])
        if form == "slot":
            return ["g[%d] = %s" % (rng.randrange(2), fresh())]
        if form == "outer":
            return ["g = [%s, %s]" % (fresh(), fresh())]
        if form == "grow":
            return ["range(0, %d).for(q => g.push(%s))" % (rng.choice([1, 9, 40]), fresh())]
        if form == "field":
            return ['h["l"] = %s' % fresh()]
        if form == "key":
            return ['m["a"] = %s' % fresh()]
        if form == "keys":
            count[0] += 1
            return ['range(0, 40).for(q => m["k%d_${q}"] = %s)' % (count[0], fresh())]
        if form == "var":
            return ["v = %s" % fresh()]
        if form == "alias":
            count[0] += 1
            name = "al%d" % count[0]
            which = rng.choice(['g', 'h', 'm'])
            if which == "g":
                return ["val %s: %s[][] = g" % (name, elem), "%s[0] = %s" % (name, fresh())]
            if which == "h":
                return ['val %s: H = h' % name, '%s["l"] = %s' % (name, fresh())]
            return ["val %s: { String: %s[] } = m" % (name, elem), '%s["a"] = %s' % (name, fresh())]
        if form == "deep":
            return rng.choice([["d[0] = [%s]" % fresh()], ["d[0][0] = %s" % fresh()], ["d = [[%s]]" % fresh()],
                               ["d[0].push(%s)" % fresh(), "d[0][0] = %s" % fresh()]])
        if form == "any":
            count[0] += 1
            name = "an%d" % count[0]
            return ["val %s: AnyVal = %s" % (name, rng.choice(["g", "d[0]"])), "%s[0] = %s" % (name, fresh())]
        return rng.choice([['t["g"] = [%s]' % fresh()], ['t["g"][0] = %s' % fresh()], ["t = { \"g\": [%s] }" % fresh()]])

    def held(holder):
        return '(m["a"] ?? [])' if holder == 'm["a"]' else holder

    functions = []

    def thunk(result, returns):
        """A way to run a replacer while an expression is being evaluated."""
        count[0] += 1
        name = "r%d" % count[0]
        body = [l for _ in range(rng.randint(1, 2)) for l in replacer()]
        style = rng.choice(["plain", "plain", "nested", "callback"])
        if style == "callback":
            body = ["range(0, 1).for(z =>"] + ["  " + l for l in body] + ["  return null", ")"]
        text = ["val %s = (): %s =>" % (name, returns)] + ["  " + l for l in body] + ["  return %s" % result]
        functions.append("\n".join(text))
        if style == "nested":
            count[0] += 1
            outer = "r%d" % count[0]
            functions.append("val %s = (): %s => %s()" % (outer, returns, name))
            return outer + "()"
        return name + "()"

    lines = []
    for n in range(rng.randint(3, 9)):
        written = rng.choice(holders)
        # A map lookup is nullable everywhere but under an indexed write.
        target = held(written)
        other = held(rng.choice(holders))
        k = "length(%s) - 1" % target if rng.random() < 0.3 else "0"
        form = rng.choice(["set", "set", "set", "push", "push", "copy", "two", "index", "view", "both", "spin",
                           "generic", "read", "walk", "map", "arg", "self"])
        w = "w%d" % n
        if form == "set":
            lines.append("%s[%s] = %s" % (written, k, thunk(new(), elem)))
        elif form == "push":
            lines.append("%s.push(%s)" % (target, thunk(new(), elem)))
        elif form == "copy":
            lines.append("%s[%s] = %s[%s]" % (written, k, other, thunk("0", "Int32")) if "??" not in other else
                         "%s[%s] = pickTwo(%s[0], %s, 0)" % (written, k, other, new()))
        elif form == "two":
            first = "(%s[0] ?? %s)" % (written, new()) if written == 'm["a"]' else "%s[0]" % written
            lines.append("%s[%s] = pickTwo(%s, %s, %s)" % (written, k, first, first, thunk("0", "Int32")))
        elif form == "index":
            lines.append("%s[%s] = %s" % (written, thunk("0", "Int32"), new()))
        elif form == "view":
            functions.append("\n".join(
                ["val %s = (xs: %s[], gg: %s[][]): Null =>" % (w, elem, elem),
                 "  gg[0] = %s" % fresh(), "  xs[0] = %s" % new(), "  print(toString(xs))", "  xs.push(%s)" % new(),
                 "  gg[0].push(%s)" % new(), "  gg[0] = %s" % fresh(), "  xs.push(xs[0])", "  print(toString(xs))",
                 "  return null"]))
            lines.append(rng.choice(["%s(g[0], g)", "%s(g[%s], g)" % ("%s", thunk("1", "Int32")), "%s(d[0][0], d[0])",
                                     '%s(t["g"][0], t["g"])']) % w)
        elif form == "both":
            body = rng.sample(["a[0] = b[0]", "b.push(a[0])", "b[0] = %s" % new(), "a.push(b[0])",
                               "a[0] = %s" % new(), "g[0] = %s" % fresh(), "b[0] = a[length(a) - 1]",
                               'h["l"] = %s' % fresh()], rng.randint(2, 5))
            functions.append("\n".join(["val %s = (a: %s[], b: %s[]): Null =>" % (w, elem, elem)] +
                                       ["  " + l for l in body] +
                                       ["  print(toString(a))", "  print(toString(b))", "  return null"]))
            lines.append("%s(%s, %s)" % (w, target, rng.choice([other, target])))
        elif form == "spin":
            body = rng.sample(["x[0] = %s" % new(), "a[0] = %s" % fresh(), "y.push(x[0])", "y[0] = x[0]",
                               "a[1] = y", "x.push(%s)" % new()], rng.randint(2, 4))
            args = rng.choice(["a, y, x", "a, y, a[0]", "a, a[0], y", "a, a[1], x"])
            functions.append("\n".join(["val %s = (a: %s[][], x: %s[], y: %s[], n: Int32): Null =>" % (w, elem, elem, elem),
                                        "  if n == 0 then return null"] + ["  " + l for l in body] +
                                       ["  print(toString(x[0]))", "  return %s(%s, n - 1)" % (w, args)]))
            lines.append("%s(g, %s, %s, %d)" % (w, target, other, rng.randint(1, 4)))
        elif form == "generic":
            fn = thunk(new(), elem)[:-2]
            lines.append("genericSet(%s, %s, %s)" % (target, k, fn))
        elif form == "read":
            default = " ?? %s" % new() if written == 'm["a"]' else ""
            lines += ["val %s: %s = %s[%s]%s" % (w, elem, written, k, default),
                      "%s[%s] = %s" % (written, k, thunk(new(), elem)), "print(toString(%s))" % w]
        elif form == "walk":
            lines += ["val %s: %s[] = []" % (w, elem),
                      "%s.for(x => %s.push(pickTwo(x, x, %s)))" % (target, w, thunk("0", "Int32")),
                      "print(toString(%s))" % w]
        elif form == "map":
            lines.append("print(toString(%s.map(x => pickTwo(x, x, %s))))" % (target, thunk("0", "Int32")))
        elif form == "arg":
            functions.append("\n".join(["val %s = (xs: %s[], k: Int32, e: %s): Null =>" % (w, elem, elem),
                                        "  xs[k] = e", "  xs.push(xs[k])", "  print(toString(xs))", "  return null"]))
            lines.append("%s(%s, %s, %s)" % (w, target, thunk("0", "Int32"), thunk(new(), elem)))
        else:
            lines += ["val %s: AnyVal[] = [%s, %s]" % (w, new(), new()), "%s[1] = %s" % (w, w),
                      "%s[0] = %s" % (w, thunk(new(), elem)), "print(toString(length(%s)))" % w, "%s[1] = 0" % w,
                      "print(toString(%s))" % w]
        lines.append('print("${g} ${h} ${m["a"]} ${v} ${d} ${t}")')

    text = HOLD_IMPORTS + decls
    text += 'type H = { "l": %s[], "n": Int32 }\ntype T = { "g": %s[][] }\n' % (elem, elem)
    state = ["var g: %s[][] = [%s, %s]" % (elem, fresh(), fresh()),
             'val h: H = { "l": %s, "n": 0 }' % fresh(),
             "val m: { String: %s[] } = { \"a\": %s }" % (elem, fresh()),
             "var v: %s[] = %s" % (elem, fresh()),
             "var d: %s[][][] = [[%s]]" % (elem, fresh()),
             "var t: T = { \"g\": [%s] }" % fresh()]
    text += "\n".join(state) + "\n"
    text += "val pickTwo = (a: %s, b: %s, k: Int32): %s => if k == 0 then a else b\n" % (elem, elem, elem)
    text += "val genericSet = <X>(xs: X[], k: Int32, f: () => X): Null => xs[k] = f()\n"
    text += "\n".join(functions) + "\n"
    if rng.random() < 0.6:
        body = "\n".join("  " + l for line in lines for l in line.split("\n"))
        text += "val main = (): Null =>\n%s\n  return null\nmain()\n" % body
    else:
        text += "\n".join(lines) + "\n"
    return {"code": text, "differential": True}


HOLD_IMPORTS = """import { print } from "std/io"
import { toString } from "std/string"
import { range, map, for } from "std/iter"
import { push, length } from "std/array"
"""


# ---------------------------------------------------------------- closures

CLOSURE_LIB = ("export val thrice = (f: (Int32) => Null): Null => range(0, 3).for(i => f(i))\n"
               "export val each = (xs: Int32[], f: (Int32) => Null): Null => xs.for(x => f(x))\n")

CLOSURE_IMPORTS = """import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { thrice, each } from "lib"
type R = { "n": Int32, "s": String, "l": Int32[] }
"""


class Writer:
    """Statements over captured state, as Lin text and as a function of the state they see."""

    def __init__(self, rng):
        self.rng = rng
        self.number = 0

    def fresh(self, stem):
        self.number += 1
        return "%s%d" % (stem, self.number)

    def record(self, names):
        rng = self.rng
        options = [("r", lambda e: e["r"]), ("q", lambda e: e["q"]), ("rs[0]", lambda e: e["rs"][0])]
        if "t" in names:
            options += [("t", lambda e: e["t"])] * 4
        return rng.choice(options)

    def cells(self, names):
        rng = self.rng
        text, get = self.record(names)
        options = [("xs", lambda e: e["xs"]), ("ys", lambda e: e["ys"]),
                   ('%s["l"]' % text, lambda e: get(e)["l"])]
        if "a" in names:
            options += [("a", lambda e: e["a"])] * 3
        return rng.choice(options)

    def number_of(self, names):
        rng = self.rng
        k = rng.randint(1, 9)
        rec, get = self.record(names)
        cells, at = self.cells(names)
        options = [(str(k), lambda e: k), ("c", lambda e: e["c"]), ('%s["n"]' % rec, lambda e: get(e)["n"]),
                   ("%s[0]" % cells, lambda e: at(e)[0]), ("length(%s)" % cells, lambda e: len(at(e)))]
        options += [(n, lambda e, n=n: e[n]) for n in ("k", "i") if n in names] * 3
        return rng.choice(options)

    def statement(self, names, calls, depth):
        """(lines, run). `calls` are the callables a statement may call."""
        rng = self.rng
        rec, get = self.record(names)
        cells, at = self.cells(names)
        num, value = self.number_of(names)
        kind = rng.choice(["push", "set", "set", "last", "n", "s", "l", "alias", "ys", "q", "c", "rspush", "rsset",
                           "map", "print", "call", "call", "call", "loop", "if"])
        if kind == "push":
            return ["%s.push(%s)" % (cells, num)], lambda e: at(e).append(value(e))
        if kind == "set":
            return ["%s[0] = %s" % (cells, num)], lambda e: at(e).__setitem__(0, value(e))
        if kind == "last":
            return ["%s[length(%s) - 1] = %s[0] + 1" % (cells, cells, cells)], \
                lambda e: at(e).__setitem__(-1, at(e)[0] + 1)
        if kind == "n":
            def run(e):
                get(e)["n"] = (get(e)["n"] + value(e)) % 100000
            return ['%s["n"] = (%s["n"] + %s) %% 100000' % (rec, rec, num)], run
        if kind == "s":
            def run(e):
                if len(get(e)["s"]) < 40:
                    get(e)["s"] += "x"
            return ['if length(%s["s"]) < 40 then %s["s"] = "${%s["s"]}x"' % (rec, rec, rec)], run
        if kind == "l":
            return ['%s["l"] = [%s]' % (rec, num)], lambda e: get(e).__setitem__("l", [value(e)])
        if kind == "alias":
            return ['%s["l"] = %s' % (rec, cells)], lambda e: get(e).__setitem__("l", at(e))
        if kind == "ys":
            if rng.random() < 0.5:
                return ["ys = [%s]" % num], lambda e: e.__setitem__("ys", [value(e)])
            return ["ys = %s" % cells], lambda e: e.__setitem__("ys", at(e))
        if kind == "q":
            if rng.random() < 0.7:
                return ["q = %s" % rec], lambda e: e.__setitem__("q", get(e))
            return ['q = { "n": %s, "s": "q", "l": [%s] }' % (num, num)], \
                lambda e: e.__setitem__("q", {"n": value(e), "s": "q", "l": [value(e)]})
        if kind == "c":
            def run(e):
                e["c"] = (e["c"] + value(e)) % 100000
            return ["c = (c + %s) %% 100000" % num], run
        if kind == "rspush":
            return ["rs.push(%s)" % rec], lambda e: e["rs"].append(get(e))
        if kind == "rsset":
            return ["rs[0] = %s" % rec], lambda e: e["rs"].__setitem__(0, get(e))
        if kind == "map":
            key = "k%d" % rng.randint(0, 3)
            return ['m["%s"] = %s' % (key, num)], lambda e: e["m"].__setitem__(key, value(e))
        if kind == "print":
            text, show_it = rng.choice([(rec, get), (cells, at), ("c", lambda e: e["c"]), ("m", lambda e: e["m"])])
            return ["print(toString(%s))" % text], lambda e: e["out"].append(show(show_it(e)))
        if kind == "call" and calls:
            text, call = rng.choice(calls)(names)
            return [text], call
        if kind == "loop" and depth < 1 and "i" not in names:
            inner, run_inner = self.statement(names | {"i"}, calls, depth + 1)
            times = rng.randint(2, 3)

            def run(e):
                for i in range(times):
                    run_inner(dict_view(e, i=i))
            return ["range(0, %d).for(i =>" % times] + ["  " + l for l in inner] + ["  return null", ")"], run
        if depth < 2:
            inner, run_inner = self.statement(names, calls, depth + 1)

            def run(e):
                if e["c"] % 2 == 0:
                    run_inner(e)
            return ["if c % 2 == 0 then"] + ["  " + l for l in inner], run
        return ["c = c + 1"], lambda e: e.__setitem__("c", e["c"] + 1)

    def body(self, names, calls):
        statements = [self.statement(names, calls, 0) for _ in range(self.rng.randint(1, 4))]

        def run(e):
            for _, one in statements:
                one(e)
        return ["  " + l for lines, _ in statements for l in lines] + ["  return null"], run


class dict_view:
    """Locals over shared state: names bound here are read here, everything else is the state."""

    def __init__(self, state, **local):
        self.state, self.local = state, local

    def __getitem__(self, name):
        return self.local[name] if name in self.local else self.state[name]

    def __setitem__(self, name, value):
        if name in self.local:
            self.local[name] = value
        else:
            self.state[name] = value


def closure_case(rng):
    """Closures that write captured lists, records and vars: called directly, stored, partly applied, passed on."""
    start = {"xs": [1, 2], "ys": [3], "r": {"n": 1, "s": "a", "l": [4]}, "c": 0}
    header = ['val xs: Int32[] = [1, 2]', 'var ys: Int32[] = [3]', 'val r: R = { "n": 1, "s": "a", "l": [4] }',
              'var q: R = { "n": 2, "s": "b", "l": [5] }', 'val rs: R[] = [{ "n": 3, "s": "c", "l": [6] }]',
              'val m: { String: Int32 } = { "k0": 7 }', "var c: Int32 = 0"]
    writer = Writer(rng)
    # Each callable is a function of the caller's names giving (text of one call, what it does).
    calls, definitions, created = [], [], []

    def callable_of(name, run, arguments=""):
        def use(names):
            text, value = writer.number_of(names)
            if rng.random() < 0.8:
                return "%s(%s%s)" % (name, arguments, text), lambda e: run(e, value(e))
            form = rng.choice(["thrice", "range", "list"])
            if arguments:
                return "%s(%s%s)" % (name, arguments, text), lambda e: run(e, value(e))
            if form == "thrice":
                return "thrice(%s)" % name, lambda e: [run(e, i) for i in range(3)] and None
            if form == "range":
                return "range(0, 2).for(%s)" % name, lambda e: [run(e, i) for i in range(2)] and None
            return "each([2, 5], %s)" % name, lambda e: [run(e, i) for i in (2, 5)] and None
        return use

    for _ in range(rng.randint(2, 6)):
        kind = rng.choice(["plain", "plain", "params", "factory", "factory", "partial", "stored", "loop", "record"])
        earlier = list(calls)
        if kind == "plain":
            name = writer.fresh("f")
            lines, body = writer.body({"k"}, earlier)
            definitions.append(["val %s = (k: Int32): Null =>" % name] + lines)
            calls.append(callable_of(name, lambda e, k, body=body: body(dict_view(e_base(e), k=k))))
        elif kind == "params":
            name = writer.fresh("f")
            lines, body = writer.body({"t", "a", "k"}, earlier)
            definitions.append(["val %s = (t: R, a: Int32[], k: Int32): Null =>" % name] + lines)
            (rec, get), (cells, at) = writer.record(set()), writer.cells(set())
            calls.append(callable_of(name, lambda e, k, body=body, get=get, at=at:
                                     body(dict_view(e_base(e), t=get(e), a=at(e), k=k)), "%s, %s, " % (rec, cells)))
        elif kind == "partial":
            name, bound = writer.fresh("f"), writer.fresh("p")
            lines, body = writer.body({"t", "a", "k"}, earlier)
            (rec, get), (cells, at) = writer.record(set()), writer.cells(set())
            definitions.append(["val %s = (t: R, a: Int32[], k: Int32): Null =>" % name] + lines +
                               ["val %s = %s(%s, %s,)" % (bound, name, rec, cells)])

            def make(e, get=get, at=at, body=body, bound=bound):
                t, a = get(e), at(e)
                e["held"][bound] = lambda e2, k: body(dict_view(e2, t=t, a=a, k=k))
            created.append(make)
            calls.append(callable_of(bound, lambda e, k, bound=bound: e_base(e)["held"][bound](e_base(e), k)))
        elif kind == "factory":
            maker, name = writer.fresh("mk"), writer.fresh("g")
            lines, body = writer.body({"t", "a", "k"}, earlier)
            (rec, get), (cells, at) = writer.record(set()), writer.cells(set())
            definitions.append(
                ["val %s = (t: R, a: Int32[]): ((Int32) => Null) =>" % maker, "  var own: Int32 = 0",
                 "  return (k: Int32): Null =>", "    own = (own + k) % 100",
                 '    t["n"] = (t["n"] + own) % 100000'] + ["  " + l for l in lines] +
                ["val %s = %s(%s, %s)" % (name, maker, rec, cells)])

            def make(e, get=get, at=at, body=body, name=name):
                t, a, own = get(e), at(e), [0]

                def run(e2, k):
                    own[0] = (own[0] + k) % 100
                    t["n"] = (t["n"] + own[0]) % 100000
                    body(dict_view(e2, t=t, a=a, k=k))
                e["held"][name] = run
            created.append(make)
            calls.append(callable_of(name, lambda e, k, name=name: e_base(e)["held"][name](e_base(e), k)))
        elif kind == "stored" and len(earlier) >= 1:
            table = writer.fresh("fs")
            members = []
            picked = [rng.choice(earlier)(set()) for _ in range(rng.randint(1, 3))]
            lines = ["val %s: ((Int32) => Null)[] = []" % table]
            for text, run in picked:
                lines += ["%s.push((k: Int32): Null =>" % table, "  " + text, "  return null", ")"]
                members.append(run)
            definitions.append(lines)
            at = rng.randrange(len(members))
            if rng.random() < 0.5:
                calls.append(lambda names, table=table, members=members, at=at:
                             ("%s[%d](1)" % (table, at), lambda e: members[at](e_base(e))))
            else:
                calls.append(lambda names, table=table, members=members:
                             ("%s.for(h => h(1))" % table,
                              lambda e: [one(e_base(e)) for one in members] and None))
        elif kind == "loop":
            table, times = writer.fresh("fs"), rng.randint(2, 3)
            lines, body = writer.body({"t", "a", "k", "i"}, earlier)
            (rec, get), (cells, at) = writer.record(set()), writer.cells(set())
            per = rng.random() < 0.5
            make_t = '{ "n": i, "s": "i", "l": [i] }' if per else rec
            definitions.append(
                ["val %s: ((Int32) => Null)[] = []" % table, "range(0, %d).for(i =>" % times,
                 "  val t: R = %s" % make_t, "  val a: Int32[] = %s" % cells,
                 "  %s.push((k: Int32): Null =>" % table] + ["  " + l for l in lines] +
                ["  )", "  return null", ")"])

            def make(e, get=get, at=at, body=body, table=table, times=times, per=per):
                made = []
                for i in range(times):
                    t = {"n": i, "s": "i", "l": [i]} if per else get(e)
                    made.append(lambda e2, k, t=t, a=at(e), i=i: body(dict_view(e2, t=t, a=a, k=k, i=i)))
                e["held"][table] = made
            created.append(make)
            which = rng.randrange(times)
            calls.append(lambda names, table=table, which=which:
                         ("%s[%d](2)" % (table, which), lambda e: e_base(e)["held"][table][which](e_base(e), 2)))
        elif kind == "record" and earlier:
            holder = writer.fresh("o")
            text, run = rng.choice(earlier)(set())
            definitions.append(['val %s = { "go": (k: Int32): Null =>' % holder, "  " + text, "  return null", "}"])
            calls.append(lambda names, holder=holder, run=run:
                         ('%s["go"](1)' % holder, lambda e: run(e_base(e))))

    ops = []
    for _ in range(rng.randint(2, 7)):
        lines, run = writer.statement(set(), calls * 3 or calls, 0)
        ops.append(FieldOp(lines, run))
    scoped = rng.random() < 0.6

    def build(keep):
        env = copy.deepcopy(start)
        env.update({"q": {"n": 2, "s": "b", "l": [5]}, "rs": [{"n": 3, "s": "c", "l": [6]}], "m": {"k0": 7},
                    "held": {}, "out": []})
        for make in created:
            make(env)
        lines = header + [l for d in definitions for l in d]
        for i in keep:
            lines += ops[i].lines
            ops[i].run(env)
        for name in ("xs", "ys", "r", "q", "rs", "m", "c"):
            lines.append("print(toString(%s))" % name)
            env["out"].append(show(env[name]))
        if scoped:
            body = "\n".join("  " + l for line in lines for l in line.split("\n"))
            lines = ["val main = (): Null =>\n%s\n  return null" % body, "main()"]
        text = CLOSURE_IMPORTS + "\n".join(lines) + "\n"
        return text, [(env["out"], False)]

    return {"ops": ops, "build": build, "files": {"lib.lin": 'import { range, for } from "std/iter"\n' + CLOSURE_LIB}}


def e_base(e):
    """The shared state under a statement's locals."""
    while isinstance(e, dict_view):
        e = e.state
    return e


# ---------------------------------------------------------------- walk


def walk_shape(rng):
    """A recursive sum: its variants, each with a tag, Int32 fields and child fields."""
    names = ["Leaf", "Node", "One"][:rng.choice([2, 2, 3])]
    nullable_child = rng.random() < 0.6
    link = "Tree | Null" if nullable_child else "Tree"
    kids = {"Leaf": [], "Node": ["left", "right"], "One": ["next"]}
    return names, nullable_child, link, kids


def walk_value(rng, names, nullable_child, kids, depth):
    if depth > 0 and nullable_child and rng.random() < 0.2:
        return None
    name = "Leaf" if depth >= 3 or rng.random() < 0.25 else rng.choice(names)
    value = {"type": name.lower(), "n": rng.randint(1, 9)}
    for child in kids[name]:
        value[child] = walk_value(rng, names, nullable_child, kids, depth + 1)
    return value


def walk_case(rng):
    """Recursive functions over a sum, `T`, `T | Null` or `T | Int32`, dispatching with `is` and `match`."""
    names, nullable_child, link, kids = walk_shape(rng)
    decls = []
    for name in names:
        fields = ['"type": "%s"' % name.lower(), '"n": Int32'] + ['"%s": %s' % (c, link) for c in kids[name]]
        if rng.random() < 0.5:
            fields.append(fields.pop(0))
        decls.append("type %s = { %s }" % (name, ", ".join(fields)))
    decls.append("type Tree = %s" % " | ".join(names))

    functions, prints, out = [], [], []
    values = [walk_value(rng, names, nullable_child, kids, 0) for _ in range(rng.randint(1, 3))]

    for number in range(rng.randint(2, 5)):
        op = rng.choice(["count", "sum", "depth", "map", "insert", "leftmost"])
        name = "%s%d" % (op, number)
        extra = rng.choice(["", "", "Null", "Int32"])
        if nullable_child:
            extra = "Null"
        if op in ("map", "insert"):
            extra = "Null" if nullable_child else ""
        param = "Tree" + (" | " + extra if extra else "")
        base = rng.randint(100, 900)
        k = rng.randint(1, 9)
        order = list(names)
        rng.shuffle(order)
        returns = {"map": param, "insert": "Tree"}.get(op, "Int32")

        def recur(child, name=name, extra=extra, op=op, k=k):
            text = 't["%s"]' % child
            if op == "insert":
                return "%s(%s, v)" % (name, text)
            return "%s(%s)" % (name, text)

        def variant(v, narrowed="t", op=op, name=name, k=k, recur=recur):
            cs = kids[v]
            if op == "count":
                return " + ".join(["1"] + [recur(c) for c in cs])
            if op == "sum":
                return " + ".join(['t["n"]'] + [recur(c) for c in cs])
            if op == "depth":
                if not cs:
                    return "1"
                return "1 + " + (recur(cs[0]) if len(cs) == 1 else "bigger(%s, %s)" % (recur(cs[0]), recur(cs[1])))
            if op == "leftmost":
                return 't["n"]' if not cs else recur(cs[0])
            if op == "map":
                fields = ['"type": "%s"' % v.lower(), '"n": t["n"] + %d' % k]
                fields += ['"%s": %s' % (c, recur(c)) for c in cs]
                return "{ %s }" % ", ".join(fields)
            if not cs:
                return '{ "type": "node", "n": v, "left": t, "right": { "type": "leaf", "n": v } }'
            fields = ['"type": "%s"' % v.lower(), '"n": t["n"] + v %% %d' % (k + 1)]
            fields += ['"%s": %s' % (c, recur(c) if i == len(cs) - 1 else 't["%s"]' % c) for i, c in enumerate(cs)]
            return "{ %s }" % ", ".join(fields)

        # What the function gives for the members that are no variant.
        def other(member, op=op, base=base):
            if op == "map":
                return "t"
            if op == "insert":
                return '{ "type": "leaf", "n": v }'
            return str(base) if member == "Null" else "t + %d" % base

        members = order + ([extra] if extra else [])
        rng.shuffle(members)
        style = rng.choice(["returns", "returns", "ifelse", "match"])
        head = "val %s = (t: %s%s): %s =>" % (name, param, ", v: Int32" if op == "insert" else "", returns)
        body = []
        arms = [(m, other(m) if m in ("Null", "Int32") else variant(m)) for m in members]
        last = arms[-1]
        if style == "returns":
            for member, result in arms[:-1]:
                body += ["  if t is %s then" % member, "    return %s" % result]
            # The last member is what is left.
            if last[0] in ("Null", "Int32") or rng.random() < 0.5:
                if last[0] == "Int32":
                    body += ["  if t is Int32 then", "    return %s" % last[1], "  return %d" % base]
                else:
                    body.append("  return %s" % last[1])
            else:
                fallback = other(extra or "Null") if op in ("map", "insert") else str(base)
                if op == "map" and not extra or op == "insert":
                    body += ["  if t is %s then" % last[0], "    return %s" % last[1],
                             "  return %s" % ("t" if op == "map" else '{ "type": "leaf", "n": v }')]
                else:
                    body += ["  if t is %s then" % last[0], "    return %s" % last[1],
                             "  return %s" % ("t" if op == "map" else str(base))]
        elif style == "ifelse":
            keyword = "return if"
            for member, result in arms[:-1]:
                body.append("  %s t is %s then %s" % (keyword, member, result))
                keyword = "else if"
            if last[0] == "Int32":
                body += ["  %s t is Int32 then %s" % (keyword, last[1]), "  else %d" % base]
            else:
                body.append("  else %s" % last[1])
        else:
            body.append("  return match t")
            for member, result in arms[:-1]:
                body.append("    is %s => %s" % (member, result))
            if rng.random() < 0.5 and last[0] != "Int32":
                body.append("    else => %s" % last[1])
            else:
                body.append("    is %s => %s" % (last[0], last[1]))
                body.append("    else => %s" % ("t" if op in ("map",) else '{ "type": "leaf", "n": v }'
                                                  if op == "insert" else str(base)))
        functions.append("\n".join([head] + body))

        def evaluate(t, v, op=op, base=base, k=k, names=names, evaluate_self=None):
            def go(t):
                if t is None:
                    return t if op == "map" else {"type": "leaf", "n": v} if op == "insert" else base
                if integer(t):
                    return t + base
                vn = t["type"].capitalize()
                cs = kids[vn]
                if op == "count":
                    return 1 + sum(go(t[c]) for c in cs)
                if op == "sum":
                    return t["n"] + sum(go(t[c]) for c in cs)
                if op == "depth":
                    return 1 + (max(go(t[c]) for c in cs) if cs else 0)
                if op == "leftmost":
                    return t["n"] if not cs else go(t[cs[0]])
                if op == "map":
                    new = {"type": t["type"], "n": t["n"] + k}
                    new.update({c: go(t[c]) for c in cs})
                    return new
                if not cs:
                    return {"type": "node", "n": v, "left": t, "right": {"type": "leaf", "n": v}}
                new = {"type": t["type"], "n": t["n"] + v % (k + 1)}
                new.update({c: go(t[c]) if i == len(cs) - 1 else t[c] for i, c in enumerate(cs)})
                return new
            return go(t)

        inputs = list(range(len(values)))
        for index in inputs:
            if op == "insert":
                if "Node" not in names:
                    continue
                key = rng.randint(1, 9)
                prints.append("print(toString(count_nodes(%s(v%d, %d))))" % (name, index, key))
                prints.append("print(toString(total(%s(v%d, %d))))" % (name, index, key))
                got = evaluate(values[index], key)
                out.append(str(sum(1 for _ in nodes(got))))
                out.append(str(sum(x["n"] for x in nodes(got))))
            elif op == "map":
                prints.append("print(toString(total(%s(v%d))))" % (name, index))
                out.append(str(sum(x["n"] for x in nodes(evaluate(values[index], 0)))))
                prints.append("print(toString(total(v%d)))" % index)
                out.append(str(sum(x["n"] for x in nodes(values[index]))))
            else:
                prints.append("print(toString(%s(v%d)))" % (name, index))
                out.append(str(evaluate(values[index], 0)))
        if extra == "Int32" and op not in ("map", "insert"):
            prints.append("print(toString(%s(%d)))" % (name, k))
            out.append(str(k + base))
        if extra == "Null" and op not in ("map", "insert"):
            prints.append("print(toString(%s(null)))" % name)
            out.append(str(base))

    # Readers used to observe trees; written with `match`, whatever the functions under test use.
    def reader(name, leaf):
        lines = ["val %s = (t: %s): Int32 =>" % (name, link), "  return match t"]
        for v in names:
            lines.append("    is %s => %s" % (v, " + ".join([leaf] + ['%s(t["%s"])' % (name, c) for c in kids[v]])))
        lines.append("    else => 0")
        return "\n".join(lines)

    # An insert gives a Node, so a shape with no Node has none.
    helpers = [reader("total", 't["n"]'), reader("count_nodes", "1"),
               "val bigger = (a: Int32, b: Int32): Int32 => if a > b then a else b"]
    bindings = ["val v%d: %s = %s" % (i, "Tree", lin(v)) for i, v in enumerate(values)]
    code = WALK_IMPORTS + "\n".join(decls + helpers + functions + bindings + prints) + "\n"
    return {"code": code, "expect": [(out, False)]}


WALK_IMPORTS = """import { print } from "std/io"
import { toString } from "std/string"
"""


# ---------------------------------------------------------------- build

BUILD_FIELDS = {
    "list": "D[]",
    "nlist": "D[] | Null",
    "map": "{ String: D }",
    "tuple": "[D, Int32] | Null",
    "one": "D | Null",
    "nested": '{ "d": D | Null, "l": D[] }',
    "union": "D[] | String",
    "mutual": "B[]",
}


def build_total(fields):
    """A Lin function that reads every record reachable from a D, and the same in Python."""
    lines = ['val total = (d: D): Int32 =>', '  var s: Int32 = d["n"]']
    over = 'reduce(0, (a, c) => a + total(c))'
    for name, kind in fields:
        x = "x_" + name
        lines.append('  val %s = d["%s"]' % (x, name))
        if kind == "list":
            lines.append("  s = s + %s.%s" % (x, over))
        elif kind == "nlist":
            lines.append("  if %s != null then s = s + %s.%s" % (x, x, over))
        elif kind == "map":
            lines += ["  keys(%s).for(key =>" % x, "    val c = %s[key]" % x,
                      "    if c != null then s = s + total(c)", "    return null", "  )"]
        elif kind == "tuple":
            lines.append("  if %s != null then s = s + total(%s[0]) + %s[1]" % (x, x, x))
        elif kind == "one":
            lines.append("  if %s != null then s = s + total(%s)" % (x, x))
        elif kind == "nested":
            lines += ['  val o_%s = %s["d"]' % (name, x), "  if o_%s != null then s = s + total(o_%s)" % (name, name),
                      '  s = s + %s["l"].%s' % (x, over)]
        elif kind == "union":
            lines.append("  if %s is D[] then s = s + %s.%s" % (x, x, over))
        else:
            lines += ["  %s.for(b =>" % x, '    val back = b["back"]', '    s = s + b["n"]',
                      "    if back != null then s = s + total(back)", "    return null", "  )"]
    lines.append("  return s")
    return "\n".join(lines)


def total_of(node, fields):
    s = node["n"]
    for name, kind in fields:
        x = node[name]
        if x is None or isinstance(x, str):
            continue
        if kind in ("list", "nlist", "union"):
            s += sum(total_of(c, fields) for c in x)
        elif kind == "map":
            s += sum(total_of(c, fields) for c in x.values())
        elif kind == "tuple":
            s += total_of(x[0], fields) + x[1]
        elif kind == "one":
            s += total_of(x, fields)
        elif kind == "nested":
            s += (total_of(x["d"], fields) if x["d"] is not None else 0) + sum(total_of(c, fields) for c in x["l"])
        else:
            s += sum(b["n"] + (total_of(b["back"], fields) if b["back"] is not None else 0) for b in x)
    return s


def build_case(rng):
    """Recursive records built from variables: in literals, pushes, spreads, assignments and functions.
    A record only ever holds records made before it, so there is no cycle."""
    fields = [("f%d" % i, rng.choice(sorted(BUILD_FIELDS))) for i in range(rng.choice([1, 1, 2, 3]))]
    decls = ['type B = { "n": Int32, "back": D | Null }',
             "type D = { %s }" % ", ".join(['"n": Int32'] + ['"%s": %s' % (n, BUILD_FIELDS[k]) for n, k in fields])]
    nodes, rank, floor = [], {}, {}
    lines, functions, out = [], [], []
    count = [0]
    # Most programs bind a list to a typed `val` before it goes into a field, so that #1266
    # (a list literal of variables put straight into a field) does not hide anything else.
    direct = rng.random() < 0.3

    def settle(text, ty="D[]"):
        if direct or text == "[]":
            return text
        local = name("s")
        lines.append("val %s: %s = %s" % (local, ty, text))
        return local

    def name(stem):
        count[0] += 1
        return "%s%d" % (stem, count[0])

    def held(container, holder):
        floor[id(container)] = min(floor.get(id(container), holder), holder)
        return container

    def child(limit):
        i = rng.randrange(limit)
        return "v%d" % i, nodes[i]

    def children(limit, holder):
        """(text, list) of a list of earlier records."""
        form = rng.choice(["literal", "literal", "empty", "bound", "pushed", "spread"])
        if form == "empty" or not limit:
            return "[]", held([], holder)
        picked = [child(limit) for _ in range(rng.randint(1, 3))]
        texts, values = [t for t, _ in picked], [v for _, v in picked]
        literal = "[%s]" % ", ".join(texts)
        if form == "literal":
            return settle(literal), held(values, holder)
        local = name("l")
        if form == "bound":
            lines.append("val %s: D[] = %s" % (local, literal))
        elif form == "pushed":
            lines.append("val %s: D[] = []" % local)
            lines.extend("%s.push(%s)" % (local, t) for t in texts)
        else:
            extra_text, extra = child(limit)
            lines.append("val %s: D[] = %s" % (local, literal))
            return settle("[...%s, %s]" % (local, extra_text)), held(values + [extra], holder)
        return local, held(values, holder)

    def value(kind, limit, holder):
        some = limit and rng.random() < 0.8
        if kind == "list":
            return children(limit, holder)
        if kind == "nlist":
            return ("null", None) if rng.random() < 0.2 else children(limit, holder)
        if kind == "union":
            return ('"s"', "s") if rng.random() < 0.2 else children(limit, holder)
        if kind == "map":
            picked = [child(limit) for _ in range(rng.randint(1, 2))] if some else []
            keys = ["k%d" % i for i in range(len(picked))]
            text = "{ %s }" % ", ".join('"%s": %s' % (k, t) for k, (t, _) in zip(keys, picked)) if picked else "{}"
            return text, held({k: v for k, (_, v) in zip(keys, picked)}, holder)
        if kind == "tuple":
            if not some:
                return "null", None
            text, v = child(limit)
            n = rng.randint(1, 9)
            return "[%s, %d]" % (text, n), [v, n]
        if kind == "one":
            return child(limit) if some else ("null", None)
        if kind == "nested":
            one = child(limit) if some else ("null", None)
            text, items = children(limit, holder)
            return '{ "d": %s, "l": %s }' % (one[0], text), {"d": one[1], "l": items}
        items, texts = [], []
        for _ in range(rng.randint(0, 2)):
            back = child(limit) if limit and rng.random() < 0.8 else ("null", None)
            n = rng.randint(1, 9)
            record, literal = {"n": n, "back": back[1]}, '{ "n": %d, "back": %s }' % (n, back[0])
            if rng.random() < 0.5:
                local = name("b")
                lines.append("val %s: B = %s" % (local, literal))
                literal = local
            items.append(record)
            texts.append(literal)
        text = "[%s]" % ", ".join(texts)
        if texts and rng.random() < 0.3:
            local = name("l")
            lines.append("val %s: B[] = %s" % (local, text))
            text = local
        elif texts:
            text = settle(text, "B[]")
        return text, held(items, holder)

    def add(text, node):
        nodes.append(node)
        lines.append("val v%d: D = %s" % (len(nodes) - 1, text))

    for step in range(rng.randint(4, 10)):
        limit = len(nodes)
        forms = ["new", "new", "new", "spreadrec", "assign", "push", "number"] + ["function"] * direct
        form = rng.choice(forms) if limit > 1 else "new"
        if limit >= 7 and form in ("new", "function", "spreadrec"):
            form = "assign"
        if form == "new":
            n = rng.randint(1, 9)
            parts = [(f, value(k, limit, limit)) for f, k in fields]
            node = {"n": n}
            node.update({f: v for f, (_, v) in parts})
            add("{ %s }" % ", ".join(['"n": %d' % n] + ['"%s": %s' % (f, t) for f, (t, _) in parts]), node)
        elif form == "function":
            # The record is spelled out inside a function, from its parameters.
            mk, i, j = name("mk"), rng.randrange(limit), rng.randrange(limit)
            body, node = ['"n": d["n"] + 1'], {"n": nodes[i]["n"] + 1}
            for f, k in fields:
                pick = rng.choice([("d", nodes[i]), ("e", nodes[j])])
                if k in ("list", "nlist", "union"):
                    both = rng.random() < 0.5
                    text = "[d, e]" if both else "[%s]" % pick[0]
                    v = held([nodes[i], nodes[j]] if both else [pick[1]], limit)
                elif k == "map":
                    text, v = '{ "a": %s }' % pick[0], held({"a": pick[1]}, limit)
                elif k == "tuple":
                    text, v = "[%s, 2]" % pick[0], [pick[1], 2]
                elif k == "one":
                    text, v = pick
                elif k == "nested":
                    text, v = '{ "d": %s, "l": [e, d] }' % pick[0], {"d": pick[1], "l": held([nodes[j], nodes[i]], limit)}
                else:
                    text, v = '[{ "n": 3, "back": %s }]' % pick[0], held([{"n": 3, "back": pick[1]}], limit)
                body.append('"%s": %s' % (f, text))
                node[f] = v
            functions.append("val %s = (d: D, e: D): D => { %s }" % (mk, ", ".join(body)))
            add("%s(v%d, v%d)" % (mk, i, j), node)
        elif form == "spreadrec":
            i = rng.randrange(limit)
            n = rng.randint(1, 9)
            f, k = rng.choice(fields)
            text, v = value(k, i, limit)
            node = dict(nodes[i])
            node["n"] = n
            node[f] = v
            for f2, k2 in fields:
                if f2 != f and isinstance(node[f2], (list, dict)):
                    held(node[f2], limit)
            add('{ ...v%d, "n": %d, "%s": %s }' % (i, n, f, text), node)
        elif form == "assign":
            i = rng.randrange(1, limit)
            f, k = rng.choice(fields)
            text, v = value(k, i, i)
            lines.append('v%d["%s"] = %s' % (i, f, text))
            nodes[i][f] = v
        elif form == "push":
            i = rng.randrange(1, limit)
            options = [(f, k) for f, k in fields if k in ("list", "map", "nlist")]
            if not options:
                continue
            f, k = rng.choice(options)
            target = nodes[i][f]
            if target is None or floor.get(id(target), i) < 1:
                continue
            j = rng.randrange(min(i, floor.get(id(target), i)))
            if k == "map":
                key = "k%d" % rng.randint(0, 3)
                local = name("m")
                lines += ['val %s = v%d["%s"]' % (local, i, f), '%s["%s"] = v%d' % (local, key, j)]
                target[key] = nodes[j]
            else:
                local = name("p")
                lines.append('val %s = v%d["%s"]' % (local, i, f))
                lines.append("%s%s.push(v%d)" % ("if %s != null then " % local if k == "nlist" else "", local, j))
                target.append(nodes[j])
        else:
            i = rng.randrange(limit)
            n = rng.randint(10, 60)
            lines.append('v%d["n"] = %d' % (i, n))
            nodes[i]["n"] = n

    for i, node in enumerate(nodes):
        lines += ["print(toString(v%d))" % i, "print(toString(total(v%d)))" % i]
        out += [show(node), str(total_of(node, fields))]
    if rng.random() < 0.6:
        lines = ["val main = (): Null =>"] + ["  " + l for l in lines] + ["  return null", "main()"]
    code = BUILD_IMPORTS + "\n".join(decls + [build_total(fields)] + functions + lines) + "\n"
    return {"code": code, "expect": [(out, False)]}


BUILD_IMPORTS = """import { print } from "std/io"
import { toString } from "std/string"
import { reduce, for } from "std/iter"
import { push } from "std/array"
import { keys } from "std/object"
"""


# ---------------------------------------------------------------- matrix

MATRIX_ELEMS = {
    "Int32": ("Int32", lambda n: str(n)),
    "Float64": ("Float64", lambda n: "%d.5" % n),
    "String": ("String", lambda n: '"s%d"' % n),
    "Boolean": ("Boolean", lambda n: "true" if n % 2 else "false"),
    "map": ("{ String: Int32 }", lambda n: '{ "k": %d }' % n),
    "list": ("Int32[]", lambda n: "[%d]" % n),
}


def matrix_case(rng):
    """Loops over a list of lists that write elements while rows are replaced, shared and grown.
    No model: a reference compiler gives the output."""
    elem = rng.choice(sorted(MATRIX_ELEMS) + ["Int32", "Float64"])
    ty, make = MATRIX_ELEMS[elem]
    count = [0]

    def new():
        count[0] += 1
        return make(count[0] % 97)

    rows, width = rng.randint(2, 4), rng.randint(3, 5)

    def row(n=None):
        return "[%s]" % ", ".join(new() for _ in range(n or width))

    use_any = rng.random() < 0.15
    generic = rng.random() < 0.4
    decls = []
    if generic:
        decls += ["val put = <T>(a: T[][], i: Int32, j: Int32, v: T): Null =>",
                  "  if i < length(a) then",
                  "    if j < length(a[i]) then a[i][j] = v",
                  "  return null",
                  "val shift = <T>(a: T[][], k: Int32): Null =>",
                  "  range(1, width(a, k)).for(j => a[k][j] = a[k][j - 1])",
                  "  return null",
                  "val width = <T>(a: T[][], k: Int32): Int32 => length(a[k])"]
        # `width` must be declared before the functions that use it run; top-level functions are.
    lines = ["var m: %s[][] = [%s]" % (ty, ", ".join(row() for _ in range(rows)))]
    if rng.random() < 0.5:
        lines.append("val keep: " + ty + "[] = m[%d]" % rng.randrange(rows))
    else:
        lines.append("val keep: %s[] = %s" % (ty, row()))
    lines.append("var held: %s[] = m[%d]" % (ty, rng.randrange(rows)))
    if use_any:
        lines.append("val box: AnyVal = m")

    def ri():
        return rng.choice(["i", "i", "i", "%d" % rng.randrange(rows), "(i + 1) %% %d" % rows])

    def ci():
        return rng.choice(["j", "j", "j", "%d" % rng.randrange(width), "(j + 1) %% %d" % width])

    def guard(i, j, stmt):
        return ["if %s < length(m) then" % i, "  if %s < length(m[%s]) then %s" % (j, i, stmt)]

    def value():
        choice = rng.random()
        if choice < 0.6:
            return new()
        if elem == "Int32" and choice < 0.8:
            return "(j * 7 + i) % 11"
        return "keep[%d]" % rng.randrange(width)

    def op():
        count[0] += 1
        R, W, X, A = ["%s%d" % (c, count[0]) for c in "rwxa"]
        kind = rng.choice(["write"] * 6 + ["read"] * 5 + ["newrow", "alias", "local", "held", "grow", "outer",
                          "self", "empty", "writeheld", "writekeep"] + ["generic"] * (3 * generic) + ["any"] * (3 * use_any))
        i, j = ri(), ci()
        if kind == "write":
            return guard(i, j, "m[%s][%s] = %s" % (i, j, value()))
        if kind == "read":
            form = rng.choice(["index", "at", "range", "for", "bound"])
            if form == "index":
                return guard(i, j, "seen.push(m[%s][%s])" % (i, j))
            if form == "at":
                return ["val %s = m.at(%s)" % (R, i), "if %s != null then" % R, "  val %s = %s.at(%s)" % (X, R, j),
                        "  if %s != null then seen.push(%s)" % (X, X)]
            if form == "range":
                return ["if %s < length(m) then" % i,
                        "  range(0, length(m[%s])).for(c => seen.push(m[%s][c]))" % (i, i)]
            if form == "for":
                return ["if %s < length(m) then" % i, "  m[%s].for(x => seen.push(x))" % i]
            return ["if %s < length(m) then" % i, "  val %s = m[%s]" % (R, i),
                    "  val %s = %s" % (A, j),
                    "  if %s < length(%s) then" % (A, R), "    seen.push(%s[%s])" % (R, A),
                    "    m[%s] = %s" % (i, row()), "    seen.push(%s[%s])" % (R, A), "    %s[%s] = %s" % (R, A, new()),
                    "    if %s < length(m[%s]) then seen.push(m[%s][%s])" % (A, i, i, A)]
        if kind == "newrow":
            return ["if %s < length(m) then m[%s] = %s" % (i, i, row(rng.choice([None, None, 1, width + 2])))]
        if kind == "alias":
            k = ri()
            return ["if %s < length(m) then" % i, "  if %s < length(m) then m[%s] = m[%s]" % (k, i, k)]
        if kind == "local":
            return ["if %s < length(m) then" % i, "  val %s = m[%s]" % (R, i),
                    "  if %s < length(%s) then %s[%s] = %s" % (j, R, R, j, value())]
        if kind == "held":
            return ["if %s < length(m) then held = m[%s]" % (i, i)]
        if kind == "writeheld":
            return ["if %s < length(held) then held[%s] = %s" % (j, j, value())]
        if kind == "writekeep":
            return ["if %s < length(keep) then keep[%s] = %s" % (j, j, value())]
        if kind == "grow":
            target = rng.choice(["m[%s]" % i, "held", "keep"])
            guard_i = "%s < length(m) && " % i if target.startswith("m[") else ""
            return ["if %slength(%s) < 40 then %s.push(%s)" % (guard_i, target, target, new())]
        if kind == "outer":
            return ["if length(m) < 8 then m.push(%s)" % rng.choice([row(), "held", "keep", "m[0]"])]
        if kind == "self":
            k = ri()
            return ["if %s < length(m) then" % i, "  if %s < length(m) then" % k,
                    "    val %s = m[%s]" % (R, i), "    val %s = m[%s]" % (W, k),
                    "    range(0, length(%s)).for(c =>" % R,
                    "      if c < length(%s) then %s[c] = %s[(c + 1) %% length(%s)]" % (W, W, R, R), "    )"]
        if kind == "empty":
            return ["if %s < length(m) then m[%s] = m[%s].slice(0, %d)" % (i, i, i, rng.choice([0, 1, 2]))]
        if kind == "generic":
            if rng.random() < 0.7:
                return ["put(m, %s, %s, %s)" % (i, j, value())]
            return ["if %s < length(m) then shift(m, %s)" % (i, i)]
        return ["if box is %s[][] then" % ty,
                "  if %s < length(box) then" % i,
                "    if %s < length(box[%s]) then" % (j, i),
                "      box[%s][%s] = %s" % (i, j, value()),
                "      seen.push(box[%s][%s])" % (i, j)]

    for n in range(rng.randint(1, 3)):
        fn = "run%d" % n
        inner = []
        for _ in range(rng.randint(1, 4)):
            inner += op()
        outer_ops = op() if rng.random() < 0.4 else []
        lines.append("val seen%d: %s[] = []" % (n, ty))
        body = ["val seen = seen%d" % n,
                "range(0, %d).for(i =>" % rng.randint(2, rows + 1)]
        body += ["  " + l.replace("j", "0") for l in outer_ops]
        body.append("  range(0, %d).for(j =>" % rng.randint(3, width + 2))
        body += ["    " + l for l in inner]
        body += ["    return null", "  )", "  return null", ")"]
        lines.append("val %s = (): Null =>" % fn)
        lines += ["  " + l for l in body] + ["  return null"]
        lines += ["%s()" % fn, "print(toString(seen%d))" % n, "print(toString(m))",
                  "print(toString(held))", "print(toString(keep))"]
    if rng.random() < 0.6:
        lines = ["val main = (): Null =>"] + ["  " + l for l in lines] + ["  return null", "main()"]
    return {"code": MATRIX_IMPORTS + "\n".join(decls + lines) + "\n", "differential": True}


MATRIX_IMPORTS = """import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
import { push, length, at, slice } from "std/array"
"""


# ---------------------------------------------------------------- inner

def inner_case(rng):
    """Self-recursive and mutually recursive inner functions over recursive record types, called
    repeatedly. Run with --asan to see leaks."""
    shape = rng.choice(["list", "nlist", "option", "map", "mutual"])
    decls = {"list": 'type T = { "kids": T[], "n": Int32 }',
             "nlist": 'type T = { "kids": T[] | Null, "n": Int32 }',
             "option": 'type T = { "kids": T | Null, "n": Int32 }',
             "map": 'type T = { "kids": { String: T }, "n": Int32 }',
             "mutual": 'type B = { "t": T | Null }\ntype T = { "kids": B[], "n": Int32 }'}[shape]

    def tree(depth):
        kids = [tree(depth - 1) for _ in range(rng.randint(0, 2 if depth else 0))]
        n = rng.randint(1, 9)
        if shape == "list":
            return {"kids": kids, "n": n}
        if shape == "nlist":
            return {"kids": kids or rng.choice([None, []]), "n": n}
        if shape == "option":
            return {"kids": kids[0] if kids else None, "n": n}
        if shape == "map":
            return {"kids": {"k%d" % i: k for i, k in enumerate(kids)}, "n": n}
        return {"kids": [{"t": k} for k in kids], "n": n}

    def children(node):
        k = node["kids"]
        if shape in ("list", "nlist"):
            return k or []
        if shape == "option":
            return [] if k is None else [k]
        if shape == "map":
            return list(k.values())
        return [b["t"] for b in k]

    def visit_each(x, call):
        """Lines of an inner function that calls `call` on every child of x."""
        if shape == "list":
            return ['%s["kids"].for(k => %s)' % (x, call("k"))]
        if shape == "nlist":
            return ['val ks = %s["kids"]' % x, "if ks != null then ks.for(k => %s)" % call("k")]
        if shape == "option":
            return ['val k = %s["kids"]' % x, "if k != null then %s" % call("k")]
        if shape == "map":
            return ['val ks = %s["kids"]' % x, "keys(ks).for(key =>", "  val k = ks[key]",
                    "  if k != null then %s" % call("k"), "  return null", ")"]
        return ['%s["kids"].for(b =>' % x, '  val k = b["t"]', "  if k != null then %s" % call("k"),
                "  return null", ")"]

    mode = rng.choice(["self", "mutual", "selfrec", "closure"])
    acc = rng.choice(["int", "list", "record"])
    start = {"int": "var total: Int32 = 0", "list": "val total: Int32[] = []", "record": 'val total: T = { "kids": %s, "n": 0 }' %
             {"list": "[]", "nlist": "null", "option": "null", "map": "{}", "mutual": "[]"}[shape]}[acc]
    add = {"int": 'total = total + x["n"]', "list": 'total.push(x["n"])', "record": 'total["n"] = total["n"] + x["n"]'}[acc]
    read = {"int": "total", "list": "total.reduce(0, (a, b) => a + b)", "record": 'total["n"]'}[acc]
    body = [start]
    if mode == "mutual":
        body += ["val visit = (x: T): Null =>", "  %s" % add]
        body += ["  " + l for l in visit_each("x", lambda k: "other(%s)" % k)] + ["  return null"]
        body += ["val other = (x: T): Null =>", "  %s" % add]
        body += ["  " + l for l in visit_each("x", lambda k: "visit(%s)" % k)] + ["  return null"]
    else:
        body += ["val visit = (x: T): Null =>", "  %s" % add]
        body += ["  " + l for l in visit_each("x", lambda k: "visit(%s)" % k)] + ["  return null"]
    if mode == "closure":
        body += ["val start = (): Null => visit(t)", "start()"]
    else:
        body += ["visit(t)"]
    if mode == "selfrec":
        # returns a record the recursion built
        body += ["val count = (x: T, d: Int32): T =>", "  if d == 0 then return x", "  return count(x, d - 1)",
                 'return %s + count(t, 3)["n"]' % read]
    else:
        body += ["return %s" % read]

    def total(node):
        return node["n"] + sum(total(c) for c in children(node))

    t = tree(3)
    expected = total(t) + (t["n"] if mode == "selfrec" else 0)
    calls = rng.randint(1, 4)
    lines = [decls, "val walk = (t: T): Int32 =>"] + ["  " + l for l in body]
    lines += ["val tree: T = %s" % lin(t)] + ["print(toString(walk(tree)))"] * calls
    lines += ["print(toString(tree))"]
    out = [str(expected)] * calls + [show(t)]
    imports = 'import { print } from "std/io"\nimport { toString } from "std/string"\nimport { for, reduce } from "std/iter"\nimport { push } from "std/array"\nimport { keys } from "std/object"\n'
    return {"code": imports + "\n".join(lines) + "\n", "expect": [(out, False)]}


# ---------------------------------------------------------------- literal

LITERAL_FIELDS = {
    "tree": "Tree | Null",
    "trees": "Tree[]",
    "tmap": "{ String: Tree }",
    "rec": '{ "a": Int32, "s": String }',
    "deep": '{ "t": Tree | Null }',
    "nums": "Int32[]",
    "counts": "{ String: Int32 }",
    "text": "String",
    "xy": '"x" | "y"',
    "digit": "1 | 2",
}

LITERAL_UNIONS = {"xy": ["x", "y"], "digit": [1, 2]}


def literal_case(rng):
    """Literals and variables of a variant, put where the sum, a nullable or a wider union is expected,
    then printed whole, written through another name and printed again."""
    fields = [("f%d" % i, rng.choice(["tree", "tree", "trees"] + sorted(LITERAL_FIELDS))) for i in range(rng.randint(1, 3))]
    if rng.random() < 0.6:
        fields.append(("u", rng.choice(sorted(LITERAL_UNIONS))))
    decls = ['type Leaf = { "type": "leaf", "n": Int32 }',
             "type Node = { %s }" % ", ".join(['"type": "node"'] + ['"%s": %s' % (n, LITERAL_FIELDS[k]) for n, k in fields]
                                            + ['"n": Int32']),
             "type Tree = Leaf | Node", 'type Other = { "o": Int32 }']
    lines = []
    count = [0]

    def name():
        count[0] += 1
        return "v%d" % count[0]

    def bind(ty, text):
        v = name()
        lines.append("val %s: %s = %s" % (v, ty, text))
        return v

    def tree(depth):
        """(source text, value) of a Tree; sometimes a variable."""
        n = rng.randint(1, 9)
        if depth <= 0 or rng.random() < 0.3:
            text, value, variant = '{ "type": "leaf", "n": %d }' % n, {"type": "leaf", "n": n}, "Leaf"
        else:
            parts = [(f, field(k, depth - 1)) for f, k in fields]
            value = {"type": "node"}
            value.update({f: v for f, (_, v) in parts})
            value["n"] = n
            text = "{ %s }" % ", ".join(['"type": "node"'] + ['"%s": %s' % (f, t) for f, (t, _) in parts] + ['"n": %d' % n])
            variant = "Node"
        if rng.random() < 0.35:
            text = bind(rng.choice([variant, variant, "Tree"]), text)
        return text, value

    def several(depth, lo=0):
        return [tree(depth) for _ in range(rng.randint(lo, 2))]

    def field(kind, depth):
        if kind == "tree":
            return ("null", None) if rng.random() < 0.25 else tree(depth)
        if kind in ("trees", "tmap"):
            items = several(depth)
            if kind == "trees":
                return "[%s]" % ", ".join(t for t, _ in items), [v for _, v in items]
            text = "{ %s }" % ", ".join('"k%d": %s' % (i, t) for i, (t, _) in enumerate(items)) if items else "{}"
            return text, {"k%d" % i: v for i, (_, v) in enumerate(items)}
        if kind == "deep":
            t, v = field("tree", depth)
            return '{ "t": %s }' % t, {"t": v}
        if kind in LITERAL_UNIONS:
            value = rng.choice(LITERAL_UNIONS[kind])
            return lin(value), value
        value = {"rec": {"a": rng.randint(1, 9), "s": "r"}, "nums": [rng.randint(1, 9)],
                 "counts": {"c": rng.randint(1, 9)}, "text": "x%d" % rng.randint(1, 9)}[kind]
        return lin(value), value

    out = []
    for _ in range(rng.randint(1, 3)):
        slot = rng.choice(["Tree", "Tree | Null", "Tree | Null", "Tree | Int32", "Tree | String", "Tree | Other",
                           "Tree | Other | Null"])
        outer = rng.choice(["plain", "inline", "inline", "named", "map", "tuple", "list", "listrec", "maprec"])
        text, value = tree(rng.randint(1, 3))
        v = name()
        if outer == "plain":
            ty, lit, val = slot, text, value
        elif outer == "inline":
            ty, lit, val = '{ "t": %s }' % slot, '{ "t": %s }' % text, {"t": value}
        elif outer == "named":
            decls.append('type W%s = { "t": %s, "z": Int32 }' % (v, slot))
            ty, lit, val = "W%s" % v, '{ "t": %s, "z": 1 }' % text, {"t": value, "z": 1}
        elif outer == "map":
            ty, lit, val = "{ String: %s }" % slot, '{ "k": %s }' % text, {"k": value}
        elif outer == "tuple":
            ty, lit, val = "[%s, Int32]" % slot, "[%s, 2]" % text, [value, 2]
        elif outer == "list":
            ty, lit, val = "(%s)[]" % slot, "[%s]" % text, [value]
        elif outer == "listrec":
            ty, lit, val = '{ "t": %s }[]' % slot, '[{ "t": %s }]' % text, [{"t": value}]
        else:
            ty, lit, val = '{ String: { "t": %s } }' % slot, '{ "k": { "t": %s } }' % text, {"k": {"t": value}}
        how = rng.choice(["val", "val", "argument", "returned", "assign", "push"])
        if how == "argument":
            lines.append("val id%s = (x: %s): %s => x" % (v, ty, ty))
            lines.append("val %s = id%s(%s)" % (v, v, lit))
        elif how == "returned":
            lines.append("val mk%s = (): %s => %s" % (v, ty, lit))
            lines.append("val %s = mk%s()" % (v, v))
        elif how == "assign" and outer == "inline":
            lines.append('val %s: %s = { "t": { "type": "leaf", "n": 0 } }' % (v, ty))
            lines.append('%s["t"] = %s' % (v, text))
        elif how == "push" and outer in ("list", "listrec"):
            lines.append("val %s: %s = []" % (v, ty))
            lines.append("%s.push(%s)" % (v, lit[1:-1]))
        else:
            lines.append("val %s: %s = %s" % (v, ty, lit))
        lines.append("print(toString(%s))" % v)
        out.append(show(val))
        if rng.random() < 0.8:
            write_below(rng, fields, v, outer, val, lines, out)
    if rng.random() < 0.6:
        lines = ["val main = (): Null =>"] + ["  " + l for l in lines] + ["  return null", "main()"]
    code = 'import { print } from "std/io"\nimport { toString } from "std/string"\nimport { push } from "std/array"\n'
    return {"code": code + "\n".join(decls + lines) + "\n", "expect": [(out, False)]}


def write_below(rng, fields, v, outer, val, lines, out):
    """Writes a field of the node held in v, or of a node below it, through another name."""
    path, node = {"plain": (v, lambda: val), "inline": ('%s["t"]' % v, lambda: val["t"]),
                  "named": ('%s["t"]' % v, lambda: val["t"]), "map": ('%s["k"]' % v, lambda: val["k"]),
                  "tuple": ("%s[0]" % v, lambda: val[0]), "list": ("%s[0]" % v, lambda: val[0]),
                  "listrec": ('%s[0]["t"]' % v, lambda: val[0]["t"]), "maprec": (None, lambda: val["k"]["t"])}[outer]
    node = node()
    if not isinstance(node, dict) or node.get("type") != "node":
        return
    body = []
    if outer == "maprec":
        body += ['val h%s = %s["k"]' % (v, v), "if h%s != null then" % v]
        path = 'h%s["t"]' % v
    indent = "  " if outer == "maprec" else ""
    body.append("%sval g%s = %s" % (indent, v, path))
    body.append("%sif g%s is Node then" % (indent, v))
    indent += "  "
    name = "g%s" % v
    below = [f for f, k in fields if k == "tree" and isinstance(node[f], dict) and node[f]["type"] == "node"]
    if below and rng.random() < 0.4:
        f = rng.choice(below)
        body += ['%sval c%s = %s["%s"]' % (indent, v, name, f), "%sif c%s is Node then" % (indent, v)]
        indent += "  "
        name, node = "c%s" % v, node[f]
    targets = [(f, k) for f, k in fields if k in LITERAL_UNIONS or k == "text"] + [("n", "n")]
    field, kind = rng.choice(targets[:-1] * 3 + targets[-1:])
    new = {"xy": rng.choice(["x", "y"]), "digit": rng.choice([1, 2]), "text": "w", "n": rng.randint(10, 99)}[kind]
    how = rng.choice(["direct", "function", "closure", "list", "map"])
    target = {"direct": name, "function": "x", "closure": name, "list": "es%s[0]" % v, "map": "d"}[how]
    write = '%s["%s"] = %s' % (target, field, lin(new))
    if how == "function":
        body = ["val set%s = (x: Node): Null =>" % v, "  " + write, "  return null"] + body
        body.append("%sset%s(%s)" % (indent, v, name))
    elif how == "closure":
        body += ["%sval set = (): Null =>" % indent, "%s  %s" % (indent, write), "%s  return null" % indent,
                 "%sset()" % indent]
    elif how == "list":
        body += ["%sval es%s: Node[] = [%s]" % (indent, v, name), indent + write]
    elif how == "map":
        body += ['%sval ms: { String: Node } = { "k": %s }' % (indent, name), '%sval d = ms["k"]' % indent,
                 "%sif d != null then" % indent, "%s  %s" % (indent, write)]
    else:
        body.append(indent + write)
    node[field] = new
    lines.extend(body + ["print(toString(%s))" % v])
    out.append(show(val))


# ---------------------------------------------------------------- escape

def escape_case(rng):
    """Local functions that leave the function that made them: stored in records, lists and maps,
    returned through several makers, passed on by themselves, and called later."""
    lines = []
    count = [0]

    def name(stem):
        count[0] += 1
        return "%s%d" % (stem, count[0])

    decls = ["type Fn = (Int32) => Int32", 'type H = { "f": Fn }',
             "val apply = (f: Fn, k: Int32): Int32 => f(k)"]
    state = {"c": 1, "l": [2]}
    body = ["var c: Int32 = 1", "val l: Int32[] = [2]", "val fs: Fn[] = []", "val m: { String: Fn } = {}",
            "val hs: H[] = []"]
    stored = []   # (call expression, python function)
    values = []   # (local function name, python function)

    def atom():
        """(source, python) of an Int32 expression in terms of k and the enclosing variables."""
        choice = rng.randrange(4)
        if choice == 0:
            return "k", lambda k: k
        if choice == 1:
            return "c", lambda k: state["c"]
        if choice == 2:
            return "l[0]", lambda k: state["l"][0]
        n = rng.randint(1, 9)
        return str(n), lambda k, n=n: n

    def function():
        """Defines a local function; returns its name and Python twin."""
        f = name("f")
        a_src, a = atom()
        shape = rng.choice(["plain", "calls", "self", "selfvalue", "made", "made2", "writes"])
        if shape == "calls" and not values:
            shape = "plain"
        if shape == "plain":
            body.append("val %s = (k: Int32): Int32 => k + %s" % (f, a_src))
            py = lambda k, a=a: k + a(k)
        elif shape == "calls":
            g, gp = rng.choice(values)
            how = rng.choice(["call", "apply", "list"])
            expr = {"call": "%s(k)" % g, "apply": "apply(%s, k)" % g, "list": "[%s][0](k)" % g}[how]
            body.append("val %s = (k: Int32): Int32 => %s + %s" % (f, expr, a_src))
            py = lambda k, gp=gp, a=a: gp(k) + a(k)
        elif shape in ("self", "selfvalue"):
            rec = "%s(k - 1)" % f if shape == "self" else "apply(%s, k - 1)" % f
            body.append("val %s = (k: Int32): Int32 => if k <= 0 then %s else %s + 1" % (f, a_src, rec))
            py = lambda k, a=a: (a(k) if k <= 0 else None)

            def py(k, a=a):
                return a(min(k, 0)) + max(k, 0)
        elif shape in ("made", "made2"):
            mk = name("mk")
            used = rng.choice(values) if values and rng.random() < 0.6 else None
            inner = "%s(k) + n" % used[0] if used else "%s + n" % a_src
            gp = used[1] if used else a
            if shape == "made":
                body.extend(["val %s = (n: Int32): Fn =>" % mk, "  return (k: Int32): Int32 => %s" % inner])
                call = "%s(%d)"
            else:
                body.extend(["val %s = (n: Int32): (() => Fn) =>" % mk,
                             "  return (): Fn => (k: Int32): Int32 => %s" % inner])
                call = "%s(%d)()"
            n = rng.randint(1, 9)
            body.append("val %s = %s" % (f, call % (mk, n)))
            py = lambda k, gp=gp, n=n: gp(k) + n
        else:
            body.extend(["val %s = (k: Int32): Int32 =>" % f, "  c = c + 1", "  return k + c"])

            def py(k):
                state["c"] += 1
                return k + state["c"]
        values.append((f, py))
        return f, py

    out = []
    for _ in range(rng.randint(3, 7)):
        f, py = function()
        where = rng.choice(["list", "map", "record", "records", "direct", "factory"])
        if where == "list":
            i = sum(1 for e, _ in stored if e.startswith("fs["))
            body.append("fs.push(%s)" % f)
            stored.append(("fs[%d](%%s)" % i, py))
        elif where == "map":
            key = name("k")
            body.append('m["%s"] = %s' % (key, f))
            stored.append(('(m["%s"] ?? %s)(%%s)' % (key, f), py))
        elif where == "record":
            h = name("h")
            body.append('val %s: H = { "f": %s }' % (h, f))
            stored.append(('%s["f"](%%s)' % h, py))
        elif where == "records":
            i = sum(1 for e, _ in stored if e.startswith("hs["))
            body.append('hs.push({ "f": %s })' % f)
            stored.append(('hs[%d]["f"](%%s)' % i, py))
        elif where == "factory":
            g = name("g")
            body.extend(["val %s_of = (): Fn => %s" % (g, f), "val %s = %s_of()" % (g, g)])
            stored.append(("%s(%%s)" % g, py))
        else:
            stored.append(("%s(%%s)" % f, py))

    calls = []
    for _ in range(rng.randint(3, 8)):
        if rng.random() < 0.15:
            n = rng.randint(2, 20)
            calls.append(("assign", n))
        elif rng.random() < 0.1:
            calls.append(("elem", rng.randint(2, 20)))
        else:
            calls.append(("call", rng.choice(stored), rng.randint(0, 4), rng.choice(["plain", "lambda", "apply"])))
    escape = rng.choice(["here", "lambda", "returned"])
    runs = []
    for call in calls:
        if call[0] == "assign":
            runs.append("c = %d" % call[1])
            state["c"] = call[1]
        elif call[0] == "elem":
            runs.append("l[0] = %d" % call[1])
            state["l"][0] = call[1]
        else:
            _, (expr, py), k, how = call
            v = name("r")
            if how == "plain":
                runs.append("print(toString(%s))" % (expr % k))
            elif how == "lambda":
                runs.extend(["val %s = (): Int32 => %s" % (v, expr % k), "print(toString(%s()))" % v])
            else:
                runs.append("print(toString(apply((j: Int32): Int32 => %s, %d)))" % (expr % "j", k))
            out.append(str(py(k)))
    if escape == "here":
        main = ["val main = (): Null =>"] + ["  " + l for l in body + runs] + ["  return null", "main()"]
    elif escape == "lambda":
        main = (["val main = (): Null =>"] + ["  " + l for l in body] + ["  val run = (): Null =>"]
                + ["    " + l for l in runs] + ["    return null", "  run()", "  return null", "main()"])
    else:
        main = (["val build = (): (() => Null) =>"] + ["  " + l for l in body] + ["  return (): Null =>"]
                + ["    " + l for l in runs] + ["    return null", "val later = build()", "later()"])
    imports = 'import { print } from "std/io"\nimport { toString } from "std/string"\nimport { push } from "std/array"\n'
    return {"code": imports + "\n".join(decls + main) + "\n", "expect": [(out, False)]}


# ---------------------------------------------------------------- retype

# field -> (declared in D, initial literals, values written later, what W may declare instead)
RETYPE_FIELDS = {
    "s": ("String", ['"a"'], ['"b"'], ["String | Null", "String | Int32"]),
    "k": ('"x" | "y"', ['"x"'], ['"y"'], ["String", '"x" | "y" | Null']),
    "g": ('"g"', ['"g"'], ['"g"'], ["String"]),
    "o": ("Int32 | Null", ["1", "null"], ["5"], ["Int32 | String | Null"]),
    "i": ("Int32", ["2"], ["6"], ["Int32 | Null", "Int64"]),
    "e": ('{ "a": Int32, "b": String }', ['{ "a": 3, "b": "c" }'], ['{ "a": 4, "b": "d" }'],
          ['{ "a": Int32 }', '{ "a": Int32 | Null, "b": String }']),
    "l": ("Int32[]", ["[1]", "[]"], ["[2, 3]"], ["(Int32 | Null)[]"]),
}

RETYPE_SHAPES = ["flat", "null", "null", "union", "list", "map", "tuple"]


def retype_case(rng):
    """A record bound, passed, returned and stored as a type with fewer or wider fields, then read
    and written from both sides."""
    shape = rng.choice(RETYPE_SHAPES)
    fields = rng.sample(sorted(RETYPE_FIELDS), rng.randint(1, 4))
    wide = {}
    for f in fields:
        r = rng.random()
        if r < 0.35:
            continue
        wide[f] = rng.choice(RETYPE_FIELDS[f][3]) if r < 0.6 else RETYPE_FIELDS[f][0]

    def declare(name, types):
        parts = ['"n": Int32'] + ['"%s": %s' % (f, t) for f, t in types]
        inner = {"flat": None, "null": "%s | Null", "union": "%s | Int32", "list": "%s[]",
                 "map": "{ String: %s }", "tuple": "[%s | Null, Int32]"}[shape]
        if inner:
            parts.append('"in": %s' % (inner % name))
        return "type %s = { %s }" % (name, ", ".join(parts))

    decls = [declare("D", [(f, RETYPE_FIELDS[f][0]) for f in fields]),
             declare("W", [(f, wide[f]) for f in fields if f in wide])]

    def value(depth):
        parts = ['"n": %d' % rng.randint(1, 9)] + ['"%s": %s' % (f, rng.choice(RETYPE_FIELDS[f][1])) for f in fields]
        deeper = depth > 0 and rng.random() < 0.75
        if shape == "null":
            parts.append('"in": %s' % (value(depth - 1) if deeper else "null"))
        elif shape == "union":
            parts.append('"in": %s' % (value(depth - 1) if deeper else "7"))
        elif shape == "list":
            parts.append('"in": [%s]' % ", ".join(value(depth - 1) for _ in range(rng.randint(1, 2) if deeper else 0)))
        elif shape == "map":
            parts.append('"in": %s' % ('{ "k": %s }' % value(depth - 1) if deeper else "{}"))
        elif shape == "tuple":
            parts.append('"in": [%s, 2]' % (value(depth - 1) if deeper else "null"))
        return "{ %s }" % ", ".join(parts)

    count = [0]

    def name():
        count[0] += 1
        return "a%d" % count[0]

    lines = ["val d: D = %s" % value(rng.randint(0, 3))]
    views = [("d", "D")]
    funcs = []

    def write(x, ty, indent, depth):
        """Statements writing a field of x, or of a record below it."""
        if shape != "flat" and depth < 2 and rng.random() < 0.35:
            c = name()
            if shape == "null":
                head = ['val %s = %s["in"]' % (c, x), "if %s != null then" % c]
            elif shape == "union":
                head = ['val %s = %s["in"]' % (c, x), "if %s is Int32 then" % c, '  print("i")', "else"]
            elif shape == "list":
                head = ['if length(%s["in"]) > 0 then' % x]
            elif shape == "map":
                head = ['val %s = %s["in"]["k"]' % (c, x), "if %s != null then" % c]
            else:
                head = ['val %s = %s["in"][0]' % (c, x), "if %s != null then" % c]
            below = []
            if shape == "list":
                below = ['val %s = %s["in"][0]' % (c, x)]
            body = below + write(c, ty, "", depth + 1)
            return [indent + l for l in head] + [indent + "  " + l for l in body]
        usable = fields if ty == "D" else [f for f in fields if f in wide]
        if usable and rng.random() < 0.75:
            f = rng.choice(usable)
            new = rng.choice(RETYPE_FIELDS[f][2])
            if f == "e" and ty == "W" and wide[f] == '{ "a": Int32 }':
                return ['%s%s["e"]["a"] = 8' % (indent, x)]
            return ['%s%s["%s"] = %s' % (indent, x, f, new)]
        return ['%s%s["n"] = %d' % (indent, x, rng.randint(10, 99))]

    for _ in range(rng.randint(2, 8)):
        r = rng.random()
        source, ty = rng.choice(views)
        if r < 0.5:
            how = rng.choice(["val", "val", "param", "returned", "list", "record", "map", "tuple", "var", "closure"])
            v = name()
            if ty == "W":
                how = rng.choice(["val", "param", "returned", "list", "record"])
            if how == "val":
                lines.append("val %s: W = %s" % (v, source))
            elif how == "var":
                lines.append("var %s: W = %s" % (v, source))
            elif how == "param":
                funcs += ["val use_%s = (x: W): Null =>" % v, "  print(x)"] + (write("x", "W", "  ", 0) if rng.random() < 0.25 else []) + ["  print(x)",
                                                                                                    "  return null"]
                lines.append("use_%s(%s)" % (v, source))
                continue
            elif how == "returned":
                funcs.append("val as_%s = (x: %s): W => x" % (v, ty))
                lines.append("val %s = as_%s(%s)" % (v, v, source))
            elif how == "list":
                lines += ["val %s_l: W[] = [%s]" % (v, source), "val %s = %s_l[0]" % (v, v)]
            elif how == "record":
                lines += ['val %s_r: { "h": W } = { "h": %s }' % (v, source), 'val %s = %s_r["h"]' % (v, v)]
            elif how == "map":
                lines += ['val %s_m: { String: W } = { "k": %s }' % (v, source), 'val %s_g = %s_m["k"]' % (v, v),
                          "print(%s_g)" % v]
                lines.append("if %s_g != null then" % v)
                lines += write("%s_g" % v, "W", "  ", 0)
                lines.append("print(%s_m)" % v)
                continue
            elif how == "tuple":
                lines += ["val %s_t: [W, Int32] = [%s, 1]" % (v, source), "val %s = %s_t[0]" % (v, v)]
            else:
                lines += ["val %s_h = (): W => %s" % (v, source), "val %s = %s_h()" % (v, v)]
            views.append((v, "W"))
            lines.append("print(%s)" % v)
        elif r < 0.85:
            lines += write(source, ty, "", 0)
            lines.append("print(%s)" % source)
        else:
            lines.append("print(%s)" % rng.choice(views)[0])
    lines += ["print(%s)" % v for v, _ in views]
    if rng.random() < 0.6:
        lines = ["val main = (): Null =>"] + ["  " + l for l in lines] + ["  return null", "main()"]
    code = 'import { print } from "std/io"\nimport { push, length } from "std/array"\n'
    return {"code": code + "\n".join(decls + funcs + lines) + "\n", "differential": True}


# ---------------------------------------------------------------- slices

SLICE_TYPES = {"Int32": lambda k: k, "String": lambda k: "s%d" % k, "E": lambda k: {"id": k},
               "Int32[]": lambda k: [k]}


def slices_case(rng):
    """Lists cut by slice, take and drop while other names, maps, records and closures hold them, and
    while they are walked."""
    ty = rng.choice(sorted(SLICE_TYPES))
    new = SLICE_TYPES[ty]
    env, places, closures, lines, out = {}, [], [], [], []
    count = [0]

    def name(stem="x"):
        count[0] += 1
        return "%s%d" % (stem, count[0])

    def get(place):
        n, kind = place
        return env[n] if kind in ("val", "var") else env[n]["l" if kind == "record" else "k"]

    def put(place, value):
        n, kind = place
        if kind == "var":
            env[n] = value
        else:
            env[n]["l" if kind == "record" else "k"] = value

    def read(place):
        """(lines, expression) giving the list held in place."""
        n, kind = place
        if kind in ("val", "var"):
            return [], n
        if kind == "record":
            return [], '%s["l"]' % n
        t = name("t")
        return ['val %s: %s[] = %s["k"] ?? []' % (t, ty, n)], t

    def declare(kind, text, value):
        n = name()
        if kind == "val":
            lines.append("val %s: %s[] = %s" % (n, ty, text))
            env[n] = value
        elif kind == "var":
            lines.append("var %s: %s[] = %s" % (n, ty, text))
            env[n] = value
        elif kind == "record":
            lines.append('val %s: { "l": %s[] } = { "l": %s }' % (n, ty, text))
            env[n] = {"l": value}
        else:
            lines.append('val %s: { String: %s[] } = { "k": %s }' % (n, ty, text))
            env[n] = {"k": value}
        places.append((n, kind))
        return (n, kind)

    def cut(expr, value):
        """(expression, new list) of a random cut of the list expr."""
        size = len(value)
        how = rng.choice(["slice", "slice", "take", "drop", "drop", "tail"])
        a, b = rng.randint(-2, size + 1), rng.randint(-2, size + 1)
        if how == "slice":
            lo = max(0, min(size, a if a >= 0 else size + a))
            hi = max(0, min(size, b if b >= 0 else size + b))
            return "slice(%s, %d, %d)" % (expr, a, b), value[lo:hi]
        if how == "tail":
            lo = max(0, min(size, a if a >= 0 else size + a))
            return "slice(%s, %d)" % (expr, a), value[lo:]
        n = rng.randint(0, size + 1)
        if rng.random() < 0.3:
            n = rng.choice([0, 1])
        if how == "take":
            return "take(%s, %d)" % (expr, n), value[:n]
        return "drop(%s, %d)" % (expr, n), value[n:]

    def shown(v):
        return show(v, False)

    for _ in range(rng.randint(1, 3)):
        items = [new(rng.randint(1, 99)) for _ in range(rng.randint(1, 6))]
        declare(rng.choice(["val", "var", "var", "record", "map"]), lin(items), items)

    for _ in range(rng.randint(4, 16)):
        source = rng.choice(places)
        before, expr = read(source)
        value = get(source)
        form = rng.choice(["cut", "cut", "cut", "recut", "recut", "set", "through", "push", "walk", "walk",
                           "closure", "call", "print", "held"])
        lines.extend(before)
        k = rng.randint(100, 999)
        if form == "cut":
            text, result = cut(expr, value)
            declare(rng.choice(["val", "var", "record", "map"]), text, result)
        elif form == "recut":
            targets = [p for p in places if p[1] != "val"]
            if not targets:
                continue
            target = rng.choice([source, source, rng.choice(targets)])
            if target[1] == "val":
                target = rng.choice(targets)
            text, result = cut(expr, value)
            n, kind = target
            left = {"var": n, "record": '%s["l"]' % n, "map": '%s["k"]' % n}[kind]
            lines.append("%s = %s" % (left, text))
            put(target, result)
        elif form == "set" and value:
            i = rng.randrange(len(value))
            lines.append("%s[%d] = %s" % (expr, i, lin(new(k))))
            value[i] = new(k)
        elif form == "through" and value and ty in ("E", "Int32[]"):
            i = rng.randrange(len(value))
            if ty == "E":
                lines.append('%s[%d]["id"] = %d' % (expr, i, k))
                value[i]["id"] = k
            else:
                lines.append("%s[%d].push(%d)" % (expr, i, k))
                value[i].append(k)
        elif form == "push" and len(value) < 12:
            lines.append("%s.push(%s)" % (expr, lin(new(k))))
            value.append(new(k))
        elif form == "walk" and value:
            x = name("e")
            body = ["print(toString(%s))" % x]
            inner = rng.choice(["print", "keep", "reassign", "write-cut"])
            # The body runs once per element of the list the walk began with.
            targets = [p for p in places if p[1] == "var"]
            target = rng.choice(targets) if targets else None
            if inner == "reassign" and not target:
                inner = "print"
            if inner == "reassign":
                body.append("%s = drop(%s, 1)" % (target[0], target[0]))
                for element in list(value):
                    out.append(shown(element) if ty != "String" else element)
                    put(target, get(target)[1:])
            else:
                c = name("c")
                how = rng.choice(["take", "drop"])
                n = rng.randint(0, len(value))
                body.append("val %s = %s(%s, %d)" % (c, how, expr, n))
                if inner == "write-cut":
                    body.append("if length(%s) > 0 then %s[0] = %s" % (c, c, lin(new(k))))
                body.append("print(toString(%s))" % c)
                for element in list(value):
                    out.append(shown(element) if ty != "String" else element)
                    piece = value[:n] if how == "take" else value[n:]
                    if inner == "write-cut" and piece:
                        piece[0] = new(k)
                    out.append(shown(piece))
            lines.append("%s.for(%s =>" % (expr, x))
            lines.extend("  " + l for l in body)
            lines.append("  return null")
            lines.append(")")
        elif form == "closure":
            f = name("f")
            targets = [p for p in places if p[1] == "var"]
            if targets and rng.random() < 0.5:
                target = rng.choice(targets)
                lines.extend(["val %s = (): Null =>" % f, "  %s = drop(%s, 1)" % (target[0], target[0]),
                              "  return null"])
                closures.append((f, "cut", target))
            else:
                t = name("h")
                lines.append("val %s = %s" % (t, expr))
                lines.append("val %s = (): Null => print(toString(%s))" % (f, t))
                closures.append((f, "show", value))
        elif form == "call" and closures:
            f, kind, what = rng.choice(closures)
            lines.append("%s()" % f)
            if kind == "cut":
                put(what, get(what)[1:])
            else:
                out.append(shown(what))
        elif form == "held":
            f = name("g")
            text, result = cut("l", value)
            lines.append("val %s = (l: %s[]): %s[] => %s" % (f, ty, ty, text))
            declare(rng.choice(["val", "var", "record"]), "%s(%s)" % (f, expr), result)
        else:
            lines.append("print(toString(%s))" % expr)
            out.append(shown(value))

    for place in places:
        before, expr = read(place)
        lines.extend(before + ["print(toString(%s))" % expr])
        out.append(shown(get(place)))
    if rng.random() < 0.6:
        lines = ["val main = (): Null =>"] + ["  " + l for l in lines] + ["  return null", "main()"]
    decls = ['type E = { "id": Int32 }'] if ty == "E" else []
    code = ('import { print } from "std/io"\nimport { toString } from "std/string"\n'
            'import { for, take, drop } from "std/iter"\nimport { push, slice, length } from "std/array"\n')
    return {"code": code + "\n".join(decls + lines) + "\n", "expect": [(out, False)]}


# ---------------------------------------------------------------- defaults

def defaults_case(rng):
    """Functions with default arguments, local or imported, called directly and through values: aliased,
    stored, passed on, returned, and typed with fewer parameters."""
    env = {"base": rng.randint(1, 9), "l": [rng.randint(1, 9)]}
    count = [0]

    def name(stem):
        count[0] += 1
        return "%s%d" % (stem, count[0])

    lib, main, imports = [], ["var base: Int32 = %d" % env["base"], "val l: Int32[] = [%d]" % env["l"][0]], []
    functions = []

    def parameter(earlier, captures):
        """(type, default source, python(args so far)) of a parameter with a default."""
        # #1305: a record default of a local function that captures is frozen.
        kind = rng.choice(["int", "int", "string", "list", "earlier", "call"]
                          + (["var", "elem"] if captures else ["record"]))
        n = rng.randint(1, 9)
        if kind == "earlier" and earlier:
            other = rng.choice(earlier)
            return "Int32", "%s + %d" % (other[0], n), lambda a, i=other[1]: a[i] + n
        if kind == "string":
            return "String", '"s%d"' % n, lambda a: "s%d" % n
        if kind == "list":
            return "Int32[]", "[%d]" % n, lambda a: [n]
        if kind == "record":
            return '{ "k": Int32 }', '{ "k": %d }' % n, lambda a: {"k": n}
        if kind == "call":
            return "Int32", "twice(%d)" % n, lambda a: 2 * n
        if kind == "var":
            return "Int32", "base", lambda a: env["base"]
        if kind == "elem":
            return "Int32", "l[0]", lambda a: env["l"][0]
        return "Int32", str(n), lambda a: n

    def define():
        imported = rng.random() < 0.35
        f = name("f")
        required = rng.randint(0, 2)
        captures = not imported and rng.random() < 0.5
        params = [("p%d" % i, "Int32", None, None) for i in range(required)]
        for i in range(required, required + rng.randint(1, 3)):
            earlier = [(q[0], j) for j, q in enumerate(params) if q[1] == "Int32"]
            ty, src, py = parameter(earlier, captures)
            params.append(("p%d" % i, ty, src, py))
        signature = ", ".join("%s: %s%s" % (n, t, "" if d is None else " = " + d) for n, t, d, _ in params)
        parts, body = [], []
        for n, t, _, _ in params:
            if t == "Int32[]":
                body.append("%s.push(1)" % n)
                parts.append("${toString(%s)}" % n)
            elif t == '{ "k": Int32 }':
                body.append('%s["k"] = %s["k"] + 1' % (n, n))
                parts.append('${%s["k"]}' % n)
            else:
                parts.append("${%s}" % n)
        text = '"%s"' % ",".join(parts)
        lines = ["val %s = (%s): String =>" % (f, signature)]
        if body:
            lines += ["  " + b for b in body] + ["  return " + text]
        else:
            lines += ["  " + text]
        if imported:
            lib.extend(["export " + lines[0]] + lines[1:])
            imports.append(f)
        else:
            main.extend(lines)

        def py(args, params=params):
            values = list(args)
            for _, _, _, default in params[len(args):]:
                values.append(default(values))
            out = []
            for (_, t, _, _), v in zip(params, values):
                if t == "Int32[]":
                    v.append(1)
                    out.append(show(v, False))
                elif t == '{ "k": Int32 }':
                    v["k"] += 1
                    out.append(str(v["k"]))
                else:
                    out.append(str(v))
            return ",".join(out)

        functions.append((f, params, required, py))

    for _ in range(rng.randint(1, 3)):
        define()

    def argument(ty):
        n = rng.randint(1, 50)
        if ty == "String":
            return '"a%d"' % n, "a%d" % n
        if ty == "Int32[]":
            return "[%d]" % n, [n]
        if ty == '{ "k": Int32 }':
            return '{ "k": %d }' % n, {"k": n}
        return str(n), n

    def arguments(params, count_):
        pairs = [argument(t) for _, t, _, _ in params[:count_]]
        return ", ".join(t for t, _ in pairs), [v for _, v in pairs]

    out, runs = [], []
    for _ in range(rng.randint(3, 10)):
        f, params, required, py = rng.choice(functions)
        k = rng.randint(required, len(params))
        how = rng.choice(["direct", "alias", "alias", "narrow", "narrow", "pass", "list", "record", "returned",
                          "closure", "assign"])
        if how == "assign":
            n = rng.randint(1, 9)
            if rng.random() < 0.5:
                env["base"] = n
                runs.append("base = %d" % n)
            else:
                env["l"][0] = n
                runs.append("l[0] = %d" % n)
            continue
        if how in ("narrow", "pass", "list", "record", "returned"):
            # A function type names every parameter, so none can be left out through it.
            k = len(params)
        text, values = arguments(params, k)
        fixed = "(%s) => String" % ", ".join(t for _, t, _, _ in params[:k])
        g = name("g")
        if how == "direct":
            call = "%s(%s)" % (f, text)
        elif how == "alias":
            runs.append("val %s = %s" % (g, f))
            call = "%s(%s)" % (g, text)
        elif how == "narrow":
            runs.append("val %s: %s = %s" % (g, fixed, f))
            call = "%s(%s)" % (g, text)
        elif how == "pass":
            runs.append("val %s = (h: %s): String => h(%s)" % (g, fixed, text))
            call = "%s(%s)" % (g, f)
        elif how == "list":
            runs += ["val %s: (%s)[] = []" % (g, fixed), "%s.push(%s)" % (g, f)]
            call = "%s[0](%s)" % (g, text)
        elif how == "record":
            runs.append('val %s: { "h": %s } = { "h": %s }' % (g, fixed, f))
            call = '%s["h"](%s)' % (g, text)
        elif how == "returned":
            runs.append("val %s = (): %s => %s" % (g, "(%s)" % fixed, f))
            call = "%s()(%s)" % (g, text)
        else:
            runs.append("val %s = (): String => %s(%s)" % (g, f, text))
            call = "%s()" % g
        runs.append("print(%s)" % call)
        out.append(py(values))

    header = ['import { print } from "std/io"', 'import { toString } from "std/string"',
              'import { push } from "std/array"']
    files = {}
    if imports:
        files["lib.lin"] = "\n".join(header[1:] + ["val twice = (n: Int32): Int32 => n * 2"] + lib) + "\n"
        header.append('import { %s } from "lib"' % ", ".join(imports))
    header.append("val twice = (n: Int32): Int32 => n * 2")
    body = main + runs
    if rng.random() < 0.6:
        body = ["val main = (): Null =>"] + ["  " + l for l in body] + ["  return null", "main()"]
    code = "\n".join(header + body) + "\n"
    case = {"code": code, "expect": [(out, False)]}
    if files:
        files["a.lin"] = code
        case["files"] = files
        case["code"] = code
    return case


# ---------------------------------------------------------------- chains

def chains_case(rng):
    """Chains of optional reads held in names, with writes, clears and calls between the read and the use."""
    nodes, lines, out, funcs = [], [], [], []
    count = [0]

    def name(stem="x"):
        count[0] += 1
        return "%s%d" % (stem, count[0])

    def node_show(v):
        if v is None:
            return "null"
        return '{"n": %d, "s": "%s", "next": %s, "m": {%s}, "items": [%s]}' % (
            v["n"], v["s"], node_show(v["next"]), ", ".join('"%s": %s' % (k, node_show(x)) for k, x in v["m"].items()),
            ", ".join(node_show(x) for x in v["items"]))

    def printed(v):
        if isinstance(v, dict) and "items" in v:
            return node_show(v)
        if isinstance(v, str):
            return v
        return "null" if v is None else str(v)

    def make():
        i = len(nodes)
        k = rng.randint(1, 9)
        nxt = rng.randrange(i) if i and rng.random() < 0.8 else None
        keys = {"k%d" % j: rng.randrange(i) for j in range(rng.randint(0, 2))} if i else {}
        items = [rng.randrange(i) for _ in range(rng.randint(0, 2))] if i else []
        local = name("l")
        lines.append("val %s: N[] = [%s]" % (local, ", ".join("v%d" % j for j in items)))
        lines.append('val v%d: N = { "n": %d, "s": "${%d}s%d", "next": %s, "m": { %s }, "items": %s }' % (
            i, k, k, i, "null" if nxt is None else "v%d" % nxt,
            ", ".join('"%s": v%d' % (key, j) for key, j in keys.items()), local) if keys else
            'val v%d: N = { "n": %d, "s": "${%d}s%d", "next": %s, "m": {}, "items": %s }' % (
                i, k, k, i, "null" if nxt is None else "v%d" % nxt, local))
        nodes.append({"rank": i, "n": k, "s": "%ds%d" % (k, i), "next": None if nxt is None else nodes[nxt],
                      "m": {key: nodes[j] for key, j in keys.items()}, "items": [nodes[j] for j in items]})

    for _ in range(rng.randint(2, 6)):
        make()

    def chain(root, length, steps=("next", "next", "next", "m", "items")):
        """A random path from nodes[root]: (source, node or None)."""
        text, v = "v%d" % root, nodes[root]
        for _ in range(length):
            step = rng.choice(steps)
            if step == "next":
                text, v = text + '["next"]', None if v is None else v["next"]
            elif step == "m":
                key = "k%d" % rng.randint(0, 1)
                text, v = text + '["m"]["%s"]' % key, None if v is None else v["m"].get(key)
            elif v is not None and v["items"]:
                i = rng.randrange(len(v["items"]))
                text, v = text + '["items"][%d]' % i, v["items"][i]
        return text, v

    # A chain read again after a write has no list index, which the write could put out of bounds.
    again_steps = ("next", "next", "next", "m")

    def read(root, *steps):
        text, v = chain(root, rng.randint(1, 4), *steps)
        leaf = rng.choice(["node", "node", "s", "n"])
        if leaf == "node":
            return text, v
        return text + '["%s"]' % leaf, None if v is None else v[leaf]

    def mutation():
        """(statements, effect): a write or clear on a node reached by a chain."""
        root = rng.randrange(len(nodes))
        text, v = chain(root, rng.randint(0, 2))
        if v is None:
            text, v = "v%d" % root, nodes[root]
        t = name("t")
        head = ["val %s = %s" % (t, text), "if %s != null then" % t]
        # No record is written into a map entry: that stores a copy of a record that holds its own type.
        how = rng.choice(["next", "next", "m", "items", "s", "n", "link", "push"])
        lower = [j for j in range(v["rank"])]
        if how == "next":
            body, effect = '%s["next"] = null' % t, lambda: v.__setitem__("next", None)
        elif how == "m":
            body, effect = '%s["m"] = {}' % t, lambda: v.__setitem__("m", {})
        elif how == "items":
            body, effect = '%s["items"] = []' % t, lambda: v.__setitem__("items", [])
        elif how == "s":
            k = rng.randint(10, 99)
            body, effect = '%s["s"] = "${%d}w"' % (t, k), lambda: v.__setitem__("s", "%dw" % k)
        elif how == "link" and lower:
            j = rng.choice(lower)
            body, effect = '%s["next"] = v%d' % (t, j), lambda: v.__setitem__("next", nodes[j])
        elif how == "push" and lower and len(v["items"]) < 3:
            j = rng.choice(lower)
            body, effect = '%s["items"].push(v%d)' % (t, j), lambda: v["items"].append(nodes[j])
        else:
            k = rng.randint(10, 99)
            body, effect = '%s["n"] = %d' % (t, k), lambda: v.__setitem__("n", k)
        return head + ["  " + body], effect

    def interfering():
        """(call expression, effect) of a function making some mutations."""
        f = name("f")
        body = []
        for _ in range(rng.randint(1, 3)):
            # Each is applied before the next is made, so no list index goes stale.
            stmts, effect = mutation()
            body += stmts
            effect()
        funcs.append(["val %s = (): Int32 =>" % f] + ["  " + l for l in body] + ["  return 0"])
        return "%s()" % f, lambda: None

    body = []
    for _ in range(rng.randint(3, 12)):
        form = rng.choice(["held", "held", "held", "args", "text", "coalesce", "mutate", "loop"])
        root = rng.randrange(len(nodes))
        if form == "mutate":
            stmts, effect = mutation()
            body += stmts
            effect()
        elif form == "held":
            text, v = read(root)
            x = name()
            body.append("val %s = %s" % (x, text))
            held = v
            for _ in range(rng.randint(1, 3)):
                if rng.random() < 0.5:
                    stmts, effect = mutation()
                    body += stmts
                else:
                    call, effect = interfering()
                    body.append("print(toString(%s))" % call)
                    out.append("0")
                effect()
            body.append("print(toString(%s))" % x)
            out.append(printed(held))
        elif form == "args":
            text, v = read(root, again_steps)
            call, effect = interfering()
            effect()
            # A record argument is shared, so it prints as the second argument's call left it.
            first = printed(v)
            again = chain_value(text, nodes)
            g = name("g")
            funcs.append(["val %s = (a: AnyVal, b: Int32, c: AnyVal): Null =>" % g, "  print(toString(a))",
                          "  print(toString(c))", "  return null"])
            body.append("%s(%s, %s, %s)" % (g, text, call, text))
            out.append(first)
            out.append(printed(again))
        elif form == "text":
            text, v = chain(root, rng.randint(1, 3), again_steps)
            text, first = text + '["s"]', "null" if v is None else v["s"]
            call, effect = interfering()
            effect()
            again = chain_value(text, nodes)
            body.append('print("${toString(%s)} ${%s} ${toString(%s)}")' % (text, call, text))
            out.append("%s 0 %s" % (first, printed(again)))
        elif form == "coalesce":
            text, v = chain(root, rng.randint(1, 3))
            if '["next"]' not in text and '["m"]' not in text:
                text, v = text + '["next"]', None if v is None else v["next"]
            x = name()
            body.append('val %s = %s["s"] ?? "d"' % (x, text))
            held = "d" if v is None else v["s"]
            call, effect = interfering()
            effect()
            body += ["print(toString(%s))" % call, "print(%s)" % x]
            out += ["0", held]
        else:
            x = name("c")
            steps = rng.randint(2, 5)
            body += ["var %s: N | Null = v%d" % (x, root), "range(0, %d).for(i =>" % steps,
                     '  val s = %s["s"]' % x, '  val after = %s["next"]' % x,
                     "  if %s != null then" % x, '    %s["next"] = null' % x, "  %s = after" % x,
                     "  print(toString(s))", "  return null", ")"]
            current = nodes[root]
            for _ in range(steps):
                out.append("null" if current is None else current["s"])
                if current is None:
                    continue
                after = current["next"]
                current["next"] = None
                current = after
    for i in range(len(nodes)):
        body.append("print(toString(v%d))" % i)
        out.append(node_show(nodes[i]))
    lines += [l for f in funcs for l in f] + body
    if rng.random() < 0.6:
        lines = ["val main = (): Null =>"] + ["  " + l for l in lines] + ["  return null", "main()"]
    code = ('import { print } from "std/io"\nimport { toString } from "std/string"\n'
            'import { for, range } from "std/iter"\nimport { push } from "std/array"\n'
            'type N = { "n": Int32, "s": String, "next": N | Null, "m": { String: N }, "items": N[] }\n')
    return {"code": code + "\n".join(lines) + "\n", "expect": [(out, False)]}


def chain_value(text, nodes):
    """What the chain source text reads from the nodes now."""
    steps = re.findall(r'\["(\w+)"\]|\[(\d+)\]', text)
    v = nodes[int(re.match(r"v(\d+)", text).group(1))]
    i = 0
    while i < len(steps):
        key, index = steps[i]
        if v is None:
            return None
        if key == "m":
            v = v["m"].get(steps[i + 1][0])
            i += 1
        elif key == "items":
            n = int(steps[i + 1][1])
            v = v["items"][n]
            i += 1
        else:
            v = v[key]
        i += 1
    return v


# ---------------------------------------------------------------- tuples

def tuples_case(rng):
    """Tuples put where a list is expected, then grown and written: each such place makes its own list."""
    ty = rng.choice(["Int32", "String", "E", "Int32[]"])
    new = SLICE_TYPES[ty]
    size = rng.randint(1, 3)
    tuple_type = "[%s]" % ", ".join([ty] * size)
    lines, funcs, out, places, tuples = [], [], [], [], []
    count = [0]

    def name(stem="x"):
        count[0] += 1
        return "%s%d" % (stem, count[0])

    def fresh(k):
        return [new(k + i) for i in range(size)]

    def bind_tuple():
        v = name("t")
        value = fresh(rng.randint(1, 90))
        lines.append("val %s: %s = %s" % (v, tuple_type, lin(value)))
        tuples.append((v, value))
        return v, value

    bind_tuple()

    def source():
        """(expression, value) of a tuple, held in one of several places."""
        v, value = rng.choice(tuples) if rng.random() < 0.8 else bind_tuple()
        how = rng.choice(["name", "name", "name", "field", "element", "call"])
        if how == "field":
            h = name("h")
            lines.append('val %s: { "t": %s } = { "t": %s }' % (h, tuple_type, v))
            return '%s["t"]' % h, value
        if how == "element":
            h = name("h")
            lines.append("val %s: %s[] = [%s]" % (h, tuple_type, v))
            return "%s[0]" % h, value
        if how == "call":
            f = name("f")
            funcs.append("val %s = (a: %s): %s => a" % (f, tuple_type, tuple_type))
            return "%s(%s)" % (f, v), value
        return v, value

    def add(expr, items):
        places.append((expr, items))

    for _ in range(rng.randint(3, 14)):
        form = rng.choice(["store", "store", "store", "push", "push", "set", "through", "print"])
        if form == "store" or (not places and form != "print"):
            text, value = source()
            items = list(value)
            where = rng.choice(["val", "var", "reassign", "argument", "returned", "field", "element", "pushed",
                                "generic", "branch", "closure", "assignfield", "assignelement", "param"])
            x = name()
            # A String tuple passed as a list argument still shares it.
            if ty == "String" and where in ("argument", "param"):
                where = "val"
            if where == "val":
                lines.append("val %s: %s[] = %s" % (x, ty, text))
                add(x, items)
            elif where == "var":
                lines.append("var %s: %s[] = %s" % (x, ty, text))
                add(x, items)
            elif where == "reassign":
                lines += ["var %s: %s[] = []" % (x, ty), "%s = %s" % (x, text)]
                add(x, items)
            elif where == "argument":
                f = name("f")
                k = rng.randint(100, 199)
                funcs += ["val %s = (a: %s[]): %s[] =>" % (f, ty, ty), "  a.push(%s)" % lin(new(k)), "  return a"]
                lines.append("val %s = %s(%s)" % (x, f, text))
                add(x, items + [new(k)])
            elif where == "param":
                f = name("f")
                k = rng.randint(100, 199)
                funcs += ["val %s = (a: %s[]): Null =>" % (f, ty), "  a.push(%s)" % lin(new(k)), "  print(toString(a))",
                          "  return null"]
                lines.append("%s(%s)" % (f, text))
                out.append(show(items + [new(k)], False))
            elif where == "returned":
                f = name("f")
                funcs.append("val %s = (a: %s): %s[] => a" % (f, tuple_type, ty))
                lines.append("val %s = %s(%s)" % (x, f, text))
                add(x, items)
            elif where == "field":
                lines.append('val %s: { "l": %s[] } = { "l": %s }' % (x, ty, text))
                add('%s["l"]' % x, items)
            elif where == "assignfield":
                lines += ['val %s: { "l": %s[] } = { "l": [] }' % (x, ty), '%s["l"] = %s' % (x, text)]
                add('%s["l"]' % x, items)
            elif where == "element":
                lines.append("val %s: %s[][] = [%s]" % (x, ty, text))
                add("%s[0]" % x, items)
            elif where == "assignelement":
                lines += ["val %s: %s[][] = [[]]" % (x, ty), "%s[0] = %s" % (x, text)]
                add("%s[0]" % x, items)
            elif where == "pushed":
                lines += ["val %s: %s[][] = []" % (x, ty), "%s.push(%s)" % (x, text)]
                add("%s[0]" % x, items)
            elif where == "generic":
                f = name("f")
                funcs.append("val %s = <U>(a: U[]): U[] => a" % f)
                y = name()
                lines += ["val %s: %s[] = %s" % (y, ty, text), "val %s = %s(%s)" % (x, f, y)]
                add(x, items)
                add(y, items)
            elif where == "branch":
                c = name("c")
                lines += ["val %s = length([1]) > 0" % c, "val %s: %s[] = if %s then %s else []" % (x, ty, c, text)]
                add(x, items)
            else:
                f = name("f")
                lines.append("val %s = (): %s[] => %s" % (f, ty, text))
                lines.append("val %s = %s()" % (x, f))
                add(x, items)
        elif form == "push":
            expr, items = rng.choice(places)
            k = rng.randint(200, 299)
            if len(items) < 12:
                lines.append("%s.push(%s)" % (expr, lin(new(k))))
                items.append(new(k))
        elif form == "set":
            expr, items = rng.choice(places)
            i, k = rng.randrange(len(items)), rng.randint(300, 399)
            lines.append("%s[%d] = %s" % (expr, i, lin(new(k))))
            items[i] = new(k)
        elif form == "through" and ty in ("E", "Int32[]") and places:
            expr, items = rng.choice(places)
            i, k = rng.randrange(len(items)), rng.randint(400, 499)
            if ty == "E":
                lines.append('%s[%d]["id"] = %d' % (expr, i, k))
                items[i]["id"] = k
            else:
                lines.append("%s[%d].push(%d)" % (expr, i, k))
                items[i].append(k)
        else:
            v, value = rng.choice(tuples)
            lines.append("print(toString(%s))" % (rng.choice(places)[0] if places and rng.random() < 0.6 else v))
            expr = lines[-1][len("print(toString("):-2]
            out.append(show(value if expr == v else next(i for e, i in places if e == expr), False))
    for v, value in tuples:
        lines.append("print(toString(%s))" % v)
        out.append(show(value, False))
    for expr, items in places:
        lines.append("print(toString(%s))" % expr)
        out.append(show(items, False))
    if rng.random() < 0.6:
        lines = ["val main = (): Null =>"] + ["  " + l for l in lines] + ["  return null", "main()"]
    decls = ['type E = { "id": Int32 }'] if ty == "E" else []
    code = ('import { print } from "std/io"\nimport { toString } from "std/string"\n'
            'import { push, length } from "std/array"\n')
    return {"code": code + "\n".join(decls + funcs + lines) + "\n", "expect": [(out, False)]}


# ---------------------------------------------------------------- mutual

MUTUAL_TYPES = """type A = { "n": Int32, "b": B | Null, "bs": B[] }
type B = { "s": Int32, "a": A | Null, "am": { String: A } }
"""


def mutual_case(rng):
    """Records that hold each other, written through one name and read through another, in wider types too."""
    decls, lines, out, funcs, lib_funcs = [], [], [], [], []
    count = [0]
    split = rng.random() < 0.4
    names = []  # (expression, kind, object)

    def name(stem="x"):
        count[0] += 1
        return "%s%d" % (stem, count[0])

    def show_scalar(v):
        return "null" if v is None else str(v)

    def make(kind):
        have_a = [x for x in names if x[1] == "A"]
        have_b = [x for x in names if x[1] == "B"]
        v = name("v")
        k = rng.randint(1, 99)
        if kind == "A":
            b = rng.choice(have_b) if have_b and rng.random() < 0.8 else None
            bs = [rng.choice(have_b) for _ in range(rng.randint(0, 2))] if have_b else []
            text = '{ "n": %d, "b": %s, "bs": [%s] }' % (k, b[0] if b else "null", ", ".join(x[0] for x in bs))
            obj = {"n": k, "b": b[2] if b else None, "bs": [x[2] for x in bs]}
        else:
            a = rng.choice(have_a) if have_a and rng.random() < 0.8 else None
            am = {"k%d" % i: rng.choice(have_a) for i in range(rng.randint(0, 2))} if have_a else {}
            text = '{ "s": %d, "a": %s, "am": { %s } }' % (
                k, a[0] if a else "null", ", ".join('"%s": %s' % (key, x[0]) for key, x in am.items()))
            text = text.replace('"am": {  }', '"am": {}')
            obj = {"s": k, "a": a[2] if a else None, "am": {key: x[2] for key, x in am.items()}}
        lines.append("val %s: %s = %s" % (v, kind, text))
        names.append((v, kind, obj))

    for _ in range(rng.randint(3, 7)):
        make(rng.choice("AB"))

    def walk(steps):
        """A path from a name to a record that is there: (expression, kind, object, statements to narrow)."""
        expr, kind, obj = rng.choice(names)
        for _ in range(steps):
            if kind == "A":
                options = []
                if obj["b"] is not None:
                    options.append(('["b"]', "B", obj["b"], True))
                options += [('["bs"][%d]' % i, "B", x, False) for i, x in enumerate(obj["bs"])]
            else:
                options = []
                if obj["a"] is not None:
                    options.append(('["a"]', "A", obj["a"], True))
                options += [('["am"]["%s"]' % key, "A", x, True) for key, x in obj["am"].items()]
            if not options:
                break
            step, kind, obj, nullable = rng.choice(options)
            expr += step
        return expr, kind, obj

    def held(expr, kind):
        """A name for the record at `expr`, narrowed from null."""
        t = name("t")
        lines.append("val %s = %s" % (t, expr))
        return t

    def when(t, body):
        lines.append("if %s != null then" % t)
        lines.extend("  " + l for l in body)

    def writes(t, kind, obj):
        """Statements writing into the record named t."""
        how = rng.choice(["int", "int", "int", "link", "clear", "push", "key"])
        other = [x for x in names if x[1] != kind]
        k = rng.randint(100, 999)
        field = "n" if kind == "A" else "s"
        if how == "link" and other:
            x = rng.choice(other)
            link = "b" if kind == "A" else "a"
            obj[link] = x[2]
            return ['%s["%s"] = %s' % (t, link, x[0])]
        if how == "clear":
            link = "b" if kind == "A" else "a"
            obj[link] = None
            return ['%s["%s"] = null' % (t, link)]
        if how == "push" and kind == "A" and other and len(obj["bs"]) < 4:
            x = rng.choice(other)
            obj["bs"].append(x[2])
            return ['%s["bs"].push(%s)' % (t, x[0])]
        obj[field] = k
        return ['%s["%s"] = %d' % (t, field, k)]

    for _ in range(rng.randint(4, 16)):
        form = rng.choice(["write", "write", "write", "wide", "wide", "call", "read", "read", "make"])
        if form == "make":
            make(rng.choice("AB"))
        elif form == "write":
            expr, kind, obj = walk(rng.randint(0, 3))
            t = held(expr, kind)
            when(t, writes(t, kind, obj))
        elif form == "call":
            expr, kind, obj = walk(rng.randint(0, 2))
            f = name("f")
            declared = rng.choice([kind, kind + " | Null"])
            body = writes("p", kind, obj)
            fn = ["val %s = (p: %s): Null =>" % (f, declared)]
            fn += (["  if p != null then"] + ["    " + l for l in body]) if "Null" in declared else ["  " + l for l in body]
            fn += ["  return null"]
            # Its values are the caller's names, so it is declared among them.
            lines.extend(fn)
            t = held(expr, kind)
            when(t, ["%s(%s)" % (f, t)])
        elif form == "wide":
            expr, kind, obj = walk(rng.randint(0, 2))
            t = held(expr, kind)
            w = name("w")
            where = rng.choice(["list", "map", "field", "tuple", "push", "maplist", "param", "returned"])
            wide = rng.choice(["%s | Null" % kind, "%s | Other" % kind, "%s | Int32" % kind])
            body = []
            if where == "list":
                body.append("val %s: (%s)[] = [%s]" % (w, wide, t))
                slot = "%s[0]" % w
            elif where == "push":
                body += ["val %s: (%s)[] = []" % (w, wide), "%s.push(%s)" % (w, t)]
                slot = "%s[0]" % w
            elif where == "map":
                body.append('val %s: { String: %s } = { "k": %s }' % (w, wide, t))
                slot = '%s["k"]' % w
            elif where == "field":
                body.append('val %s: { "t": %s } = { "t": %s }' % (w, wide, t))
                slot = '%s["t"]' % w
            elif where == "maplist":
                body.append('val %s: { String: (%s)[] } = { "k": [%s] }' % (w, wide, t))
                g = name("g")
                body.append('val %s = %s["k"]' % (g, w))
                slot = "%s[0]" % g
            elif where == "tuple":
                body.append("val %s: [%s, Int32] = [%s, 1]" % (w, wide, t))
                slot = "%s[0]" % w
            elif where == "returned":
                f = name("f")
                body += ["val %s = (p: %s): %s => p" % (f, kind, wide), "val %s = %s(%s)" % (w, f, t)]
                slot = w
            else:
                body.append("val %s: %s = %s" % (w, wide, t))
                slot = w
            u = name("u")
            body.append("val %s = %s" % (u, slot))
            field = "n" if kind == "A" else "s"
            test = "if %s is %s then" % (u, kind)
            body.append(test)
            if rng.random() < 0.6:
                k = rng.randint(1000, 1999)
                obj[field] = k
                body.append('  %s["%s"] = %d' % (u, field, k))
                body.append('  print(toString(%s["%s"]))' % (u, field))
                out.append(str(k))
            else:
                body.append('  print(toString(%s["%s"]))' % (u, field))
                out.append(str(obj[field]))
            when(t, body)
        else:
            expr, kind, obj = walk(rng.randint(0, 4))
            field = "n" if kind == "A" else "s"
            lines.append('print(toString(%s["%s"]))' % (expr, field))
            out.append(str(obj[field]))

    # Every name, and what hangs from it two steps down.
    def dump(expr, kind, obj, depth):
        field = "n" if kind == "A" else "s"
        t = name("d")
        lines.append("val %s = %s" % (t, expr))
        lines.append("if %s != null then" % t)
        lines.append('  print(toString(%s["%s"]))' % (t, field))
        out.append(str(obj[field]))
        if depth == 0:
            return
        if kind == "A":
            lines.append('  print(toString(%s["bs"].length()))' % t)
            out.append(str(len(obj["bs"])))

    for expr, kind, obj in list(names):
        dump(expr, kind, obj, 1)
        link, other = ("b", "B") if kind == "A" else ("a", "A")
        child = obj[link]
        t = name("d")
        lines.append('val %s = %s["%s"]' % (t, expr, link))
        if child is None:
            lines.append("print(toString(%s))" % t)
            out.append("null")
        else:
            lines.append("if %s != null then" % t)
            field = "n" if other == "A" else "s"
            lines.append('  print(toString(%s["%s"]))' % (t, field))
            out.append(str(child[field]))
    if rng.random() < 0.6:
        lines = ["val main = (): Null =>"] + ["  " + l for l in lines] + ["  return null", "main()"]
    imports = ('import { print } from "std/io"\nimport { toString } from "std/string"\n'
               'import { push, length } from "std/array"\n')
    other = 'type Other = { "o": Int32 }\n'
    if split:
        lib = "".join("export " + l + "\n" for l in MUTUAL_TYPES.strip().split("\n"))
        code = imports + 'import { A, B } from "lib"\n' + other + "\n".join(lines) + "\n"
        return {"code": code, "files": {"lib.lin": lib, "a.lin": code}, "expect": [(out, False)]}
    return {"code": imports + MUTUAL_TYPES + other + "\n".join(lines) + "\n", "expect": [(out, False)]}


# ---------------------------------------------------------------- cycle


def cycle_case(rng):
    """Values that contain themselves through a list, a map and a field, then grown, written, held in
    wider types and tested. Only scalars are printed."""
    mutual = rng.random() < 0.6
    kinds = ["A", "B"] if mutual else ["A"]
    other_of = {"A": "B", "B": "A"} if mutual else {"A": "A"}
    decls = "".join('type %s = { "n": Int32, "f": %s | Null, "l": %s[], "m": { String: %s } }\n' % (k, o, o, o)
                    for k, o in other_of.items()) + 'type Other = { "o": Int32 }\n'
    lines, out, funcs = [], [], []
    count = [0]
    names = []  # (name, kind, object)

    def name(stem):
        count[0] += 1
        return "%s%d" % (stem, count[0])

    def of(kind):
        return [x for x in names if x[1] == kind]

    def make(kind):
        have = of(other_of[kind])
        v, k = name("v"), rng.randint(1, 99)
        f = rng.choice(have) if have and rng.random() < 0.4 else None
        items = [rng.choice(have) for _ in range(rng.randint(0, 2))] if have else []
        entries = {"k%d" % i: rng.choice(have) for i in range(rng.randint(0, 2))} if have else {}
        m = "{ %s }" % ", ".join('"%s": %s' % (key, x[0]) for key, x in entries.items()) if entries else "{}"
        lines.append('val %s: %s = { "n": %d, "f": %s, "l": [%s], "m": %s }' % (
            v, kind, k, f[0] if f else "null", ", ".join(x[0] for x in items), m))
        names.append((v, kind, {"n": k, "f": f[2] if f else None, "l": [x[2] for x in items],
                                "m": {key: x[2] for key, x in entries.items()}}))

    for _ in range(rng.randint(2, 5)):
        make(rng.choice(kinds))

    def walk(steps):
        """(expression, kind, object) for a record reachable from a name."""
        expr, kind, obj = rng.choice(names)
        for _ in range(steps):
            options = [('["l"][%d]' % i, x) for i, x in enumerate(obj["l"])]
            options += [('["m"]["%s"]' % key, x) for key, x in obj["m"].items()]
            if obj["f"] is not None:
                options.append(('["f"]', obj["f"]))
            if not options:
                break
            step, obj = rng.choice(options)
            expr, kind = expr + step, other_of[kind]
        return expr, kind, obj

    def statements(t, kind, obj, allow_call):
        have = of(other_of[kind])
        how = rng.choice(["int", "push", "push", "key", "link", "pop", "read", "read", "clear"])
        if how == "int":
            k = obj["n"] = rng.randint(100, 999)
            return ['%s["n"] = %d' % (t, k)]
        if how == "push" and have and len(obj["l"]) < 4:
            x = rng.choice(have)
            obj["l"].append(x[2])
            return ['%s["l"].push(%s)' % (t, x[0])]
        if how == "key" and have:
            x, key = rng.choice(have), "k%d" % rng.randint(0, 3)
            obj["m"][key] = x[2]
            return ['%s["m"]["%s"] = %s' % (t, key, x[0])]
        if how == "link" and have:
            x = rng.choice(have)
            obj["f"] = x[2]
            return ['%s["f"] = %s' % (t, x[0])]
        if how == "pop" and obj["l"]:
            obj["l"].pop()
            return ['%s["l"].pop()' % t]
        if how == "clear":
            obj["f"] = None
            return ['%s["f"] = null' % t]
        out.append(str(obj["n"]))
        out.append(str(len(obj["l"])))
        return ['print(toString(%s["n"]))' % t, 'print(toString(%s["l"].length()))' % t]

    for _ in range(rng.randint(6, 20)):
        form = rng.choice(["op", "op", "op", "wide", "wide", "test", "call", "make"])
        if form == "make":
            make(rng.choice(kinds))
            continue
        expr, kind, obj = walk(rng.randint(0, 3))
        t = name("t")
        body = []
        if form == "op":
            body += statements(t, kind, obj, True)
        elif form == "call":
            f = name("g")
            declared = rng.choice([kind, kind + " | Null", kind + " | Other"])
            inner = statements("p", kind, obj, False)
            test = "p != null" if "Null" in declared else "p is %s" % kind if "Other" in declared else None
            fn = ["val %s = (p: %s): Null =>" % (f, declared)]
            fn += ["  if %s then" % test] + ["    " + l for l in inner] if test else ["  " + l for l in inner]
            lines.extend(fn + ["  return null"])
            body.append("%s(%s)" % (f, t))
        else:
            wide = rng.choice(["%s | Null", "%s | Other", "%s | Int32"] + (["AnyVal"] if form == "test" else [])) 
            wide = wide % kind if "%" in wide else wide
            where = rng.choice(["list", "map", "field", "tuple", "push", "maplist", "param"])
            w = name("w")
            if where == "list":
                body.append("val %s: (%s)[] = [%s]" % (w, wide, t))
                slot = "%s[0]" % w
            elif where == "push":
                body += ["val %s: (%s)[] = []" % (w, wide), "%s.push(%s)" % (w, t)]
                slot = "%s[0]" % w
            elif where == "map":
                body.append('val %s: { String: %s } = { "k": %s }' % (w, wide, t))
                slot = '%s["k"]' % w
            elif where == "field":
                body.append('val %s: { "t": %s } = { "t": %s }' % (w, wide, t))
                slot = '%s["t"]' % w
            elif where == "maplist":
                g = name("h")
                body += ['val %s: { String: (%s)[] } = { "k": [%s] }' % (w, wide, t), 'val %s = %s["k"]' % (g, w)]
                slot = "%s[0]" % g
            elif where == "tuple":
                body.append("val %s: [%s, Int32] = [%s, 1]" % (w, wide, t))
                slot = "%s[0]" % w
            else:
                body.append("val %s: %s = %s" % (w, wide, t))
                slot = w
            u = name("u")
            body += ["val %s = %s" % (u, slot), "if %s is %s then" % (u, kind)]
            inner = ['print("is")'] if form == "test" else None
            if inner:
                out.append("is")
            else:
                inner = statements(u, kind, obj, False)
            body += ["  " + l for l in inner]
        lines.extend(["val %s = %s" % (t, expr), "if %s != null then" % t] + ["  " + l for l in body])

    for expr, kind, obj in list(names):
        lines.append('print("${%s["n"]} ${%s["l"].length()}")' % (expr, expr))
        out.append("%d %d" % (obj["n"], len(obj["l"])))
    if rng.random() < 0.6:
        lines = ["val main = (): Null =>"] + ["  " + l for l in lines] + ["  return null", "main()"]
    imports = ('import { print } from "std/io"\nimport { toString } from "std/string"\n'
               'import { push, length, pop } from "std/array"\n')
    return {"code": imports + decls + "\n".join(lines) + "\n", "expect": [(out, False)]}


# ---------------------------------------------------------------- litunion


LITERAL_PAIRS = [
    ("1 | 2", "Int32", [1, 2], [7, 9]),
    ('"a" | "b"', "String", ["a", "b"], ["zz", "q"]),
    ("1", "Int64", [1], [7]),
]


def litunion_case(rng):
    """A union of records that differ only in literal types, narrowed by `is` or match and then written.
    No name of the narrower type holds the value, so the write must be seen by every holder."""
    narrow, wide, small, large = rng.choice(LITERAL_PAIRS)
    nested = rng.random() < 0.3
    path = '["in"]["n"]' if nested else '["n"]'

    def record(t):
        return '{ "in": { "n": %s }, "k": Int32 }' % t if nested else '{ "n": %s, "k": Int32 }' % t

    decls = ["type A = " + record(narrow), "type B = " + record(wide)]
    if rng.random() < 0.5:
        decls.reverse()
    arms = "A | B" if rng.random() < 0.5 else "B | A"
    union = arms
    if rng.random() < 0.5:
        union = "U"
        decls.append("type U = " + arms)

    start = rng.choice(small)
    if rng.random() < 0.25:
        start = rng.choice(large)
    value = [start]

    def is_(variant):
        return variant == "B" or value[0] in small

    literal = '{ "in": { "n": %s }, "k": 5 }' % lin(start) if nested else '{ "n": %s, "k": 5 }' % lin(start)
    lines, out, funcs = [], [], []
    holder = rng.choice(["val", "field", "list", "map", "tuple", "param", "returned"])
    source = literal
    if rng.random() < 0.3:
        lines.append("val w: B = %s" % literal)
        source = "w"
    if holder == "val":
        lines.append("val u: %s = %s" % (union, source))
        whole = "u"
    elif holder == "field":
        lines.append('val h: { "t": %s } = { "t": %s }' % (union, source))
        whole = 'h["t"]'
    elif holder == "list":
        lines.append("val h: (%s)[] = [%s]" % (union, source))
        whole = "h[0]"
    elif holder == "tuple":
        lines.append("val h: [%s, Int32] = [%s, 1]" % (union, source))
        whole = "h[0]"
    elif holder == "map":
        lines.append('val h: { String: %s } = { "a": %s }' % (union, source))
        lines.append('val u = h["a"]')
        whole = "u"
    elif holder == "param":
        lines.append("val x0: %s = %s" % (union, source))
        lines.append("val pass = (p: %s): %s => p" % (union, union))
        lines.append("val u = pass(x0)")
        whole = "u"
    else:
        funcs.append("val make = (): %s => %s" % (union, literal))
        lines.append("val u = make()")
        whole = "u"

    def show(expr):
        lines.append("print(toString(%s%s))" % (expr, path))
        out.append(str(value[0]))

    for step in range(rng.randint(1, 3)):
        v = "v%d" % step
        variant = rng.choice(["A", "B", "B"])
        new = rng.choice(small if variant == "A" else large + small)
        lines.append("val %s = %s" % (v, whole))
        if holder == "map":
            lines.append("if %s != null then" % v)
            indent = "  "
        else:
            indent = ""
        through = rng.choice(["name", "name", "param", "narrowparam", "field", "list", "map"])
        test = rng.choice(["is", "match"])

        def write(name):
            if through == "name":
                return ["%s%s = %s" % (name, path, lin(new))]
            if through == "narrowparam":
                f = "w%d" % step
                funcs.extend(["val %s = (p: %s): Null =>" % (f, variant), "  p%s = %s" % (path, lin(new)), "  return null"])
                return ["%s(%s)" % (f, name)]
            if through == "field":
                return ['val box%d: { "w": %s } = { "w": %s }' % (step, variant, name), 'box%d["w"]%s = %s' % (step, path, lin(new))]
            if through == "list":
                return ["val items%d: %s[] = [%s]" % (step, variant, name), "items%d[0]%s = %s" % (step, path, lin(new))]
            return ['val m%d: { String: %s } = { "k": %s }' % (step, variant, name), 'val d%d = m%d["k"]' % (step, step),
                    "if d%d != null then" % step, "  d%d%s = %s" % (step, path, lin(new))]

        if through == "param":
            f = "g%d" % step
            body = ["val %s = (p: %s): Null =>" % (f, union)]
            if test == "is":
                body += ["  if p is %s then" % variant, "    p%s = %s" % (path, lin(new))]
            else:
                body += ["  match p", "    is %s =>" % variant, "      p%s = %s" % (path, lin(new)), "    else => null"]
            funcs.extend(body + ["  return null"])
            lines.append(indent + "%s(%s)" % (f, v))
            hit = is_(variant)
        elif test == "is":
            lines.append(indent + "if %s is %s then" % (v, variant))
            lines.extend(indent + "  " + l for l in write(v))
            hit = is_(variant)
        else:
            lines.append(indent + "match %s" % v)
            lines.append(indent + "  is %s =>" % variant)
            lines.extend(indent + "    " + l for l in write(v))
            lines.append(indent + "  else => null")
            hit = is_(variant)
        if hit:
            value[0] = new
        show(whole)
        if holder == "field" or holder in ("list", "tuple"):
            lines.append("print(toString(%s%s))" % (whole, path))
            out.append(str(value[0]))
    if source == "w":
        show("w")
    imports = 'import { print } from "std/io"\nimport { toString } from "std/string"\n'
    body = funcs + lines
    if rng.random() < 0.5:
        # The writing functions are declared where the values they take are.
        body = ["val main = (): Null =>"] + ["  " + l for l in body] + ["  return null", "main()"]
    return {"code": imports + "\n".join(decls + body) + "\n", "expect": [(out, False)]}


# ---------------------------------------------------------------- borrow

def borrow_case(rng):
    """The end of an optional chain compared, tested or measured while the rest of the expression drops it."""
    funcs, body, out = [], [], []
    count = [0]

    def name(stem="x"):
        count[0] += 1
        return "%s%d" % (stem, count[0])

    def text():
        k = rng.randint(1, 99)
        return "${%d}-%d" % (k, k), "%d-%d" % (k, k)

    def make(depth):
        """(literal, model) of a fresh node."""
        parts, model = [], {}
        src, v = text()
        parts.append('"s": "%s"' % src)
        model["s"] = v
        if rng.random() < 0.5:
            src, v = text()
            parts.append('"o": "%s"' % src)
        else:
            v = None
            parts.append('"o": null')
        model["o"] = v
        if depth and rng.random() < 0.85:
            src, v = make(depth - 1)
        else:
            src, v = "null", None
        parts.append('"next": %s' % src)
        model["next"] = v
        items = [text() for _ in range(rng.randint(0, 2))]
        parts.append('"l": [%s]' % ", ".join('"%s"' % a for a, _ in items))
        model["l"] = [b for _, b in items]
        entries = {}
        srcs = []
        if depth and rng.random() < 0.6:
            src, v = make(depth - 1)
            entries["k"] = v
            srcs.append('"k": %s' % src)
        parts.append('"m": {%s}' % ("" if not srcs else " %s " % ", ".join(srcs)))
        model["m"] = entries
        which = rng.choice(["str", "int", "node"] if depth else ["str", "int"])
        if which == "str":
            src, v = text()
            src = '"%s"' % src
        elif which == "int":
            v = rng.randint(1, 99)
            src = str(v)
        else:
            src, v = make(depth - 1)
        parts.append('"u": %s' % src)
        model["u"] = v
        src, v = text()
        parts.append('"a": { "p": { "q": "%s" } }' % src)
        model["a"] = {"p": {"q": v}}
        return "{ %s }" % ", ".join(parts), model

    roots = {}
    for _ in range(rng.randint(1, 3)):
        r = name("r")
        src, model = make(3)
        body.append("var %s: N = %s" % (r, src))
        roots[r] = model

    def read(model, path):
        v = model
        for step in path:
            if v is None:
                return None
            v = v.get(step) if isinstance(v, dict) else None
        return v

    def chain(end=None):
        """(source, root, path, end field)"""
        r = rng.choice(list(roots))
        end = end or rng.choice(["s", "s", "o", "l", "next", "u", "a"])
        path = []
        for _ in range(rng.choice([0, 1, 1, 2, 2, 3])):
            path += ["next"] if rng.random() < 0.75 else ["m", "k"]
        if end == "a":
            path += ["a", "p", "q"]
        else:
            path.append(end)
        src = r + "".join('["%s"]' % p for p in path)
        return src, r, path, end

    def mutation(r):
        """(statements, effect) dropping or changing what a chain from `r` reaches."""
        depth = rng.choice([0, 0, 1, 2])
        prefix = ["next"] * depth
        how = rng.choice(["root", "root", "next", "s", "o", "l", "push", "m", "u", "a"])
        if how == "root":
            src, model = make(2)

            def effect():
                roots[r] = model
            return ["%s = %s" % (r, src)], effect
        t = name("t")
        base = r + "".join('["%s"]' % p for p in prefix)
        lines = ["val %s = %s" % (t, base), "if %s != null then" % t]
        src, v = text()
        if how == "next":
            stmt, field, value = '%s["next"] = null' % t, "next", None
        elif how == "s":
            stmt, field, value = '%s["s"] = "%s"' % (t, src), "s", v
        elif how == "o":
            if rng.random() < 0.5:
                stmt, field, value = '%s["o"] = null' % t, "o", None
            else:
                stmt, field, value = '%s["o"] = "%s"' % (t, src), "o", v
        elif how == "l":
            stmt, field, value = '%s["l"] = ["%s"]' % (t, src), "l", [v]
        elif how == "m":
            stmt, field, value = '%s["m"] = {}' % t, "m", {}
        elif how == "u":
            stmt, field, value = '%s["u"] = "%s"' % (t, src), "u", v
        elif how == "a":
            stmt, field, value = '%s["a"] = { "p": { "q": "%s" } }' % (t, src), "a", {"p": {"q": v}}
        else:
            stmt, field, value = '%s["l"].push("%s")' % (t, src), None, v

        def effect():
            node = read(roots[r], prefix)
            if node is None:
                return
            if field is None:
                node["l"].append(value)
            else:
                node[field] = copy.deepcopy(value)
        return lines + ["  " + stmt], effect

    def killer(r, result_type, result_src):
        """A function that drops what chains from `r` reach and returns `result_src`."""
        f = name("f")
        lines, effects = [], []
        for _ in range(rng.randint(1, 2)):
            stmts, effect = mutation(r)
            lines += stmts
            effect()  # applied in order so later ones see earlier ones
            effects.append(effect)
        funcs_lines = ["val %s = (): %s =>" % (f, result_type)] + ["  " + l for l in lines]
        noise = name("j")
        funcs_lines += ['  val %s = ["${%d}-fill", "${%d}-fill2"]' % (noise, count[0], count[0]),
                        "  return %s" % result_src]
        return "%s()" % f, funcs_lines

    def plan_killer(r, result_type, result_src):
        """(call, lines, state after the call), leaving the state as it is."""
        saved = copy.deepcopy(roots)
        call, lines = killer(r, result_type, result_src)
        after = copy.deepcopy(roots)
        roots.clear()
        roots.update(saved)

        return call, lines, after

    def show_value(v):
        if v is None:
            return "null"
        if isinstance(v, bool):
            return "true" if v else "false"
        if isinstance(v, list):
            return show(v, False)
        return str(v)

    for _ in range(rng.randint(3, 10)):
        src, r, path, end = chain()
        # A copy: planning a call applies its writes before it is known whether it runs.
        held = copy.deepcopy(read(roots[r], path))
        form = rng.choice(["eq", "eq", "qe", "coalesce", "coalesce", "length", "is", "kept", "pushed", "plain",
                           "loop", "closure", "mutate"])
        if form == "mutate":
            stmts, effect = mutation(r)
            body += stmts
            effect()
        elif form in ("eq", "qe") and end in ("s", "o", "u", "a"):
            # The left operand is the string or number read before the call ran.
            if isinstance(held, dict):
                continue
            other = held if rng.random() < 0.5 else "%d-%d" % ((rng.randint(1, 99),) * 2)
            result = "null" if other is None else str(other) if isinstance(other, int) else '"%s"' % other
            rtype = "String | Null" if other is None else "Int32" if isinstance(other, int) else "String"
            if end == "s" and other is None:
                rtype = "String | Null"
            call, lines, after = plan_killer(r, rtype, result)
            funcs_at = len(body)
            body += lines
            op = rng.choice(["==", "!="])
            if form == "eq":
                expr = "%s %s %s" % (src, op, call)
                left = held
            else:
                expr = "%s %s %s" % (call, op, src)
                left = read(after[r], path)
            if isinstance(left, dict):
                del body[funcs_at:]
                continue
            roots.clear()
            roots.update(after)
            same = left == other
            body.append("print(toString(%s))" % expr)
            out.append("true" if same == (op == "==") else "false")
        elif form in ("eq", "qe") and end == "l":
            expect = list(held) if held is not None else None
            other = "null" if expect is None else "[%s]" % ", ".join('"%s"' % x for x in expect)
            call, lines, after = plan_killer(r, "String[] | Null", other)
            # A push reaches the list already read, so no call that pushes is compared with it.
            if any(".push(" in l for l in lines):
                continue
            body += lines
            left = held if form == "eq" else read(after[r], path)
            roots.clear()
            roots.update(after)
            body.append("print(toString(%s))" % ("%s == %s" % (src, call) if form == "eq" else "%s == %s" % (call, src)))
            out.append("true" if left == expect else "false")
        elif form == "coalesce" and end in ("s", "o", "l") and (end == "o" or len(path) > 1):
            if end == "l":
                result, rtype, value = '["dflt"]', "String[]", ["dflt"]
            else:
                result, rtype, value = '"${7}-dflt"', "String", "7-dflt"
            if held is None:
                call, lines, after = plan_killer(r, rtype, result)
            else:
                call, lines, after = name("g") + "()", None, None
                lines = ["val %s = (): %s => %s" % (call[:-2], rtype, result)]
            body += lines
            got = value if held is None else held
            if held is None:
                roots.clear()
                roots.update(after)
            if rng.random() < 0.5:
                body.append("print(toString(%s ?? %s))" % (src, call))
                out.append(show_value(got))
            else:
                body.append("print(toString((%s ?? %s).length()))" % (src, call))
                out.append(str(len(got)))
        elif form == "length" and end in ("s", "l"):
            if held is None:
                continue
            call, lines, after = plan_killer(r, "Int32", "0")
            if any(".push(" in l for l in lines):
                continue
            body += lines
            body.append("val %s = %s" % (name(), src))
            x = "x%d" % count[0]
            body.append("if %s != null then print(toString(%s.length() + %s))" % (x, x, call))
            roots.clear()
            roots.update(after)
            out.append(str(len(held)))
        elif form == "is" and end in ("s", "o", "u", "a"):
            tname = rng.choice(["String", "Null", "Int32"] if end == "u" else ["String", "Null"])
            if end == "a" and tname == "Int32":
                tname = "String"
            call, lines, after = plan_killer(r, "Boolean", "true")
            body += lines
            body.append("print(toString(%s is %s && %s))" % (src, tname, call))
            hit = (tname == "Null" and held is None) or (tname == "String" and isinstance(held, str)) or (
                tname == "Int32" and isinstance(held, int))
            if hit:
                roots.clear()
                roots.update(after)
            out.append("true" if hit else "false")
        elif form in ("kept", "pushed") and end in ("s", "o", "l", "next", "u"):
            x = name()
            if end in ("u",) and isinstance(held, dict):
                continue
            # The value itself, not a copy: a later write through its owner shows in a kept record or list.
            kept = read(roots[r], path)
            if form == "kept":
                if end == "next":
                    body.append("val %s = %s" % (x, src))
                    look = '%s["s"]' % x
                else:
                    how = rng.choice(["val", "var"])
                    body.append("%s %s = %s" % (how, x, src))
                    look = x
            else:
                if end == "next":
                    continue
                elem = {"s": "String | Null", "o": "String | Null", "l": "String[] | Null",
                        "u": "String | Int32 | N | Null"}[end]
                body += ["val %s: (%s)[] = []" % (x, elem), "%s.push(%s)" % (x, src)]
                look = "%s[0]" % x
            for _ in range(rng.randint(1, 3)):
                stmts, effect = mutation(r)
                body += stmts
                effect()
            if end == "next":
                value = None if kept is None else kept["s"]
            else:
                value = kept
            body.append("print(toString(%s))" % look)
            out.append(show_value(value))
        elif form == "loop" and end in ("s", "o"):
            x = name("n")
            times = rng.randint(2, 4)
            stmts, effect = mutation(r)
            f = name("f")
            body += ["val %s = (): String | Null =>" % f] + ["  " + l for l in stmts] + ['  return "zz"']
            body += ["var %s = 0" % x, "range(0, %d).for(i =>" % times,
                     "  if %s == %s() then %s = %s + 1000" % (src, f, x, x),
                     "  if %s != null then %s = %s + 1" % (src, x, x), "  return null", ")",
                     "print(toString(%s))" % x]
            total = 0
            for _ in range(times):
                left = read(roots[r], path)
                effect()
                if left == "zz":
                    total += 1000
                if read(roots[r], path) is not None:
                    total += 1
            out.append(str(total))
        elif form == "closure" and end in ("s", "o", "l") and (end == "o" or len(path) > 1):
            f = name("f")
            call, lines, after = plan_killer(r, "Null", "null")
            body += lines
            body += ["val %s = (): Null =>" % f, '  print(toString(%s ?? %s))' % (src, call), "  print(toString(%s))" % src,
                     "  return null", "%s()" % f]
            if held is None:
                roots.clear()
                roots.update(after)
                out.append("null")
            else:
                out.append(show_value(held))
            out.append(show_value(read(roots[r], path)))
        elif form == "plain" and end in ("s", "o", "l", "a"):
            body.append("print(toString(%s))" % src)
            out.append(show_value(held))
    for r in roots:
        for path in (["s"], ["o"], ["next", "s"], ["l"], ["next", "next", "o"], ["a", "p", "q"]):
            body.append("print(toString(%s))" % (r + "".join('["%s"]' % p for p in path)))
            out.append(show_value(read(roots[r], path)))
    lines = funcs + body
    if rng.random() < 0.6:
        lines = ["val main = (): Null =>"] + ["  " + l for l in lines] + ["  return null", "main()"]
    code = ('import { print } from "std/io"\nimport { toString } from "std/string"\n'
            'import { for, range } from "std/iter"\nimport { push, length } from "std/array"\n')
    code += ('type N = { "s": String, "o": String | Null, "next": N | Null, "l": String[], "m": { String: N }, '
             '"u": String | Int32 | N, "a": AnyVal }\n')
    return {"code": code + "\n".join(lines) + "\n", "expect": [(out, False)]}


# ---------------------------------------------------------------- chainval


def chainval_case(rng):
    """A chain's value kept in a `val` while its owners are replaced, in branches, loops, closures and async.

    The program is a small tree of statements; Python runs the same tree for the expected output, its dicts
    and lists being references as Lin's records and lists are."""
    count = [0]
    funcs_free = []

    def name(stem):
        count[0] += 1
        return "%s%d" % (stem, count[0])

    def text():
        k = rng.randint(1, 99)
        return ("${%d}-%d" % (k, k)), "%d-%d" % (k, k)

    def node(depth):
        """(source, maker): the maker builds a fresh model each time the literal runs."""
        s_src, s = text()
        w = rng.randint(1, 9)
        next_ = node(depth - 1) if depth and rng.random() < 0.85 else ("null", lambda: None)
        items = [text() for _ in range(rng.randint(0, 2))]
        entry = node(depth - 1) if depth and rng.random() < 0.5 else None
        kind = rng.choice(["str", "int", "node"] if depth else ["str", "int"])
        if kind == "str":
            u_src, u_v = text()
            u_src, u = '"%s"' % u_src, lambda: u_v
        elif kind == "int":
            k = rng.randint(1, 99)
            u_src, u = str(k), lambda: k
        else:
            u_src, u = node(depth - 1)
        src = '{ "s": "%s", "w": %d, "next": %s, "l": [%s], "m": {%s}, "u": %s }' % (
            s_src, w, next_[0], ", ".join('"%s"' % a for a, _ in items),
            ' "k": %s ' % entry[0] if entry else "", u_src)
        return src, lambda: {"s": s, "w": w, "next": next_[1](), "l": [b for _, b in items],
                             "m": {"k": entry[1]()} if entry else {}, "u": u()}

    roots = [name("r") for _ in range(rng.randint(1, 2))]
    cursors = [name("c") for _ in range(rng.randint(0, 2))]

    def path(end):
        steps = []
        for _ in range(rng.choice([0, 0, 1, 1, 2, 3])):
            steps += ["next"] if rng.random() < 0.75 else ["m", "k"]
        return steps if end == "node" else steps + [end]

    def src_of(var, steps):
        return var + "".join('["%s"]' % x for x in steps)

    def read(value, steps):
        for step in steps:
            value = value.get(step) if isinstance(value, dict) else None
        return value

    def show(x, kind):
        """Statement printing what `x`, holding a `kind`, shows."""
        if kind == "node":
            field = rng.choice(["s", "w", "s"])
            return ("show", x, [field], 'print(toString(%s["%s"]))' % (x, field))
        if kind == "u":
            return ("showu", x, None,
                    'if %s is String then print(%s) else if %s is Int32 then print(toString(%s)) else print("o")' % ((x,) * 4))
        return ("show", x, [], "print(toString(%s))" % x)

    def change(vars_):
        """One statement that takes something away from under a kept value."""
        r = rng.choice(vars_)
        how = rng.choice(["null", "lit", "advance", "advance", "other", "field", "field", "field", "push", "mapentry", "scalar"])
        if how == "null":
            return ("set", r, lambda env: None, "%s = null" % r)
        if how == "lit":
            src, make = node(2)
            return ("set", r, lambda env: make(), "%s = %s" % (r, src))
        if how in ("advance", "other"):
            from_ = r if how == "advance" else rng.choice(vars_)
            steps = ["next"] if rng.random() < 0.8 else ["m", "k"]
            return ("set", r, lambda env: read(env[from_], steps), "%s = %s" % (r, src_of(from_, steps)))
        steps = path("node")
        t = name("t")
        if how == "scalar":
            k = rng.randint(10, 99)
            return ("write", r, steps, t, "w", lambda: k, '%s["w"] = %d' % (t, k))
        if how == "push":
            src, v = text()
            return ("write", r, steps, t, "+l", lambda: v, '%s["l"].push("%s")' % (t, src))
        if how == "mapentry":
            src, make = node(1)
            mm = name("mm")
            return ("write", r, steps, t, "+m", make, 'val %s = %s["m"]\n%s["k"] = %s' % (mm, t, mm, src))
        field = rng.choice(["next", "s", "l", "m", "u", "u"])
        if field == "next":
            if rng.random() < 0.5:
                return ("write", r, steps, t, "next", lambda: None, '%s["next"] = null' % t)
            src, make = node(1)
            return ("write", r, steps, t, "next", make, '%s["next"] = %s' % (t, src))
        if field == "m":
            return ("write", r, steps, t, "m", dict, '%s["m"] = {}' % t)
        src, v = text()
        if field == "s":
            return ("write", r, steps, t, "s", lambda: v, '%s["s"] = "%s"' % (t, src))
        if field == "l":
            return ("write", r, steps, t, "l", lambda: [v], '%s["l"] = ["%s"]' % (t, src))
        if rng.random() < 0.5:
            k = rng.randint(1, 99)
            return ("write", r, steps, t, "u", lambda: k, '%s["u"] = %d' % (t, k))
        return ("write", r, steps, t, "u", lambda: v, '%s["u"] = "%s"' % (t, src))

    def block(depth, vars_, held, size):
        """`held`: (name, kind) of the kept values in scope."""
        held = list(held)
        out = []
        for _ in range(size):
            pick = rng.choice(["bind", "bind", "change", "change", "show", "show", "if", "loop", "call", "walk",
                               "union", "scalar"])
            if pick == "bind":
                x = name("x")
                kind = rng.choice(["s", "l", "node", "node", "u"])
                r, steps = rng.choice(vars_), path(kind)
                if kind == "node" and not steps:
                    steps = ["next"]
                out.append(("bind", x, r, steps, "val %s = %s" % (x, src_of(r, steps))))
                held.append((x, kind))
            elif pick == "change":
                out.append(change(vars_))
            elif pick == "show" and held:
                out.append(show(*rng.choice(held)))
            elif pick == "scalar" and held:
                nodes = [x for x, kind in held if kind == "node"]
                if nodes:
                    x, k, t = rng.choice(nodes), rng.randint(10, 99), name("t")
                    out.append(("write", x, [], t, "w", lambda k=k: k, '%s["w"] = %d' % (t, k)))
            elif pick == "if" and depth:
                flag = rng.random() < 0.6
                out.append(("if", flag, block(depth - 1, vars_, held, rng.randint(1, 3)),
                            block(depth - 1, vars_, held, rng.randint(0, 2)),
                            "if go == %d then" % (1 if flag else 2)))
            elif pick == "loop" and depth:
                out.append(("loop", rng.randint(1, 3), block(depth - 1, vars_, held, rng.randint(2, 5)), name("body")))
            elif pick == "call" and depth:
                out.append(("call", block(depth - 1, vars_, held, rng.randint(1, 3)), name("f")))
            elif pick == "walk" and depth and cursors:
                c, x = rng.choice(cursors), name("x")
                kind = rng.choice(["s", "l", "node", "u"])
                steps = ["next"] if kind == "node" else [kind]
                body = [("bind", x, c, steps, "val %s = %s" % (x, src_of(c, steps))),
                        ("set", c, lambda env, c=c: read(env[c], ["next"]), '%s = %s["next"]' % (c, c))]
                body += block(0, vars_, held + [(x, kind)], rng.randint(0, 2))
                body.append(show(x, kind))
                r = rng.choice(roots)
                out.append(("set", c, lambda env, r=r: env[r], "%s = %s" % (c, r)))
                out.append(("loop", rng.randint(2, 4), body, name("body")))
            elif pick == "union":
                q, d, x = name("q"), name("d"), name("x")
                src, make = node(2)
                kind = rng.choice(["s", "l", "node"])
                steps = ["next"] if kind == "node" else rng.choice([[kind], ["next", kind]])
                inner = [("bind", x, q, steps, "val %s = %s" % (x, src_of(q, steps)))]
                direct = rng.random() < 0.5
                inner.append(("set", q, lambda env: 7, "%s = 7" % q if direct else "%s()" % d))
                inner.append(show(x, kind))
                out.append(("union", q, d, make, inner,
                            ["var %s: N | Int32 = %s" % (q, src), "val %s = (): Null =>" % d, "  %s = 7" % q,
                             "  return null", "if %s is N then" % q]))
        for x, kind in held[-3:]:
            out.append(show(x, kind))
        return out

    everything = roots + cursors
    start = []
    for r in roots:
        src, make = node(3)
        start.append((r, make, "var %s: N | Null = %s" % (r, src)))
    for c in cursors:
        r = rng.choice(roots)
        start.append((c, r, "var %s: N | Null = %s" % (c, r)))
    program = block(2, everything, [], rng.randint(4, 12))
    for r in everything:
        program.append(("bind", "z" + r, r, ["s"], 'val z%s = %s["s"]' % (r, r)))
        program.append(show("z" + r, "s"))

    def emit(statements, indent, lines):
        for st in statements:
            tag = st[0]
            if tag == "bind":
                lines.append(indent + st[4])
            elif tag == "show" or tag == "showu":
                lines.append(indent + st[3])
            elif tag == "set":
                lines.append(indent + st[3])
            elif tag == "write":
                _, r, steps, t, _field, _make, what = st
                lines += [indent + "val %s = %s" % (t, src_of(r, steps)), indent + "if %s != null then" % t]
                lines += [indent + "  " + l for l in what.split("\n")]
            elif tag == "if":
                lines.append(indent + st[4])
                emit(st[2], indent + "  ", lines)
                if st[3]:
                    lines.append(indent + "else")
                    emit(st[3], indent + "  ", lines)
            elif tag == "loop":
                lines.append(indent + "val %s = (i%s: Int32): Null =>" % (st[3], st[3]))
                emit(st[2], indent + "  ", lines)
                lines += [indent + "  return null", indent + "range(0, %d).for(%s)" % (st[1], st[3])]
            elif tag == "call":
                lines.append(indent + "val %s = (): Null =>" % st[2])
                emit(st[1], indent + "  ", lines)
                lines += [indent + "  return null", indent + "%s()" % st[2]]
            else:
                lines += [indent + l for l in st[5]]
                emit(st[4], indent + "  ", lines)

    out = []

    def shown(v):
        if v is None:
            return "null"
        if isinstance(v, list):
            return show_list(v)
        return str(v)

    def show_list(v):
        return show(v, False) if False else "[%s]" % ", ".join('"%s"' % x for x in v)

    def run(statements, env):
        for st in statements:
            tag = st[0]
            if tag == "bind":
                env[st[1]] = read(env[st[2]], st[3])
            elif tag == "show":
                out.append(shown(read(env[st[1]], st[2])))
            elif tag == "showu":
                v = env[st[1]]
                out.append(str(v) if isinstance(v, (str, int)) else "o")
            elif tag == "set":
                env[st[1]] = st[2](env)
            elif tag == "write":
                _, r, steps, _t, field, make, _ = st
                target = read(env[r], steps)
                if target is None:
                    continue
                if field == "+l":
                    target["l"].append(make())
                elif field == "+m":
                    target["m"]["k"] = make()
                else:
                    target[field] = make()
            elif tag == "if":
                run(st[2] if st[1] else st[3], env)
            elif tag == "loop":
                for _ in range(st[1]):
                    run(st[2], env)
            elif tag == "call":
                run(st[1], env)
            else:
                env[st[1]] = st[3]()
                run(st[4], env)

    env = {}
    for var, make, _ in start:
        env[var] = env[make] if isinstance(make, str) else make()
    run(program, env)
    lines = ["var go = 1"] + [line for _, _, line in start]
    emit(program, "", lines)
    where = rng.choice(["module", "main", "async", "async"])
    imports = ('import { print } from "std/io"\nimport { toString } from "std/string"\n'
               'import { for, range } from "std/iter"\nimport { push, length } from "std/array"\n')
    decl = 'type N = { "s": String, "w": Int32, "next": N | Null, "l": String[], "m": { String: N }, "u": String | Int32 | N }\n'
    if where == "main":
        lines = ["val main = (): Null =>"] + ["  " + l for l in lines] + ["  return null", "main()"]
    elif where == "async":
        imports += 'import { async, await } from "std/async"\n'
        lines = (["val main = (): Int32 =>"] + ["  " + l for l in lines] + ["  return 0", "print(toString(async(main).await()))"])
        out.append("0")
    return {"code": imports + decl + "\n".join(lines) + "\n", "expect": [(out, False)]}


# ---------------------------------------------------------------- elem


def elem_case(rng):
    """Combinator callbacks over a record list that let the element, or a field of it, outlive the step.

    Python runs the same operations for the expected output; its dicts and lists are references as Lin's are."""
    count = [0]

    def text():
        k = rng.randint(1, 99)
        return ("${%d}-%d" % (k, k)), "%d-%d" % (k, k)

    def record():
        """(source, maker)"""
        name_src, name = text()
        n = rng.randint(1, 20)
        tags = [text() for _ in range(rng.randint(0, 2))]
        sub = text() if rng.random() < 0.7 else None
        d = [rng.randint(1, 9) for _ in range(rng.randint(0, 2))] if rng.random() < 0.7 else None
        src = '{ "name": "%s", "n": %d, "tags": [%s], "sub": %s, "d": %s }' % (
            name_src, n, ", ".join('"%s"' % a for a, _ in tags), '{ "s": "%s" }' % sub[0] if sub else "null",
            "null" if d is None else "[%s]" % ", ".join('{ "v": %d }' % v for v in d))
        return src, lambda: {"name": name, "n": n, "tags": [b for _, b in tags], "sub": {"s": sub[1]} if sub else None,
                             "d": None if d is None else [{"v": v} for v in d]}

    class Fault(Exception):
        pass

    out = []

    def quoted(items):
        return "[%s]" % ", ".join('"%s"' % t for t in items)

    def shown(r):
        if r is None:
            out.append("-")
            return
        out.extend([r["name"], str(r["n"]), quoted(r["tags"]), r["sub"]["s"] if r["sub"] else "null",
                    "null" if r["d"] is None else "[%s]" % ", ".join('{"v": %d}' % v["v"] for v in r["d"])])

    size = rng.randint(1, 5)
    initial = [record() for _ in range(size)]
    env = {}
    writes = rng.random() < 0.55
    where = rng.choice(["module", "main", "main", "async", "async"])
    faulting = where == "async" and rng.random() < 0.5
    alias = rng.random() < 0.5

    def action():
        """(statement in a callback over element `x` at `i`, effect)"""
        kinds = ["keep", "push", "box", "map", "capture", "kname", "ktags", "ksub", "kd", "print", "nested", "heap"]
        if writes:
            kinds += ["slot", "slot", "slotfn", "field", "field", "field", "fieldfn", "rebind", "cut", "cut", "cut",
                      "cutfn"] + (["slotalias", "cutalias"] if alias else [])
        kind = rng.choice(kinds)
        guard = rng.choice(["", "", "if i == %d then " % rng.randint(0, 2), 'if x["n"] > %d then ' % rng.randint(3, 15)])

        def when(x, i):
            if guard.startswith("if i"):
                return i == int(guard.split()[3])
            if guard:
                return x["n"] > int(guard.split()[3])
            return True

        def act(line, effect):
            return guard + line, lambda x, i: when(x, i) and effect(x, i)

        if kind == "keep":
            return act("last = x", lambda x, i: env.__setitem__("last", x))
        if kind == "push":
            return act("other.push(x)", lambda x, i: env["other"].append(x))
        if kind == "box":
            return act('box["r"] = x', lambda x, i: env["box"].__setitem__("r", x))
        if kind == "map":
            return act('m["k${i % 2}"] = x', lambda x, i: env["m"].__setitem__("k%d" % (i % 2), x))
        if kind == "capture":
            return act('saved.push((): String => x["name"])', lambda x, i: env["saved"].append(x))
        if kind == "kname":
            return act('names.push(x["name"])', lambda x, i: env["names"].append(x["name"]))
        if kind == "ktags":
            return act('tags = x["tags"]', lambda x, i: env.__setitem__("tags", x["tags"]))
        if kind == "ksub":
            return act('sub = x["sub"]', lambda x, i: env.__setitem__("sub", x["sub"]))
        if kind == "kd":
            return act('ds = x["d"]', lambda x, i: env.__setitem__("ds", x["d"]))
        if kind == "print":
            field = rng.choice(["name", "n"])
            return act('print(toString(x["%s"]))' % field, lambda x, i: out.append(str(x[field])))
        if kind == "heap":
            src, v = text()
            return act('x["tags"].push("%s")' % src, lambda x, i: x["tags"].append(v))
        if kind == "nested":
            k = rng.randint(0, 4)

            def nested(x, i):
                arr = env["shared"]
                for j in range(len(arr)):
                    if j == k:
                        env["last"] = arr[j]
            return act("shared.for((y, j) => if j == %d then last = y else null)" % k, nested)
        if kind in ("slot", "slotfn", "slotalias"):
            src, make = record()
            offset = rng.choice([0, 0, 1, -1])
            index = {0: "i", 1: "i + 1", -1: "i - 1"}[offset]
            name = {"slot": "shared", "slotalias": "al"}.get(kind)

            def slot(x, i, kind=kind):
                arr = env["al"] if kind == "slotalias" else env["shared"]
                j = i + offset
                if 0 <= j < len(arr):
                    arr[j] = make()
            count[0] += 1
            if kind == "slotfn":
                f = "rep%d" % count[0]
                env.setdefault("funcs", []).extend(["val %s = (j: Int32): Null =>" % f,
                                                    "  if j >= 0 && j < shared.length() then shared[j] = %s" % src,
                                                    "  return null"])
                return act("%s(%s)" % (f, index), slot)
            return act("if %s >= 0 && %s < %s.length() then %s[%s] = %s" % (index, index, name, name, index, src), slot)
        if kind in ("cut", "cutfn", "cutalias"):
            name = "al" if kind == "cutalias" else "shared"
            how = rng.choice(["drop", "take", "slice", "droppush", "clear"])
            n = rng.randint(0, 3)
            src, make = record()
            line = {"drop": "%s = %s.drop(%d)" % (name, name, n), "take": "%s = %s.take(%d)" % (name, name, n),
                    "slice": "%s = %s.slice(0, %s.length() - 1)" % (name, name, name),
                    "droppush": "%s = %s.drop(1)" % (name, name), "clear": "%s = %s.take(0)" % (name, name)}[how]

            def cut(x, i, name=name, how=how):
                arr = env[name]
                env[name] = {"drop": lambda: arr[n:], "take": lambda: arr[:n], "slice": lambda: arr[:-1],
                             "droppush": lambda: arr[1:], "clear": lambda: []}[how]()
                if how == "droppush":
                    env[name].append(make())
            if how == "slice":
                line = "if %s.length() > 0 then %s" % (name, line)
                if guard:
                    how, guard_line = "slice", guard
            then = ["%s.push(%s)" % (name, src)] if how == "droppush" else []
            if kind == "cutfn" or then or (how == "slice" and guard):
                count[0] += 1
                f = "cut%d" % count[0]
                env.setdefault("funcs", []).extend(["val %s = (): Null =>" % f] + ["  " + l for l in [line] + then] + ["  return null"])
                return act("%s()" % f, cut)
            return act(line, cut)
        if kind == "rebind":
            src, make = record()
            return act("shared = [%s]" % src, lambda x, i: env.__setitem__("shared", [make()]))
        field = rng.choice(["name", "tags", "sub", "d", "n"])
        src, v = text()
        value, made = {"name": ('"%s"' % src, lambda: v), "tags": ('["%s"]' % src, lambda: [v]),
                       "sub": rng.choice([("null", lambda: None), ('{ "s": "%s" }' % src, lambda: {"s": v})]),
                       "d": rng.choice([("null", lambda: None), ('[{ "v": 7 }]', lambda: [{"v": 7}])]),
                       "n": ("42", lambda: 42)}[field]
        effect = lambda x, i: x.__setitem__(field, made())
        if kind == "fieldfn":
            count[0] += 1
            f = "wr%d" % count[0]
            env.setdefault("funcs", []).extend(["val %s = (r: R): Null =>" % f, '  r["%s"] = %s' % (field, value), "  return null"])
            return act("%s(x)" % f, effect)
        return act('x["%s"] = %s' % (field, value), effect)

    loops = []
    for number in range(rng.randint(1, 4)):
        terminal = rng.choice(["for", "for", "map", "filter", "reduce", "some", "every", "find", "while"])
        chain = rng.choice(["", "", "", ".filter((y, j) => y[\"n\"] > %d)" % rng.randint(0, 10), ".map((y, j) => y)"])
        if terminal == "while":
            chain = ""
        actions = [action() for _ in range(rng.randint(1, 4))]
        k = rng.randint(0, 4)
        yields = rng.choice(["x", "x", "name", "tags"])
        boom = rng.randint(0, 3) if faulting and rng.random() < 0.6 else None
        loops.append((terminal, chain, actions, k, yields, boom, number))

    lines = []
    for terminal, chain, actions, k, yields, boom, number in loops:
        body = [line for line, _ in actions]
        if boom is not None:
            body.append("if i == %d then print(toString([1][i + 9]))" % boom)
        result = {"for": "null", "map": {"x": "x", "name": 'x["name"]', "tags": 'x["tags"]'}[yields],
                  "filter": 'x["n"] %% 2 == %d' % (k % 2), "reduce": "if i == %d then x else a" % k,
                  "some": "i == %d" % k, "every": "i != %d" % k, "find": "i == %d" % k, "while": "i < %d" % k}[terminal]
        params = "a, x, i" if terminal == "reduce" else "x, i"
        seed = "start, " if terminal == "reduce" else ""
        bind = "" if terminal in ("for", "while") else "val res%d = " % number
        lines.append("%sshared%s.%s(%s(%s) =>" % (bind, chain, terminal, seed, params))
        lines += ["  " + line for line in body] + ["  return %s" % result, ")"]
        if terminal == "map":
            if yields == "x":
                lines.append("res%d.for((r, j) => show(r))" % number)
            else:
                lines.append("res%d.for((r, j) => print(toString(r)))" % number)
        elif terminal == "filter":
            lines.append("res%d.for((r, j) => show(r))" % number)
        elif terminal in ("find", "reduce"):
            lines.append("show(res%d)" % number)
        elif terminal in ("some", "every"):
            lines.append("print(toString(res%d))" % number)
        lines += ["show(last)", "show(box[\"r\"])"]
    lines += ['show(m["k0"])', 'show(m["k1"])', "other.for((r, j) => show(r))", "shared.for((r, j) => show(r))",
              "al.for((r, j) => show(r))", "saved.for((g, j) => print(g()))", "print(toString(names))", "print(toString(tags))",
              'print(toString(sub["s"]))', "print(toString(ds))"]

    def run():
        arr = [make() for _, make in initial]
        env.update(shared=arr, al=arr if alias else [], last=None, other=[], box={"r": None}, m={}, saved=[], names=[],
                   tags=[], sub=None, ds=None)
        for terminal, chain, actions, k, yields, boom, number in loops:
            items = env["shared"]
            if chain.startswith(".filter"):
                limit = int(chain.rstrip(")").split()[-1])
                items = [r for r in items if r["n"] > limit]
            elif chain.startswith(".map"):
                items = list(items)
            results, acc, found, answer = [], None, None, terminal == "every"
            i = 0
            while i < len(items):
                x = items[i]
                for _, effect in actions:
                    effect(x, i)
                if boom is not None and i == boom:
                    raise Fault()
                if terminal == "map":
                    results.append(x if yields == "x" else x[yields])
                elif terminal == "filter":
                    if x["n"] % 2 == k % 2:
                        results.append(x)
                elif terminal == "reduce" and i == k:
                    acc = x
                elif terminal == "some" and i == k:
                    answer = True
                    break
                elif terminal == "every" and i == k:
                    answer = False
                    break
                elif terminal == "find" and i == k:
                    found = x
                    break
                elif terminal == "while" and not i < k:
                    break
                i += 1
            if terminal == "map":
                for r in results:
                    if yields == "x":
                        shown(r)
                    else:
                        out.append(r if yields == "name" else quoted(r))
            elif terminal == "filter":
                for r in results:
                    shown(r)
            elif terminal == "find":
                shown(found)
            elif terminal == "reduce":
                shown(acc)
            elif terminal in ("some", "every"):
                out.append("true" if answer else "false")
            shown(env["last"])
            shown(env["box"]["r"])
        shown(env["m"].get("k0"))
        shown(env["m"].get("k1"))
        for part in ("other", "shared", "al"):
            for r in env[part]:
                shown(r)
        for x in env["saved"]:
            out.append(x["name"])
        out.append(quoted(env["names"]))
        out.append(quoted(env["tags"]))
        out.append(env["sub"]["s"] if env["sub"] else "null")
        out.append("null" if env["ds"] is None else "[%s]" % ", ".join('{"v": %d}' % v["v"] for v in env["ds"]))

    faulted = False
    try:
        run()
    except Fault:
        faulted = True

    listing = ", ".join(src for src, _ in initial)
    if rng.random() < 0.3:
        setup = ["var shared: R[] = []"] + ["shared.push(%s)" % src for src, _ in initial]
    else:
        setup = ["var shared: R[] = [%s]" % listing]
    setup += ["var al: R[] = shared" if alias else "var al: R[] = []", "var last: R | Null = null", "var other: R[] = []",
              'val box: { "r": R | Null } = { "r": null }', "val m: { String: R } = {}", "var saved: (() => String)[] = []",
              "var names: String[] = []", "var tags: String[] = []", "var sub: S | Null = null", "var ds: D[] | Null = null",
              "val start: R | Null = null",
              "val show = (r: R | Null): Null =>", "  if r != null then", '    print(r["name"])', '    print(toString(r["n"]))',
              '    print(toString(r["tags"]))', '    print(toString(r["sub"]["s"]))', '    print(toString(r["d"]))', "  else",
              '    print("-")', "  return null"]
    lines = setup + env.pop("funcs", []) + lines
    if rng.random() < 0.3:
        lines = [re.sub(r"^(\s*)var shared: R\[\] = (.*)$", r'\1var q: { "items": R[] } = { "items": \2 }', l) for l in lines]
        lines = [re.sub(r"\bshared\b", 'q["items"]', l) for l in lines]
    imports = ('import { print } from "std/io"\nimport { toString } from "std/string"\n'
               'import { for, while, map, filter, reduce, some, every, find, take, drop } from "std/iter"\n'
               'import { push, length, slice } from "std/array"\n')
    decls = ('type S = { "s": String }\ntype D = { "v": Int32 }\n'
             'type R = { "name": String, "n": Int32, "tags": String[], "sub": S | Null, "d": D[] | Null }\n')
    if where == "main":
        lines = ["val main = (): Null =>"] + ["  " + l for l in lines] + ["  return null", "main()"]
    elif where == "async":
        imports += 'import { async, await } from "std/async"\n'
        lines = (["val main = (): Int32 =>"] + ["  " + l for l in lines] + ["  return 0", "val got = async(main).await()",
                  'print(if got is Int32 then "done" else "fault")'])
        out.append("fault" if faulted else "done")
    return {"code": imports + decls + "\n".join(lines) + "\n", "expect": [(out, False)]}


# ---------------------------------------------------------------- unionfirst


def unionfirst_case(rng):
    """A union declared among its variants in any order, recursive through maps and lists, built by a literal
    and read back with `is`; against a reference compiler (--ref)."""
    names = ["Leaf", "All"] + rng.sample(["Nam", "Two"], rng.randint(0, 2))
    holds = {"map": ("{ String: T }", False), "maps": ("{ String: { String: T } }", False),
             "nmap": ("{ String: T } | Null", False), "list": ("T[]", False), "nlist": ("T[] | Null", False),
             "mapl": ("{ String: T[] }", False), "listm": ("{ String: T }[]", False), "one": ("T | Null", False),
             "nmapl": ("{ String: T[] } | Null", False)}
    how = rng.choice(sorted(holds))
    ftype = holds[how][0]
    value_field = {"Leaf": ("v", "Int32"), "Nam": ("s", "String"), "Two": ("b", "Boolean")}
    decls = ['type Leaf = { "t": "leaf", "v": Int32 }', 'type All = { "t": "all", "w": %s }' % ftype,
             "type T = %s" % " | ".join(rng.sample(names, len(names)))]
    if "Nam" in names:
        decls.append('type Nam = { "t": "nam", "s": String }')
    if "Two" in names:
        decls.append('type Two = { "t": "two", "b": Boolean }')
    rng.shuffle(decls)

    def leaf():
        which = rng.choice([n for n in names if n != "All"])
        k = rng.randint(1, 9)
        field, _ = value_field[which]
        lit = {"v": str(k), "s": '"${%d}-n"' % k, "b": rng.choice(["true", "false"])}[field]
        return which, '{ "t": "%s", "%s": %s }' % (which.lower(), field, lit)

    def node(depth):
        if depth and rng.random() < 0.3:
            return "All", all_(depth - 1)
        return leaf()

    def all_(depth):
        first = node(depth)
        keys = ["k"] + ["j"] * rng.randint(0, 1)

        def entry(i):
            return first[1] if i == 0 else node(depth)[1]

        def mapping(inner):
            return "{ %s }" % ", ".join('"%s": %s' % (key, inner(i)) for i, key in enumerate(keys))

        def listing():
            return "[%s]" % ", ".join(entry(i) for i in range(len(keys)))
        body = {"map": lambda: mapping(entry), "nmap": lambda: mapping(entry), "maps": lambda: '{ "o": %s }' % mapping(entry),
                "list": listing, "nlist": listing, "mapl": lambda: mapping(lambda i: "[%s]" % entry(i)),
                "nmapl": lambda: mapping(lambda i: "[%s]" % entry(i)), "listm": lambda: "[%s]" % mapping(entry),
                "one": lambda: entry(0)}[how]()
        all_.first = first
        return '{ "t": "all", "w": %s }' % body

    literal = all_(1)
    first_kind = all_.first[0]
    nullable = how in ("nmap", "nlist", "one", "nmapl")
    build = rng.choice(["val", "val", "return", "argument", "list", "map", "field"])
    lines = {"val": ["val root: T = %s" % literal], "return": ["val make = (): T => %s" % literal, "val root = make()"],
             "argument": ["val same = (x: T): T => x", "val root = same(%s)" % literal],
             "list": ["val items: T[] = [%s]" % literal, "val root = items[0]"],
             "map": ['val items: { String: T } = { "r": %s }' % literal, 'val root = items["r"]'],
             "field": ['val box: { "r": T } = { "r": %s }' % literal, 'val root = box["r"]']}[build]
    lines.append("print(root)")
    steps = ["if root is All then", '  val w = root["w"]']
    indent = "  "
    if nullable:
        steps.append("  if w != null then")
        indent = "    "
    # the first element the literal holds, by the path to it
    get = {"map": ['w["k"]'], "nmap": ['w["k"]'], "maps": ['w["o"]', 'got0["k"]'], "list": ["w[0]"], "nlist": ["w[0]"],
           "mapl": ['w["k"]', "got0[0]"], "nmapl": ['w["k"]', "got0[0]"], "listm": ["w[0]", 'got0["k"]'], "one": ["w"]}[how]
    if len(get) == 2:
        steps.append("%sval got0 = %s" % (indent, get[0]))
        if not get[0].startswith("w["  ) or not get[0].endswith("0]"):
            steps.append("%sif got0 != null then" % indent)
            indent += "  "
        steps.append("%sval y = %s" % (indent, get[1]))
    else:
        steps.append("%sval y = %s" % (indent, get[0]))
    steps.append("%sif y is %s then" % (indent, first_kind))
    inner = indent + "  "
    if first_kind == "All":
        steps.append('%sprint(y["t"])' % inner)
    else:
        field = value_field[first_kind][0]
        new = {"v": "41", "s": '"z"', "b": "true"}[field]
        steps.append('%sprint(toString(y["%s"]))' % (inner, field))
        if rng.random() < 0.7:
            steps.append('%sy["%s"] = %s' % (inner, field, new))
    steps += ["%selse" % indent, '%sprint("other")' % inner]
    lines += steps + ["print(root)"]
    if rng.random() < 0.4:
        lines = ["val main = (): Null =>"] + ["  " + l for l in lines] + ["  return null", "main()"]
    imports = 'import { print } from "std/io"\nimport { toString } from "std/string"\n'
    if rng.random() < 0.25:
        types = [d.split()[1] for d in decls]
        lib = "".join("export %s\n" % d for d in decls)
        code = imports + 'import { %s } from "lib"\n' % ", ".join(types) + "\n".join(lines) + "\n"
        return {"code": code, "files": {"lib.lin": lib, "a.lin": code}, "differential": True}
    return {"code": imports + "\n".join(decls + lines) + "\n", "differential": True}


# ---------------------------------------------------------------- grow


def grow_case(rng):
    """Lists that grow, shrink, are inserted into and replaced while loops run over them, or over the
    length of another list. An access past the end must fault; Python runs the same operations."""
    element = rng.choice(["Int32", "Int32", "String", "R"])
    count = [0]

    class Fault(Exception):
        pass

    def item():
        """(source, maker)"""
        k = rng.randint(1, 99)
        if element == "Int32":
            return str(k), lambda: k
        if element == "String":
            return '"${%d}-s"' % k, lambda: "%d-s" % k
        return '{ "n": %d, "s": "${%d}-r" }' % (k, k), lambda: {"n": k, "s": "%d-r" % k}

    def shown(v):
        if element == "R":
            return "%s/%d" % (v["s"], v["n"])
        return str(v)

    def show_src(x):
        if element == "R":
            return 'print("${%s["s"]}/${toString(%s["n"])}")' % (x, x)
        return "print(toString(%s))" % x

    names = ["a", "b", "c"][:rng.randint(2, 3)]
    out, funcs = [], []
    env = {}

    def check(lst, k):
        if not 0 <= k < len(lst):
            raise Fault()

    def mutate(index):
        """(line, effect(scope)) changing a list; `index` is the loop's index name or None."""
        xs, ys = rng.choice(names), rng.choice(names)
        k = rng.randint(0, 4)
        ksrc, kfn = str(k), lambda scope: k
        if index and rng.random() < 0.5:
            off = rng.choice([0, 0, 1, -1])
            ksrc = {0: index, 1: index + " + 1", -1: index + " - 1"}[off]
            kfn = lambda scope: scope[index] + off
        src, make = item()
        kind = rng.choice(["push", "push", "pop", "pop", "removeAt", "insertAt", "set", "set", "rebind", "drop",
                           "take", "alias", "pushfrom", "fn", "filled"])
        safe = rng.random() < 0.85
        if kind == "push":
            return "%s.push(%s)" % (xs, src), lambda scope: env[xs].append(make())
        if kind == "pop":
            return "%s.pop()" % xs, lambda scope: env[xs].pop() if env[xs] else None
        if kind == "removeAt":
            def remove(scope):
                i = kfn(scope)
                if i < 0:
                    i += len(env[xs])
                if 0 <= i < len(env[xs]):
                    del env[xs][i]
            return "%s.removeAt(%s)" % (xs, ksrc), remove
        if kind == "insertAt":
            def insert(scope):
                i = kfn(scope)
                n = len(env[xs])
                if safe and not 0 <= i <= n:
                    return
                if i < 0:
                    i += n
                if not 0 <= i <= n:
                    raise Fault()
                env[xs].insert(i, make())
            line = "%s.insertAt(%s, %s)" % (xs, ksrc, src)
            if safe:
                line = "if %s >= 0 && %s <= %s.length() then %s" % (ksrc, ksrc, xs, line)
            return line, insert
        if kind in ("set", "pushfrom"):
            def store(scope):
                i = kfn(scope)
                if safe and not 0 <= i < len(env[xs]):
                    return
                if kind == "set":
                    check(env[xs], i)
                    env[xs][i] = make()
                else:
                    check(env[xs], i)
                    env[ys].append(env[xs][i])
            line = "%s[%s] = %s" % (xs, ksrc, src) if kind == "set" else "%s.push(%s[%s])" % (ys, xs, ksrc)
            if safe:
                line = "if %s >= 0 && %s < %s.length() then %s" % (ksrc, ksrc, xs, line)
            return line, store
        if kind == "rebind":
            items = [item() for _ in range(rng.randint(0, 3))]
            return ("%s = [%s]" % (xs, ", ".join(a for a, _ in items)),
                    lambda scope: env.__setitem__(xs, [m() for _, m in items]))
        if kind == "drop":
            return "%s = %s.drop(1)" % (xs, xs), lambda scope: env.__setitem__(xs, env[xs][1:])
        if kind == "take":
            return "%s = %s.take(%d)" % (xs, xs, k), lambda scope: env.__setitem__(xs, env[xs][:k])
        if kind == "alias":
            return "%s = %s" % (xs, ys), lambda scope: env.__setitem__(xs, env[ys])
        if kind == "filled":
            n = rng.randint(0, 4)
            return ("%s = arrayAllocateFilled(%d, %s)" % (xs, n, src),
                    lambda scope: env.__setitem__(xs, (lambda v: [v] * n)(make())))
        count[0] += 1
        f = "f%d" % count[0]
        op = rng.choice(["pop", "push", "removeAt"])
        body = {"pop": "  l.pop()", "push": "  l.push(%s)" % src, "removeAt": "  l.removeAt(0)"}[op]
        funcs.extend(["val %s = (l: %s[]): Null =>" % (f, element), body, "  return null"])

        def call(scope):
            lst = env[xs]
            if op == "push":
                lst.append(make())
            elif lst:
                lst.pop(-1 if op == "pop" else 0)
        return "%s(%s)" % (f, xs), call

    def read(index):
        xs = rng.choice(names)
        kind = rng.choice(["len", "elem", "elem", "elem", "cur"])
        if kind == "len":
            return "print(toString(%s.length()))" % xs, lambda scope: out.append(str(len(env[xs])))
        if kind == "cur" and scope_has_x[0]:
            return show_src(scope_has_x[0]), None
        k = rng.randint(0, 4)
        ksrc, kfn = str(k), lambda scope: k
        if index and rng.random() < 0.7:
            ksrc, kfn = index, lambda scope: scope[index]
        safe = rng.random() < 0.6

        def get(scope):
            i = kfn(scope)
            if safe and not 0 <= i < len(env[xs]):
                return
            check(env[xs], i)
            out.append(shown(env[xs][i]))
        line = show_src("%s[%s]" % (xs, ksrc))
        if safe:
            line = "if %s < %s.length() then %s" % (ksrc, xs, line)
        return line, get

    scope_has_x = [None]

    def statement(index, depth):
        """(lines, effect(scope))"""
        pick = rng.choice(["mutate", "mutate", "mutate", "read", "read", "loop" if depth else "mutate"])
        if pick == "mutate":
            line, effect = mutate(index)
            return [line], effect
        if pick == "read":
            line, effect = read(index)
            if effect is None:
                x = scope_has_x[0]
                return [line], lambda scope: out.append(shown(scope[x]))
            return [line], effect
        return loop(depth - 1)

    def loop(depth):
        count[0] += 1
        n = count[0]
        kind = rng.choice(["for", "for", "rangelen", "rangelen", "rangeval", "map", "filter"])
        xs, ys = rng.choice(names), rng.choice(names)
        x, i = "x%d" % n, "i%d" % n
        over_elements = kind in ("for", "map", "filter")
        saved = scope_has_x[0]
        if over_elements:
            scope_has_x[0] = x
        body = [statement(i, depth) for _ in range(rng.randint(1, 4))]
        if over_elements and (element == "R" or rng.random() < 0.8):
            body.append(([show_src(x)], lambda scope, x=x: out.append(shown(scope[x]))))
        elif not over_elements:
            guard = rng.random() < 0.3
            line = show_src("%s[%s]" % (ys, i))
            if guard:
                line = "if %s < %s.length() then %s" % (i, ys, line)

            def at(scope, ys=ys, guard=guard):
                if guard and not scope[i] < len(env[ys]):
                    return
                check(env[ys], scope[i])
                out.append(shown(env[ys][scope[i]]))
            body.append(([line], at))
        scope_has_x[0] = saved
        lines = ["val body%d = (%s): %s =>" % (n, "%s: %s, %s: Int32" % (x, element, i) if over_elements else "%s: Int32" % i,
                                               {"map": element, "filter": "Boolean"}.get(kind, "Null"))]
        for text, _ in body:
            lines += ["  " + l for l in text]
        lines.append("  return %s" % {"map": x, "filter": "true"}.get(kind, "null"))
        if kind == "for":
            lines.append("%s.for(body%d)" % (xs, n))
        elif kind == "rangelen":
            lines.append("range(0, %s.length()).for(body%d)" % (ys, n))
        elif kind == "rangeval":
            src, make = item()
            lines += ["val len%d = %s.length()" % (n, ys), "%s.push(%s)" % (ys, src), "%s.pop()" % ys, "%s.pop()" % ys,
                      "range(0, len%d).for(body%d)" % (n, n)]
        else:
            lines += ["val res%d = %s.%s(body%d)" % (n, xs, kind, n)]
            if rng.random() < 0.7:
                lines.append("res%d.for((r, j) => %s)" % (n, show_src("r")))
                show_result = True
            else:
                show_result = False

        def effect(scope):
            results = []
            if over_elements:
                arr = env[xs]
                total = len(arr)
            elif kind == "rangelen":
                total = len(env[ys])
            else:
                total = len(env[ys])
                env[ys].append(make())
                env[ys].pop()
                if env[ys]:
                    env[ys].pop()
            for step in range(total):
                inner = dict(scope)
                inner[i] = step
                if over_elements:
                    check(arr, step)
                    inner[x] = arr[step]
                    seen = arr[step]
                for _, run_ in body:
                    run_(inner)
                if kind in ("map", "filter"):
                    results.append(seen)
            if kind in ("map", "filter") and show_result:
                for r in results:
                    out.append(shown(r))
        return lines, effect

    initial = {name: [item() for _ in range(rng.randint(1, 5))] for name in names}
    program = [statement(None, 2) for _ in range(rng.randint(1, 3))] + [loop(1)] + [statement(None, 2) for _ in range(rng.randint(0, 3))]
    for name in names:
        program.append((["%s.for((r, j) => %s)" % (name, show_src("r"))],
                        lambda scope, name=name: [out.append(shown(r)) for r in env[name]]))
    env.update({name: [m() for _, m in initial[name]] for name in names})
    faulted = False
    try:
        for _, effect in program:
            effect({})
    except Fault:
        faulted = True
    lines = ["var %s: %s[] = [%s]" % (name, element, ", ".join(a for a, _ in initial[name])) for name in names]
    lines += funcs
    for text, _ in program:
        lines += text
    imports = ('import { print } from "std/io"\nimport { toString } from "std/string"\n'
               'import { for, range, map, filter, take, drop } from "std/iter"\n'
               'import { push, length, pop, removeAt, insertAt, arrayAllocateFilled } from "std/array"\n')
    decls = 'type R = { "n": Int32, "s": String }\n'
    where = "async" if faulted else rng.choice(["module", "main", "async"])
    if where == "main":
        lines = ["val main = (): Null =>"] + ["  " + l for l in lines] + ["  return null", "main()"]
    elif where == "async":
        imports += 'import { async, await } from "std/async"\n'
        lines = (["val main = (): Int32 =>"] + ["  " + l for l in lines] + ["  return 0", "val got = async(main).await()",
                  'print(if got is Int32 then "done" else "fault")'])
        out.append("fault" if faulted else "done")
    return {"code": imports + decls + "\n".join(lines) + "\n", "expect": [(out, False)], "faults_ok": faulted}


# ---------------------------------------------------------------- order

# What is done with the narrowed value: lines before the test, lines inside it; `W x` writes or reads x["u"].
NARROWED_USES = {
    "direct": ([], ["W g"]),
    "param": (["val set = (x: R): Null =>", "  W x", "  return null"], ["set(g)"]),
    "push": ([], ["val e: R[] = []", "e.push(g)", "W e[0]"]),
    "set": ([], ['val e: R[] = [{ "type": "r", "u": 1$ }]', "e[0] = g", "W e[0]"]),
    "lit": ([], ["val e: R[] = [g]", "W e[0]"]),
    "bare": ([], ["val e = [g]", "W e[0]"]),
    "spread": ([], ["val d = [g]", "val e: R[] = [...d]", "W e[0]"]),
    "gone": (["val one = <E>(x: E): E[] => [x]"], ["val e: R[] = one(g)", "W e[0]"]),
    "gone_bare": (["val one = <E>(x: E): E[] => [x]"], ["val e = one(g)", "W e[0]"]),
    "gid": (["val id = <E>(x: E): E => x"], ["val e: R = id(g)", "W e"]),
    "gpush": (["val add = <E>(a: E[], x: E): E[] =>", "  a.push(x)", "  return a"], ["val d: R[] = []", "val e = add(d, g)", "W e[0]"]),
    "gbox": (["val box = <E>(x: E): { \"v\": E } => { \"v\": x }"], ["val e = box(g)", 'W e["v"]']),
    "map": ([], ["val e = [g].map(x => x)", "W e[0]"]),
    "mapcap": ([], ["val e: R[] = [0].map(i => g)", "W e[0]"]),
    "filter": ([], ["val e = [g].filter(x => true)", "W e[0]"]),
    "reduce": ([], ["val e = [g].reduce(g, (a, x) => x)", "W e"]),
    "forin": ([], ["[g].for(x =>", "  W x", "  return null", ")"]),
    "closure": ([], ["val f = (): Null =>", "  W g", "  return null", "f()"]),
    "closret": ([], ["val f = (): R => g", "val e = f()", "W e"]),
    "cb": (["val call = (f: (R) => Null, x: R): Null => f(x)"], ["call(y =>", "  W y", "  return null", ", g)"]),
    "ret": (["val id2 = (x: R): R => x"], ["val e = id2(g)", "W e"]),
    "val": ([], ["val e: R = g", "W e"]),
    "var": ([], ["var e: R = g", "W e"]),
    "field": ([], ['val e: { "f": R } = { "f": g }', 'W e["f"]']),
    "anonfield": ([], ['val e = { "f": g }', 'W e["f"]']),
    "assignfield": ([], ['val e: { "f": R } = { "f": { "type": "r", "u": 1$ } }', 'e["f"] = g', 'W e["f"]']),
    "mapv": ([], ['val e: { String: R } = { "k": g }', 'val d = e["k"]', "if d != null then", "  W d"]),
    "mapset": ([], ['val e: { String: R } = {}', 'e["k"] = g', 'val d = e["k"]', "if d != null then", "  W d"]),
    "tuple": ([], ["val e: [R, Int32] = [g, 0]", "W e[0]"]),
    "any": ([], ["val e: AnyVal = g", "W e"]),
    "anylist": ([], ["val e: AnyVal[] = [g]", "val d = e[0]", "W d"]),
    "tlist": ([], ["val e: T[] = [g]", 'print(e)']),
    "tparam": (["val see = (x: T): Null => print(x)"], ["see(g)"]),
}
NARROWED_TESTS = {
    "if": (["if g is R then"], 1, False),
    "match": (["match g", "  is R =>"], 2, True),
    "else": (["if g is L then", '  print("l")', "else"], 1, False),
    "ifnot": (["if g is L || g == null then", '  print("l")', "else"], 1, False),
}


def order_case(rng):
    """A variant narrowed out of a recursive sum and put to a use, against a reference compiler (--ref)."""
    u, first, other = rng.choice([("Int32", "1", "2"), ("1 | 2", "1", "2"), ("String", '"a"', '"b"')])
    through = rng.choice(["field", "list", "map", "third", "inline"])
    member, empty, more = {
        "field": ('"next": T | Null', '"next": null', []),
        "list": ('"next": T[]', '"next": []', []),
        "map": ('"next": { String: T }', '"next": {}', []),
        "third": ('"next": Box | Null', '"next": null', ['type Box = { "t": T | Null }']),
        "inline": ('"next": T | Null', '"next": null', []),
    }[through]
    record = '{ "type": "r", "u": %s, %s }' % (u, member)
    decls = ['type L = { "type": "l", "n": Int32 }', "type R = %s" % record,
             "type T = L | %s" % (record if through == "inline" else "R")] + more
    rng.shuffle(decls)
    slot = rng.choice(["T", "T | Null"])
    build, get = rng.choice([("val h: %s = @", "h"), ("val h: (%s)[] = [@]", "h[0]"), ('val h: { "t": %s } = { "t": @ }', 'h["t"]'),
                             ('val h: { String: %s } = { "k": @ }', 'h["k"]'), ("val h: [%s, Int32] = [@, 0]", "h[0]")])
    before, inside = NARROWED_USES[rng.choice(sorted(NARROWED_USES))]
    # In the `else` of `if g is L` a nullable value may still be null, which an R[] cannot hold.
    head, depth, arms = NARROWED_TESTS[rng.choice(sorted(t for t in NARROWED_TESTS if slot == "T" or t != "else"))]
    write = rng.random() < 0.8

    def ops(lines):
        done = []
        for line in lines:
            text = line.strip()
            if text.startswith("W "):
                x = text[2:]
                done.append(line[:len(line) - len(line.lstrip())] +
                            ('%s["u"] = %s' % (x, other) if write else 'print(%s["u"])' % x))
            else:
                done.append(line.replace("1$", "%s, %s" % (first, empty)))
        return done
    lit = '{ "type": "r", "u": %s, %s }' % (first, empty)
    body = (build % slot).replace("@", lit).split("\n") + ["val g = %s" % get] + ops(before) + head
    body += ["  " * depth + line for line in ops(inside)]
    if arms:
        body.append("  else => null")
    body.append("print(h)")
    if rng.random() < 0.5:
        body = ["val main = (): Null =>"] + ["  " + line for line in body] + ["  return null", "main()"]
    imports = ('import { print } from "std/io"\nimport { push } from "std/array"\n'
               'import { map, filter, reduce, for } from "std/iter"\n')
    if rng.random() < 0.3:
        names = [d.split()[1] for d in decls]
        lib = "".join("export %s\n" % d for d in decls)
        code = imports + 'import { %s } from "lib"\n' % ", ".join(names) + "\n".join(body) + "\n"
        return {"code": code, "files": {"lib.lin": lib, "a.lin": code}, "differential": True}
    return {"code": imports + "\n".join(decls + body) + "\n", "differential": True}


def declaration_order(text, seed):
    """The program with its top-level type declarations reversed or shuffled among their own lines."""
    lines = text.split("\n")
    at = [i for i, line in enumerate(lines) if re.match(r"(export )?type ", line)]
    types = [lines[i] for i in at]
    if seed is None:
        types.reverse()
    else:
        random.Random(seed).shuffle(types)
    for i, line in zip(at, types):
        lines[i] = line
    return "\n".join(lines)


def make_case(args, family, index):
    case = FAMILIES[family](random.Random("%d:%s:%d" % (args.seed, family, index)))
    if args.order == "keep":
        return case
    seed = None if args.order == "reverse" else "%d:%d" % (args.seed, index)

    def arrange(text):
        return declaration_order(text, seed)
    if "code" in case:
        case["code"] = arrange(case["code"])
    if case.get("files"):
        case["files"] = {name: arrange(content) for name, content in case["files"].items()}
    if "build" in case:
        build = case["build"]
        case["build"] = lambda keep: (arrange(build(keep)[0]),) + tuple(build(keep)[1:])
    case["arrange"] = arrange
    return case


# Open issues a program can reach. Programs that reach one are not run; they are counted by issue.
KNOWN_OPEN = {
    "#1257": "a tuple slot takes a value of another type through AnyVal",
    "#1258": "a write through a wider is-narrowed name is unchecked when the type is recursive through a list",
    "batch21-stray-field": "a field of a proven AnyVal changed to a type outside its declared one reads as null or wrongly",
    "#1218": "a discriminated union widened to a larger union or to AnyVal is copied",
}

WRITE_TYPES = {
    "R": 'type R = { "n": Int32, "s": String }',
    "L": "type L = Int32[]",
    "M": "type M = { String: Int32 }",
    "C": 'type C = { "kind": "c", "n": Int32 }',
    "N": 'type N = { "r": R, "l": L, "m": M, "rs": R[] }',
}

# The writes reached through a nested record.
NESTED_WRITES = ["record", "list", "push", "map", "element", "replace"]
WRITE_DECLS = list(WRITE_TYPES.values()) + [
    'type Q = { "kind": "q", "w": Int32 }',
    'type S = { "other": String }',
]


def fresh(kind, k):
    if kind == "R":
        return {"n": k, "s": "s%d" % (k % 3)}
    if kind == "L":
        return [k, k + 1]
    if kind == "M":
        return {"k": k}
    if kind == "N":
        return {"r": fresh("R", k), "l": fresh("L", k), "m": fresh("M", k), "rs": [fresh("R", k + 1)]}
    return {"kind": "c", "n": k}


def writes_for(rng, t):
    return rng.choice(NESTED_WRITES if t == "N" else ["set", "push"])


# The statement that writes through the name `{x}`, and the same write on the model.
def write_line(kind, how, x, k):
    if kind == "N":
        if how == "record":
            return '%s["r"]["n"] = %s' % (x, k)
        if how in ("list", "push"):
            return write_line("L", "set" if how == "list" else "push", '%s["l"]' % x, k)
        if how == "map":
            return '%s["m"]["k"] = %s' % (x, k)
        if how == "element":
            return 'if length(%s["rs"]) > 0 then %s["rs"][0]["n"] = %s' % (x, x, k)
        return '%s["r"] = { "n": %s, "s": "new" }' % (x, k)
    if kind in ("R", "C"):
        return '%s["n"] = %s' % (x, k)
    if kind == "M":
        return '%s["k"] = %s' % (x, k)
    if how == "push":
        return "if length(%s) < 6 then push(%s, %s)" % (x, x, k)
    return "if length(%s) > 0 then %s[0] = %s" % (x, x, k)


def write_model(kind, how, value, k):
    if kind == "N":
        if how == "record":
            value["r"]["n"] = k
        elif how in ("list", "push"):
            write_model("L", "set" if how == "list" else "push", value["l"], k)
        elif how == "map":
            value["m"]["k"] = k
        elif how == "element":
            if value["rs"]:
                value["rs"][0]["n"] = k
        else:
            value["r"] = {"n": k, "s": "new"}
        return
    if kind in ("R", "C"):
        value["n"] = k
    elif kind == "M":
        value["k"] = k
    elif how == "push":
        if len(value) < 6:
            value.append(k)
    elif value:
        value[0] = k


def writes_library():
    lines = ['import { push, length } from "std/array"'] + WRITE_DECLS
    for kind in WRITE_TYPES:
        lit = lin(fresh(kind, 0))
        lines += [
            "var slot_%s: %s = %s" % (kind, kind, lit),
            "export val put_%s = (x: %s): Null => slot_%s = x" % (kind, kind, kind),
            "export val get_%s = (): %s => slot_%s" % (kind, kind, kind),
            "export val write_%s = (x: %s, k: Int32): Null =>\n  %s" % (kind, kind, write_line(kind, "record" if kind == "N" else "set", "x", "k")),
        ]
    return "\n".join(lines) + "\n"


# How a value of kind `t` is passed on. Each gives (lines, result is a copy) for source `a` into `b`.
def hold_typed(t, a, b, i, k):
    return ["val %s: %s = %s" % (b, t, a)]


def hold_field(t, a, b, i, k):
    return ['val h%d: { "f": %s, "k": Int32 } = { "f": %s, "k": 1 }' % (i, t, a), 'val %s: %s = h%d["f"]' % (b, t, i)]


def hold_list(t, a, b, i, k):
    return ["val h%d: %s[] = [%s]" % (i, t, a), "val %s: %s = h%d[0]" % (b, t, i)]


def hold_push(t, a, b, i, k):
    return ["val h%d: %s[] = []" % (i, t), "push(h%d, %s)" % (i, a), "val %s: %s = h%d[0]" % (b, t, i)]


def hold_map(t, a, b, i, k):
    return ['val h%d: { String: %s } = { "x": %s }' % (i, t, a),
            'val %s: %s = h%d["x"] ?? %s' % (b, t, i, lin(fresh(t, k)))]


def hold_tuple(t, a, b, i, k):
    return ["val h%d: [%s, Int32] = [%s, 1]" % (i, t, a), "val %s: %s = h%d[0]" % (b, t, i)]


def hold_param(t, a, b, i, k):
    return ["val f%d = (x: %s): %s => x" % (i, t, t), "val %s: %s = f%d(%s)" % (b, t, i, a)]


def hold_generic(t, a, b, i, k):
    return ["val %s: %s = same(%s)" % (b, t, a)]


def hold_closure(t, a, b, i, k):
    return ["val f%d = (): %s => %s" % (i, t, a), "val %s: %s = f%d()" % (b, t, i)]


def hold_partial(t, a, b, i, k):
    return ["val f%d = (x: %s, n: Int32): %s => x" % (i, t, t), "val p%d = f%d(%s,)" % (i, i, a),
            "val %s: %s = p%d(1)" % (b, t, i)]


def hold_module(t, a, b, i, k):
    return ["put_%s(%s)" % (t, a), "val %s: %s = get_%s()" % (b, t, t)]


def hold_wrapper(t, a, b, i, k):
    return ['val %s: %s = wrap(%s)["v"]' % (b, t, a)]


HOLDS = {"typed": hold_typed, "field": hold_field, "list": hold_list, "push": hold_push, "map": hold_map,
         "tuple": hold_tuple, "param": hold_param, "generic": hold_generic, "closure": hold_closure,
         "partial": hold_partial, "module": hold_module, "wrapper": hold_wrapper}


def shares_inside(value, seen):
    """Whether two places inside `value` hold the same object."""
    if not isinstance(value, (dict, list)):
        return False
    if id(value) in seen:
        return True
    seen.add(id(value))
    return any(shares_inside(v, seen) for v in (value.values() if isinstance(value, dict) else value))


def decoded(value):
    """What fromJson gives: a full copy. Whether it keeps sharing within one value is not specified."""
    if shares_inside(value, set()):
        raise KeyError("fromJson of a value that shares within itself")
    return copy.deepcopy(value)


def widened(t):
    out = {"int": "%s | Int32" % t, "text": "%s | String" % t, "any": "AnyVal"}
    if t == "R":
        out["other"] = "R | S"
        # A record can be taken for the first of these maps, so it is copied into that union.
        out["keyed"] = "R | { String: Int32 | String }"
        out["unkeyed"] = "R | { String: Int32 }"
    if t == "C":
        out = {"int": "C | Int32", "sum": "C | Q", "any": "AnyVal"}
    return out


def narrow_lines(t, via, how, wide, b, k):
    """`b`, of type `t`, taken back out of `wide`."""
    other = lin(fresh(t, k))
    if how == "is":
        return ["var n_%s: %s = %s" % (b, t, other), "if %s is %s then n_%s = %s" % (wide, t, b, wide),
                "val %s: %s = n_%s" % (b, t, b)]
    if how == "match":
        return ["val %s: %s = match %s\n  is %s => %s\n  else => %s" % (b, t, wide, t, wide, other)]
    return ["var n_%s: %s = %s" % (b, t, other), "val d_%s = %s.fromJson(%s)" % (b, t, wide),
            "if d_%s is %s then n_%s = d_%s" % (b, t, b, b), "val %s: %s = n_%s" % (b, t, b)]


class WriteOp:
    def __init__(self, lines, run, known=None):
        self.lines, self.run, self.known = lines, run, known


def writes_case(rng):
    count = [0]

    def name():
        count[0] += 1
        return "a%d" % count[0]

    ops, names = [], []  # names: (name, type)
    for _ in range(rng.randint(1, 3)):
        t = rng.choice(["R", "R", "L", "M", "C", "N", "N"])
        a, k = name(), rng.randint(1, 90)

        def run(env, out, a=a, t=t, k=k):
            env[a] = fresh(t, k)

        ops.append(WriteOp(["val %s: %s = %s" % (a, t, lin(fresh(t, k)))], run))
        names.append((a, t))
    for i in range(rng.randint(2, 9)):
        a, t = rng.choice(names)
        choice = rng.random()
        k = rng.randint(100, 999)
        if choice < 0.4:
            hold = rng.choice(sorted(HOLDS))
            b = name()
            if True:

                def run(env, out, a=a, b=b):
                    env[b] = env[a]

                ops.append(WriteOp(HOLDS[hold](t, a, b, i, k), run))
                names.append((b, t))
        elif choice < 0.65:
            kind, wide = rng.choice(sorted(widened(t).items()))
            how = rng.choice(["is", "match"] + (["fromJson", "fromJson"] if kind == "any" else []))
            w, b = "w%d" % i, name()
            # A record put where a map may also be, or into a tagged sum, is a converted copy.
            copied = kind == "sum"
            known = "#1218" if kind == "sum" else None
            written = None
            if rng.random() < 0.4 and kind in ("any", "int", "text", "other", "unkeyed") and not (t == "C" and kind != "any"):
                written = ("record" if t == "N" else rng.choice(["set", "push"]), k)

            def run(env, out, a=a, b=b, copied=copied, written=written, t=t, how=how):
                env[b] = copy.copy(env[a]) if copied else env[a]
                if written:
                    write_model(t, written[0], env[b], written[1])
                if how == "fromJson":
                    env[b] = decoded(env[b])

            lines = ["val %s: %s = %s" % (w, wide, a)]
            if written and kind == "any":
                key = {"R": '"n"', "C": '"n"', "M": '"k"', "L": "0", "N": '"r"]["n"'}[t]
                lines.append("%s[%s] = %d" % (w, key, written[1]))

                def run(env, out, a=a, b=b, written=written, t=t, how=how):
                    if t != "L" or env[a]:
                        write_model(t, "record" if t == "N" else "set", env[a], written[1])
                    env[b] = decoded(env[a]) if how == "fromJson" else env[a]

                if t == "L":
                    lines[-1] = "if length(%s) > 0 then %s" % (a, lines[-1])
            elif written:
                lines.append("if %s is %s then\n  %s" % (w, t, write_line(t, written[0], w, written[1])))
            ops.append(WriteOp(lines + narrow_lines(t, kind, how, w, b, k), run, known))
            names.append((b, t))
        elif choice < 0.77 and any(u == "N" for _, u in names):
            holder = rng.choice([n for n, u in names if u == "N"])
            part = rng.choice(["r", "l", "m", "rs"])
            kind = {"r": "R", "l": "L", "m": "M", "rs": "R"}[part]
            parts = [n for n, u in names if u == kind]
            if parts and rng.random() < 0.4:
                # Put a named value inside the nested record.
                b = rng.choice(parts)

                def run(env, out, holder=holder, b=b, part=part):
                    if part != "rs":
                        env[holder][part] = env[b]
                    elif len(env[holder]["rs"]) < 4:
                        env[holder]["rs"].insert(len(env[holder]["rs"]), env[b])

                line = ('if length(%s["rs"]) < 4 then push(%s["rs"], %s)' % (holder, holder, b) if part == "rs"
                        else '%s["%s"] = %s' % (holder, part, b))
                ops.append(WriteOp([line], run))
            else:
                b = name()

                def run(env, out, holder=holder, b=b, part=part, k=k):
                    if part != "rs":
                        env[b] = env[holder][part]
                    else:
                        env[b] = env[holder]["rs"][0] if env[holder]["rs"] else fresh("R", k)

                if part == "rs":
                    lines = ["var t_%s: R = %s" % (b, lin(fresh("R", k))),
                             'if length(%s["rs"]) > 0 then t_%s = %s["rs"][0]' % (holder, b, holder),
                             "val %s: R = t_%s" % (b, b)]
                else:
                    lines = ['val %s: %s = %s["%s"]' % (b, kind, holder, part)]
                ops.append(WriteOp(lines, run))
                names.append((b, kind))
        elif choice < 0.92:
            how = writes_for(rng, t)
            site = rng.choice(["direct", "direct", "function", "partial", "closure", "module", "loop"])
            if site in ("module",):
                how = "record" if t == "N" else "set"
            if site == "direct":
                lines = [write_line(t, how, a, k)]
            elif site == "function":
                lines = ["val g%d = (x: %s): Null =>\n  %s\n  return null" % (i, t, write_line(t, how, "x", k)),
                         "g%d(%s)" % (i, a)]
            elif site == "partial":
                lines = ["val g%d = (x: %s, n: Int32): Null =>\n  %s\n  return null" % (i, t, write_line(t, how, "x", k)),
                         "val q%d = g%d(%s,)" % (i, i, a), "q%d(1)" % i]
            elif site == "closure":
                lines = ["val g%d = (): Null =>\n  %s\n  return null" % (i, write_line(t, how, a, k)), "g%d()" % i]
            elif site == "module":
                lines = ["write_%s(%s, %d)" % (t, a, k)]
            else:
                lines = ["val o%d: %s[] = [%s]" % (i, t, a),
                         "o%d.for(x =>\n    %s\n)" % (i, write_line(t, how, "x", k))]

            def run(env, out, a=a, t=t, how=how, k=k):
                write_model(t, how, env[a], k)

            ops.append(WriteOp(lines, run))
        else:
            def run(env, out, a=a):
                out.append(show(env[a]))

            ops.append(WriteOp(["print(toString(%s))" % a], run))

    scoped = rng.random() < 0.5
    lib = writes_library()
    header = [
        'import { print } from "std/io"', 'import { toString } from "std/string"', 'import { for } from "std/iter"',
        'import { push, length } from "std/array"',
        "import { %s } from \"lib\"" % ", ".join("%s_%s" % (p, t) for p in ("put", "get", "write") for t in WRITE_TYPES),
    ] + WRITE_DECLS + ["val same = <U>(u: U): U => u", 'val wrap = <U>(u: U): { "v": U } => { "v": u }']

    def build(keep):
        env, out, lines, defined = {}, [], [], []
        for i in keep:
            op = ops[i]
            before = set(env)
            op.run(env, out)
            lines += op.lines
            defined += [n for n in env if n not in before]
        for n in defined:
            lines.append("print(toString(%s))" % n)
            out.append(show(env[n]))
        if scoped:
            body = "\n".join("  " + l for line in lines for l in line.split("\n"))
            lines = ["val main = (): Null =>\n%s\n  return null" % body, "main()"]
        return "\n".join(header + lines) + "\n", [(out, False)]

    return {"ops": ops, "build": build, "files": {"lib.lin": lib},
            "known": lambda keep: sorted({ops[i].known for i in keep if ops[i].known})}


# ---------------------------------------------------------------- running

FAMILIES = {"share": share_case, "union": union_case, "anyval": any_case, "shape": shape_case, "effects": effects_case, "writes": writes_case, "proof": proof_case, "windows": window_case, "fields": field_case, "hold": hold_case, "closures": closure_case, "walk": walk_case, "build": build_case, "matrix": matrix_case, "narrow": narrow_case, "inner": inner_case, "literal": literal_case, "escape": escape_case, "retype": retype_case, "slices": slices_case, "defaults": defaults_case, "chains": chains_case, "tuples": tuples_case, "mutual": mutual_case, "borrow": borrow_case, "order": order_case, "grow": grow_case, "cycle": cycle_case, "litunion": litunion_case, "unionfirst": unionfirst_case, "elem": elem_case, "chainval": chainval_case}


def arranged(case, keep):
    """The program and its accepted outcomes, using the operations in `keep`."""
    if "code" in case:
        return case["code"], case["expect"]
    if "build" in case:
        return case["build"](keep)
    ops = [case["ops"][i] for i in keep]
    env, out = copy.deepcopy(case["env"]), []
    for op in ops:
        op.run(env, out)
    case["dump"](env, out)
    body = list(case["setup"]) + [op.code for op in ops]
    held = [n for n in env if n[0] in "pns" and n not in ("xs", "ys", "m", "h", "g", "t", "root")]
    if "root" in case["env"]:
        body.append("print(toString(root))")
    else:
        body += ["print(toString(%s))" % n for n in ["xs", "m", "h", "t"]]
        body += ["print(toString(%s))" % n for n in held if n[0] == "p"]
        body += ["print(toString(%s))" % n for n in env if n[0] in "ns" and n in held]
    def function(signature, lines, call):
        inner = "\n".join("  " + l for line in lines for l in line.split("\n"))
        text = "val main = %s: Null =>\n%s\n  return null" % (signature, inner)
        return text if call is None else text + "\nmain(%s)" % call

    if case["wrap"] == "params":
        # Lists and records reached through parameters are read and written by other routes.
        names = "xs, ys, m, h, g, t"
        signature = "(xs: E[], ys: E[], m: { String: E }, h: H, g: E[][], t: [E, Int32])"
        setup = len(case["setup"])
        inner = "\n".join("  " + l for l in case["setup"])
        text = "%s\nval start = (): Null =>\n%s\n  return main(%s)\nstart()" % (
            function(signature, body[setup:], None), inner, names)
    elif case["wrap"]:
        text = function("()", body, "")
    else:
        text = "\n".join(body)
    return case["header"] + text + "\n", [(out, False)]


def render(case, keep):
    """`arranged`, with the case's declaration order applied to a program built from operations."""
    text, expect = arranged(case, keep)
    if "arrange" in case and "code" not in case and "build" not in case:
        text = case["arrange"](text)
    return text, expect


def broke(returncode, log):
    """Whether a failed build is the compiler's fault: a type error never says any of these."""
    return returncode < 0 or any(sign in log for sign in (
        "panicked", "LLVM", "Build failed", "internal component", "compiler bug", "undefined symbol", "undefined reference"))


# ---------------------------------------------------------------- chained reads
#
# Every family's programs end with reads of what they hold: one path read as a chain (field, index,
# `.at`, field, through lists, maps and tuples) and one step at a time. The two must agree.

SCALARS = {"Int32", "Int64", "UInt32", "UInt8", "Float64", "String", "Boolean"}


def parse_type(text):
    """("scalar",) | ("name", n) | ("record", {key: t}) | ("map", t) | ("list", t) | ("tuple", [t]) |
    ("union", [t]) | ("null",) | ("other",)"""
    tokens = re.findall(r'"[^"]*"|\w+|\[\]|[{}\[\]:,|()&]|=>|\S', text)
    pos = 0

    def peek():
        return tokens[pos] if pos < len(tokens) else None

    def take():
        nonlocal pos
        pos += 1
        return tokens[pos - 1]

    def union():
        arms = [postfix()]
        while peek() == "|":
            take()
            arms.append(postfix())
        return arms[0] if len(arms) == 1 else ("union", arms)

    def postfix():
        t = atom()
        while peek() == "[]":
            take()
            t = ("list", t)
        return t

    def atom():
        head = take()
        if head == "{":
            fields, mapped = {}, None
            while peek() != "}":
                key = take()
                take()
                if key.startswith('"'):
                    fields[key[1:-1]] = union()
                else:
                    mapped = union()
                if peek() == ",":
                    take()
            take()
            return ("map", mapped) if mapped else ("record", fields)
        if head == "[":
            items = []
            while peek() != "]":
                items.append(union())
                if peek() == ",":
                    take()
            take()
            return ("tuple", items)
        if head == "(":
            t = union()
            if take() != ")":
                raise ValueError(text)
            return t
        if head == "Null":
            return ("null",)
        if head in SCALARS or head.startswith('"') or head.isdigit():
            return ("scalar",)
        if re.match(r"\w+$", head):
            return ("name", head)
        raise ValueError(text)

    t = union()
    if pos != len(tokens):
        raise ValueError(text)
    return t


def read_paths(t, types, depth):
    """Paths from a value of type t down to a scalar: [(step, ...)]."""
    seen = 0
    while t[0] == "name" and t[1] in types and seen < 8:
        t, seen = types[t[1]], seen + 1
    if t[0] == "scalar":
        return [()]
    if depth == 0:
        return []
    found = []
    if t[0] == "record":
        for key, v in t[1].items():
            found += [(("field", '"%s"' % key),) + p for p in read_paths(v, types, depth - 1)]
    elif t[0] == "map":
        for key in ("k", "k0", "a"):
            found += [(("field", '"%s"' % key),) + p for p in read_paths(t[1], types, depth - 1)]
    elif t[0] == "list":
        for how in ("index", "at"):
            found += [((how, 0),) + p for p in read_paths(t[1], types, depth - 1)]
    elif t[0] == "tuple":
        for i, v in enumerate(t[1]):
            found += [(("tuple", i),) + p for p in read_paths(v, types, depth - 1)]
    elif t[0] == "union":
        for arm in t[1]:
            found += read_paths(arm, types, depth)
    return found


def step_text(expr, step):
    how, key = step
    return "%s.at(%s)" % (expr, key) if how == "at" else "%s[%s]" % (expr, key)


def probe_blocks(text, rng):
    """(insert position, indent, [block lines]) or None."""
    lines = text.rstrip("\n").split("\n")
    types = {}
    for line in lines:
        m = re.match(r"(?:export )?type (\w+) = (.*)$", line)
        if m:
            try:
                types[m.group(1)] = parse_type(m.group(2))
            except (ValueError, IndexError):
                pass
    position, indent = len(lines), ""
    if "val main = (): " in text:
        returns = [i for i, l in enumerate(lines) if re.match(r"  return (null|0)$", l)]
        if not returns:
            return None
        position, indent = returns[-1], "  "
    start = next((i for i, l in enumerate(lines) if l.startswith("val main = (): ")), 0) if indent else 0
    candidates = []
    for line in lines[start:position]:
        m = re.match(r"%s(?:val|var) (\w+): (.+?) = " % indent, line)
        # #1352: indexing a name initialised with null does not build.
        if not m or line.endswith("= null"):
            continue
        try:
            t = parse_type(m.group(2))
        except (ValueError, IndexError):
            continue
        candidates += [(m.group(1), p) for p in read_paths(t, types, 4) if len(p) >= 2]
    if not candidates:
        return None
    rng.shuffle(candidates)
    blocks = []
    for name, path in sorted(candidates[:8] + sorted(candidates[8:], key=lambda c: len(c[1]))[:8], key=lambda c: c[0]):
        n = len(blocks)
        chain, expr, stepped = name, name, []
        for k, step in enumerate(path):
            chain = step_text(chain, step)
            stepped.append("val q%d_%d = %s" % (n, k, step_text(expr, step)))
            expr = "q%d_%d" % (n, k)
        # An index past the end faults, so it is read only where the list has the element.
        guards = []
        prefix = name
        for k, step in enumerate(path):
            if step[0] == "index":
                guards.append("if (%s.at(0)) != null then" % prefix)
            prefix = step_text(prefix, step)
        body = ['print("#p %d c ${toString(%s)}")' % (n, chain)] + stepped + ['print("#p %d s ${toString(%s)}")' % (n, expr)]
        for guard in reversed(guards):
            body = [guard] + ["  " + l for l in body]
        blocks.append([indent + l + " //@q%d" % n for l in ["if true then"] + ["  " + b for b in body]])
    return position, blocks


def add_probes(runner, text, tag):
    """The program with the chained reads the checker accepts, or None."""
    found = probe_blocks(text, random.Random(text))
    if not found:
        return None
    position, blocks = found
    while blocks:
        lines = text.rstrip("\n").split("\n")
        taken = {name for l in lines if l.startswith("import {") for name in re.findall(r"\w+", l.split("}")[0])[1:]}
        imports = ['import { %s } from "%s"' % (n, m) for n, m in
                   (("print", "std/io"), ("toString", "std/string"), ("at", "std/array")) if n not in taken]
        inserted = [l for block in blocks for l in block]
        probed = "\n".join(imports + lines[:position] + inserted + lines[position:]) + "\n"
        refused, _ = runner.refused(probed, tag)
        if not refused:
            return probed
        source = probed.split("\n")
        dropped = {int(m.group(1)) for n in refused if n <= len(source)
                   for m in [re.search(r"//@q(\d+)$", source[n - 1])] if m}
        if not dropped:
            return None
        blocks = [b for b in blocks if int(b[0].rsplit("@q", 1)[1]) not in dropped]
    return None


def split_probes(got):
    """(the program's own lines, a description of the first chain that disagrees or None)"""
    own, reads = [], {}
    for line in got:
        m = re.match(r"#p (\d+) ([cs]) (.*)$", line)
        if not m:
            own.append(line)
            continue
        reads.setdefault(int(m.group(1)), {})[m.group(2)] = m.group(3)
    for n, pair in sorted(reads.items()):
        if pair.get("c") != pair.get("s"):
            return own, "chain %d read %r, step by step %r" % (n, pair.get("c"), pair.get("s"))
    return own, None


def limit_memory():
    """A program that loops while allocating stops at 4 GiB and does not take the machine's memory."""
    resource.setrlimit(resource.RLIMIT_AS, (4 << 30, 4 << 30))


class Runner:
    def __init__(self, args):
        self.args = args
        self.env = dict(os.environ)
        self.env.pop("LIN_RUNTIME_LIB", None)
        if args.asan:
            self.env["LIN_SANITIZE"] = "address"
        elif args.runtime:
            self.env["LIN_RUNTIME_LIB"] = args.runtime

    def refused(self, text, tag):
        """The lines the type checker reports errors on."""
        work = os.path.join(self.args.out, "work", tag)
        os.makedirs(work, exist_ok=True)
        src = os.path.join(work, "a.lin")
        with open(src, "w") as f:
            f.write(text)
        try:
            found = subprocess.run([self.args.lin, "check", src], env=self.env, capture_output=True, text=True,
                                   errors="replace", timeout=120, cwd=work)
        except subprocess.TimeoutExpired:
            return set(), ""
        finally:
            shutil.rmtree(work, ignore_errors=True)
        log = re.sub(r"\x1b\[[0-9;]*m", "", found.stdout + found.stderr)
        errors = [block for block in re.split(r"(?m)^(?=\S*Error|\S*Warning|Advice)", log) if "Error" in block[:40]]
        return ({int(n) for block in errors for n in re.findall(r"a\.lin:(\d+):", block)} if found.returncode else set()), log

    def compiles(self, text, tag, files=None):
        """The log of a build the compiler broke on, optimised or not; a refusal is no failure."""
        work = os.path.join(self.args.out, "work", tag)
        os.makedirs(work, exist_ok=True)
        try:
            for name, content in (files or {"a.lin": text}).items():
                with open(os.path.join(work, name), "w") as f:
                    f.write(content)
            for extra in ({}, {"LIN_NO_OPT": "1"}):
                built = subprocess.run([self.args.lin, "build", os.path.join(work, "a.lin"), "-o",
                                        os.path.join(work, "a.bin")], env=dict(self.env, **extra),
                                       capture_output=True, text=True, errors="replace", timeout=180, cwd=work)
                log = built.stdout + built.stderr
                if built.returncode != 0 and broke(built.returncode, log):
                    return log[-800:]
            return ""
        except subprocess.TimeoutExpired:
            return "build timeout"
        finally:
            shutil.rmtree(work, ignore_errors=True)

    def check(self, text, expect, tag, as_json=False, files=None, faults_ok=False):
        work = os.path.join(self.args.out, "work", tag)
        os.makedirs(work, exist_ok=True)
        try:
            src, out = os.path.join(work, "a.lin"), os.path.join(work, "a.bin")
            for name, content in (files or {"a.lin": text}).items():
                with open(os.path.join(work, name), "w") as f:
                    f.write(content)
            for name, extra in [("opt", {})] + ([] if self.args.asan else [("noopt", {"LIN_NO_OPT": "1"})]):
                try:
                    build = subprocess.run([self.args.lin, "build", src, "-o", out], env=dict(self.env, **extra),
                                           capture_output=True, text=True, errors="replace", timeout=180, cwd=work)
                except subprocess.TimeoutExpired:
                    return "build-timeout", ""
                if build.returncode != 0:
                    log = build.stdout + build.stderr
                    if broke(build.returncode, log):
                        return "build-crash", log[-800:]
                    return "rejected", log[:800]
                try:
                    run = subprocess.run([out], env=dict(self.env, ASAN_OPTIONS="detect_leaks=1"), capture_output=True,
                                         text=True, errors="replace", timeout=20,
                                         preexec_fn=None if self.args.asan else limit_memory)
                except subprocess.TimeoutExpired:
                    return "run-timeout", ""
                os.remove(out)
                got, disagreement = split_probes(run.stdout.split("\n")[:-1])
                if as_json:
                    got = [canonical(line) for line in got]
                detail = "%s: exit %d\n%s\n--- stderr\n%s\n--- expected\n%s" % (
                    name, run.returncode, run.stdout[-1500:], run.stderr[-800:],
                    "\n--- or\n".join("\n".join(lines) + ("\n<fault>" if fault else "") for lines, fault in expect))
                # A fault ends the program without releasing anything, so what it still holds is no leak.
                leaked = "LeakSanitizer" in run.stderr and "Runtime error" not in run.stderr
                if "ERROR: AddressSanitizer" in run.stderr or leaked:
                    return "asan", run.stderr[:2000]
                if run.returncode < 0:
                    return "signal", detail
                if run.returncode > 0 and ("copy" in run.stderr or "copied" in run.stderr):
                    continue
                if not any(got == lines and (run.returncode != 0) == fault for lines, fault in expect):
                    return ("fault" if run.returncode else "wrong"), detail
                if disagreement:
                    return "chain", disagreement + "\n" + detail
                if run.returncode and not faults_ok and "AnyVal" not in run.stderr and "out of bounds" not in run.stderr:
                    return "fault-without-anyval", detail
            return "ok", ""
        finally:
            shutil.rmtree(work, ignore_errors=True)


# ---------------------------------------------------------------- over-refusal


def outcome(runner, text, tag, files=None):
    """("refused", message), ("fault", message) or ("ran", lines) for one optimised build."""
    work = os.path.join(runner.args.out, "work", tag)
    os.makedirs(work, exist_ok=True)
    try:
        for name, content in (files or {"a.lin": text}).items():
            with open(os.path.join(work, name), "w") as f:
                f.write(content)
        out = os.path.join(work, "a.bin")
        build = subprocess.run([runner.args.lin, "build", os.path.join(work, "a.lin"), "-o", out], env=runner.env,
                               capture_output=True, text=True, errors="replace", timeout=180, cwd=work)
        if build.returncode != 0:
            log = re.sub(r"\x1b\[[0-9;]*m", "", build.stdout + build.stderr)
            if broke(build.returncode, log):
                return "crash", log[-800:]
            found = re.search(r"(?m)^\S*Error.*$", log)
            return "refused", found.group(0) if found else log[:200]
        run = subprocess.run([out], env=runner.env, capture_output=True, text=True, errors="replace", timeout=20)
        os.remove(out)
        if run.returncode != 0:
            found = re.search(r"Runtime error.*", run.stderr)
            return "fault", found.group(0) if found else "exit %d" % run.returncode
        return "ran", run.stdout.split("\n")[:-1]
    except subprocess.TimeoutExpired:
        return "timeout", ""
    finally:
        shutil.rmtree(work, ignore_errors=True)


def over_refusals(case, runner, refs, tag):
    """(message, references that run it, program, parts) where a reference prints what the model expects and the
    compiler under test refuses or faults."""

    def judge(text, expect, files):
        new = outcome(runner, text, tag, files)
        # A compiler that breaks has failed whatever the references do.
        if new[0] == "crash":
            symbol = re.search(r"undefined symbol `\w+`|panicked.*", new[1])
            return "BUILD CRASH: %s" % (symbol.group(0) if symbol else new[1][-200:]), []
        if new[0] not in ("refused", "fault"):
            return None
        # Only the first outcome is what the model expects; the others are behaviour it merely tolerates.
        good = [] if expect[0][1] else [expect[0][0]]
        ran = []
        for name, ref in refs:
            got = outcome(ref, text, tag + "-" + name, files)
            if got[0] == "ran" and got[1] in good:
                ran.append(name)
        return ("%s: %s" % new, ran) if ran else None

    def program(text, extra):
        return dict(extra, **{"a.lin": text}) if extra else None

    if "probe" in case:
        found = []
        for key in case["probe"]:
            text, expect, unsound = case["build"]([key])
            new = judge(text, expect, None)
            if new and new[0].startswith("BUILD CRASH"):
                found.append((new[0], [], text, None))
                continue
            # Only the branch the value takes shows what a reference prints for this probe.
            if unsound or len(expect[0][0]) < 1 or not case["taken"](key):
                continue
            verdict = new
            if verdict:
                found.append((verdict[0], verdict[1], text, None))
        return found
    keep = list(range(len(case.get("ops", []))))
    try:
        text, expect = render(case, keep)
    except (KeyError, IndexError):
        return []
    extra = case.get("files")
    files = program(text, extra) if "build" in case else extra
    verdict = judge(text, expect, files)
    if not verdict:
        return []
    if "spec" in case:
        smaller = True
        while smaller:
            smaller = False
            for spec in smaller_specs(case["spec"]):
                try:
                    candidate = effects_render(spec)
                except Invalid:
                    continue
                again = judge(candidate["code"], candidate["expect"], candidate["files"])
                if again and again[0] == verdict[0]:
                    case, verdict, text, files, smaller = candidate, again, candidate["code"], candidate["files"], True
                    break
    elif "ops" in case:
        position = len(keep) - 1
        while position >= 0:
            candidate = keep[:position] + keep[position + 1:]
            try:
                smaller_text, expect = render(case, candidate)
                again = judge(smaller_text, expect, program(smaller_text, extra) if "build" in case else extra)
                if again and again[0] == verdict[0]:
                    keep, verdict, text = candidate, again, smaller_text
                    files = program(text, extra) if "build" in case else extra
            except (KeyError, IndexError):
                pass
            position -= 1
    return [(verdict[0], verdict[1], text, files)]


def over_report(args, families, runner):
    refs = []
    for name, path, runtime in (r.split(":") for r in args.over):
        refs.append((name, Runner(argparse.Namespace(lin=os.path.abspath(path), runtime=os.path.abspath(runtime),
                                                     asan=False, out=args.out))))

    def one(index):
        family = families[index % len(families)]
        case = make_case(args, family, index)
        return family, index, over_refusals(case, runner, refs, str(index))

    groups = {}
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        for family, index, found in pool.map(one, range(args.start, args.start + args.count)):
            for message, ran, text, files in found:
                if files and len(files) > 1:
                    text = "".join("//// %s\n%s" % item for item in sorted(files.items()))
                group = re.sub(r"`[^`]*`", "`_`", re.sub(r"\{[^{}]*\}|\{[^{}]*\}", "{..}", message))
                group = re.sub(r"\b[NTQ]\d+\b|\b\d+\b", "_", group)[:160]
                groups.setdefault(group, []).append((len(text), family, index, ran, message, text))
    with open(os.path.join(args.out, "over.txt"), "w") as f:
        for group, rows in sorted(groups.items(), key=lambda item: -len(item[1])):
            rows.sort()
            size, family, index, ran, message, text = rows[0]
            f.write("=== %d x %s\nfamilies %s; run by %s\nsmallest (%s %d): %s\n%s\n" % (
                len(rows), group, sorted({r[1] for r in rows}), sorted({n for r in rows for n in r[3]}),
                family, index, message, text))
    print("%d refused or faulted but run by a reference, in %d groups; see over.txt" % (
        sum(map(len, groups.values())), len(groups)))


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--lin", required=True, help="compiler under test")
    parser.add_argument("--runtime", help="its liblin_runtime.a")
    parser.add_argument("--ref", help="a released compiler; failures it does not share are marked ref-ok")
    parser.add_argument("--over", action="append", metavar="NAME:LIN:RUNTIME",
                        help="list what this compiler refuses and that reference runs; repeatable")
    parser.add_argument("--family", choices=sorted(FAMILIES), action="append", help="default: all")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--order", choices=["keep", "reverse", "shuffle"], default="keep",
                        help="rearrange each program's top-level type declarations")
    parser.add_argument("--start", type=int, default=0, help="index of the first program")
    parser.add_argument("--count", type=int, default=100)
    parser.add_argument("--jobs", type=int, default=8)
    parser.add_argument("--no-chains", action="store_true", help="leave out the chained reads at the end of each program")
    parser.add_argument("--asan", action="store_true", help="build the programs with AddressSanitizer")
    parser.add_argument("--shrink", type=int, default=40, help="how many failures to shrink")
    parser.add_argument("--out", required=True, help="directory for work files and failing programs")
    args = parser.parse_args()
    args.lin = os.path.abspath(args.lin)
    args.runtime = args.runtime and os.path.abspath(args.runtime)
    args.out = os.path.abspath(args.out)
    os.makedirs(args.out, exist_ok=True)
    families = args.family or sorted(FAMILIES)
    runner = Runner(args)
    if args.over:
        return over_report(args, families, runner)
    ref = None
    if args.ref:
        ref = Runner(argparse.Namespace(lin=os.path.abspath(args.ref), runtime=None, asan=False, out=args.out))

    def probe(case, keep, tag, with_runner=None):
        """Drop the probes the checker refuses, then run what it accepts."""
        with_runner = with_runner or runner
        keep = list(keep)
        while True:
            text, expect, unsound = case["build"](keep)
            refused, log = with_runner.refused(text, tag)
            if not refused:
                break
            lines = text.split("\n")
            dropped = {m.group(1) for n in refused if n <= len(lines) for m in [re.search(r"//@(\w+)$", lines[n - 1])] if m}
            if not dropped:
                return "rejected", log[:1500], text, keep
            keep = [k for k in keep if k not in dropped]
        if unsound:
            return "unsound", "the checker accepts\n" + "\n".join(unsound), text, keep
        kind, detail = with_runner.check(text, expect, tag, faults_ok=True)
        return kind, detail, text, keep

    def one(index):
        family = families[index % len(families)]
        case = make_case(args, family, index)
        keep = list(range(len(case.get("ops", []))))
        if "probe" in case:
            if "known" in case and any(issue in KNOWN_OPEN for issue in case["known"](case["probe"])):
                text = case["build"](case["probe"])[0]
                broken = runner.compiles(text, str(index), None)
                if broken:
                    return index, family, "build-crash", broken, text
                return index, family, "skip-known-" + "-".join(case["known"](case["probe"])), "", ""
            kind, detail, text = probe(case, case["probe"], str(index))[:3]
            if ref and kind not in ("ok", "rejected"):
                if probe(case, case["probe"], "ref-%d" % index, ref)[0] == "ok":
                    kind += "+ref-ok"
            return index, family, kind, detail, text
        if case.get("differential"):
            if not ref:
                return index, family, "skip-needs-ref", "", ""
            expected = outcome(ref, case["code"], "expect-%d" % index, case.get("files"))
            if expected[0] != "ran":
                return index, family, "skip-ref-" + expected[0], "", ""
            files = case.get("files")
            kind, detail = runner.check(case["code"], [(expected[1], False)], str(index), files=files)
            if kind == "rejected":
                kind = "refused+ref-runs"
            text = "".join("//// %s\n%s" % item for item in sorted(files.items())) if files else case["code"]
            return index, family, kind, detail, text
        try:
            text, expect = render(case, keep)
        except (KeyError, IndexError):
            return index, family, "skip", "", ""
        as_json = case.get("json", False)
        if "known" in case and any(issue in KNOWN_OPEN for issue in case["known"](keep)):
            # Not run, but it must still build.
            files = dict(case["files"], **{"a.lin": text}) if "build" in case else case.get("files")
            broken = runner.compiles(text, str(index), files)
            if broken:
                return index, family, "build-crash", broken, text
            return index, family, "skip-known-" + "-".join(case["known"](keep)), "", ""
        files = dict(case["files"], **{"a.lin": text}) if "build" in case else case.get("files")
        faults_ok = case.get("faults_ok", False)
        if not args.no_chains and not files:
            probed = add_probes(runner, text, "chains-%d" % index)
            text = probed or text
        kind, detail = runner.check(text, expect, str(index), as_json, files, faults_ok)
        if ref and kind not in ("ok", "rejected") and ref.check(text, expect, "ref-%d" % index, as_json, files, faults_ok)[0] == "ok":
            kind += "+ref-ok"
        if files and len(files) > 1:
            text = "".join("//// %s\n%s" % item for item in sorted(files.items()))
        return index, family, kind, detail, text

    counts, failures = {}, []
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        for index, family, kind, detail, text in pool.map(one, range(args.start, args.start + args.count)):
            key = "%s:%s" % (family, kind)
            counts[key] = counts.get(key, 0) + 1
            if kind == "rejected":
                with open(os.path.join(args.out, "rejected-%s-%d.txt" % (family, index % 24)), "w") as f:
                    f.write(text + "\n" + detail)
            elif kind != "ok" and not kind.startswith("skip"):
                with open(os.path.join(args.out, "%d.lin" % index), "w") as f:
                    f.write(text)
                with open(os.path.join(args.out, "%d.txt" % index), "w") as f:
                    f.write("%s %s\n%s" % (family, kind, detail))
                print("FAIL %d %s" % (index, key), flush=True)
                failures.append((index, family, kind))

    def shrink(failure):
        index, family, kind = failure
        case = make_case(args, family, index)
        if "probe" in case:
            return shrink_probes(index, case, kind.split("+")[0])
        if "spec" in case:
            return shrink_spec(index, case, kind.split("+")[0])
        if "code" in case:
            return
        keep = list(range(len(case["ops"])))
        position = len(keep) - 1
        while position >= 0:
            candidate = keep[:position] + keep[position + 1:]
            try:
                text, expect = render(case, candidate)
                files = dict(case["files"], **{"a.lin": text}) if "build" in case else None
                if runner.check(text, expect, "shrink-%d" % index, files=files,
                                faults_ok=case.get("faults_ok", False))[0] == kind:
                    keep = candidate
            except (KeyError, IndexError):
                pass
            position -= 1
        text, expect = render(case, keep)
        directory = os.path.join(args.out, "%d.small" % index)
        os.makedirs(directory, exist_ok=True)
        for name, content in dict(case.get("files", {}), **{"a.lin": text}).items():
            with open(os.path.join(directory, name), "w") as f:
                f.write(content)
        with open(os.path.join(directory, "expected"), "w") as f:
            f.write("\n".join(expect[0][0]) + "\n")

    def shrink_probes(index, case, kind):
        keep = probe(case, case["probe"], "shrink-%d" % index)[3]
        for k in list(keep):
            candidate = [x for x in keep if x != k]
            if probe(case, candidate, "shrink-%d" % index)[0] == kind:
                keep = candidate
        found = probe(case, keep, "shrink-%d" % index)
        directory = os.path.join(args.out, "%d.small" % index)
        os.makedirs(directory, exist_ok=True)
        with open(os.path.join(directory, "a.lin"), "w") as f:
            f.write(found[2])
        with open(os.path.join(directory, "found"), "w") as f:
            f.write(case["form"] + "\n" + found[1])

    def shrink_spec(index, case, kind):
        smaller = True
        while smaller:
            smaller = False
            for spec in smaller_specs(case["spec"]):
                try:
                    candidate = effects_render(spec)
                except Invalid:
                    continue
                if runner.check(candidate["code"], candidate["expect"], "shrink-%d" % index,
                                files=candidate["files"])[0] == kind:
                    case, smaller = candidate, True
                    break
        # A directory per failure keeps the module names its imports use.
        directory = os.path.join(args.out, "%d.small" % index)
        os.makedirs(directory, exist_ok=True)
        for name, content in case["files"].items():
            with open(os.path.join(directory, name), "w") as f:
                f.write(content)
        with open(os.path.join(directory, "expected"), "w") as f:
            f.write("\n".join(case["expect"][0][0]) + "\n")

    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        list(pool.map(shrink, failures[:args.shrink]))
    print(" ".join("%s=%d" % item for item in sorted(counts.items())))
    for issue, meaning in sorted(KNOWN_OPEN.items()):
        reached = sum(n for key, n in counts.items() if "skip-known" in key and issue in key)
        if reached:
            print("skipped %d reaching %s: %s" % (reached, issue, meaning))
    return 1 if any(not (k.endswith((":ok", ":rejected")) or ":skip" in k) for k in counts) else 0


if __name__ == "__main__":
    sys.exit(main())
