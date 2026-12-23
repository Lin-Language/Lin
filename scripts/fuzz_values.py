#!/usr/bin/env python3
"""Fuzzer for shared records, unions and AnyVal, with a Python model of each program as the oracle.

A program is a list of operations. Each operation gives its Lin source and performs the same thing on
Python objects, which share by reference as Lin records, lists and maps do. Three families:

  share   values held while lists, maps, tuples and fields that reach them are written
  union   containers inside unions of recursive types, narrowed then written; `is` and `has`
  anyval  right and wrong shapes given to generics, conversions, orderings and library functions;
          the answer must be right, or a fault that names AnyVal
  shape   recursive unions whose members differ in size, printed, compared, decoded, walked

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


# ---------------------------------------------------------------- running

FAMILIES = {"share": share_case, "union": union_case, "anyval": any_case, "shape": shape_case}


def render(case, keep):
    """The program and its accepted outcomes, using the operations in `keep`."""
    if "code" in case:
        return case["code"], case["expect"]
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


class Runner:
    def __init__(self, args):
        self.args = args
        self.env = dict(os.environ)
        self.env.pop("LIN_RUNTIME_LIB", None)
        if args.asan:
            self.env["LIN_SANITIZE"] = "address"
        elif args.runtime:
            self.env["LIN_RUNTIME_LIB"] = args.runtime

    def check(self, text, expect, tag, as_json=False):
        work = os.path.join(self.args.out, "work", tag)
        os.makedirs(work, exist_ok=True)
        try:
            src, out = os.path.join(work, "a.lin"), os.path.join(work, "a.bin")
            with open(src, "w") as f:
                f.write(text)
            for name, extra in [("opt", {})] + ([] if self.args.asan else [("noopt", {"LIN_NO_OPT": "1"})]):
                try:
                    build = subprocess.run([self.args.lin, "build", src, "-o", out], env=dict(self.env, **extra),
                                           capture_output=True, text=True, errors="replace", timeout=180, cwd=work)
                except subprocess.TimeoutExpired:
                    return "build-timeout", ""
                if build.returncode != 0:
                    log = build.stdout + build.stderr
                    if build.returncode < 0 or "panicked" in log or "LLVM" in log:
                        return "build-crash", log[-800:]
                    return "rejected", log[:800]
                try:
                    run = subprocess.run([out], env=dict(self.env, ASAN_OPTIONS="detect_leaks=1"), capture_output=True,
                                         text=True, errors="replace", timeout=20)
                except subprocess.TimeoutExpired:
                    return "run-timeout", ""
                os.remove(out)
                got = run.stdout.split("\n")[:-1]
                if as_json:
                    got = [canonical(line) for line in got]
                detail = "%s: exit %d\n%s\n--- stderr\n%s\n--- expected\n%s" % (
                    name, run.returncode, run.stdout[-1500:], run.stderr[-800:],
                    "\n--- or\n".join("\n".join(lines) + ("\n<fault>" if fault else "") for lines, fault in expect))
                if "AddressSanitizer" in run.stderr or "LeakSanitizer" in run.stderr:
                    return "asan", run.stderr[:2000]
                if run.returncode < 0:
                    return "signal", detail
                if not any(got == lines and (run.returncode != 0) == fault for lines, fault in expect):
                    return ("fault" if run.returncode else "wrong"), detail
                if run.returncode and "AnyVal" not in run.stderr:
                    return "fault-without-anyval", detail
            return "ok", ""
        finally:
            shutil.rmtree(work, ignore_errors=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--lin", required=True, help="compiler under test")
    parser.add_argument("--runtime", help="its liblin_runtime.a")
    parser.add_argument("--ref", help="a released compiler; failures it does not share are marked ref-ok")
    parser.add_argument("--family", choices=sorted(FAMILIES), action="append", help="default: all")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--start", type=int, default=0, help="index of the first program")
    parser.add_argument("--count", type=int, default=100)
    parser.add_argument("--jobs", type=int, default=8)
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
    ref = None
    if args.ref:
        ref = Runner(argparse.Namespace(lin=os.path.abspath(args.ref), runtime=None, asan=False, out=args.out))

    def one(index):
        family = families[index % len(families)]
        case = FAMILIES[family](random.Random("%d:%s:%d" % (args.seed, family, index)))
        keep = list(range(len(case.get("ops", []))))
        try:
            text, expect = render(case, keep)
        except (KeyError, IndexError):
            return index, family, "skip", "", ""
        as_json = case.get("json", False)
        kind, detail = runner.check(text, expect, str(index), as_json)
        if ref and kind not in ("ok", "rejected") and ref.check(text, expect, "ref-%d" % index, as_json)[0] == "ok":
            kind += "+ref-ok"
        return index, family, kind, detail, text

    counts, failures = {}, []
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        for index, family, kind, detail, text in pool.map(one, range(args.start, args.start + args.count)):
            key = "%s:%s" % (family, kind)
            counts[key] = counts.get(key, 0) + 1
            if kind == "rejected":
                with open(os.path.join(args.out, "rejected-%s-%d.txt" % (family, index % 24)), "w") as f:
                    f.write(text + "\n" + detail)
            elif kind not in ("ok", "skip"):
                with open(os.path.join(args.out, "%d.lin" % index), "w") as f:
                    f.write(text)
                with open(os.path.join(args.out, "%d.txt" % index), "w") as f:
                    f.write("%s %s\n%s" % (family, kind, detail))
                print("FAIL %d %s" % (index, key), flush=True)
                failures.append((index, family, kind))

    def shrink(failure):
        index, family, kind = failure
        case = FAMILIES[family](random.Random("%d:%s:%d" % (args.seed, family, index)))
        if "code" in case:
            return
        keep = list(range(len(case["ops"])))
        position = len(keep) - 1
        while position >= 0:
            candidate = keep[:position] + keep[position + 1:]
            try:
                text, expect = render(case, candidate)
                if runner.check(text, expect, "shrink-%d" % index)[0] == kind:
                    keep = candidate
            except (KeyError, IndexError):
                pass
            position -= 1
        with open(os.path.join(args.out, "%d.small.lin" % index), "w") as f:
            f.write(render(case, keep)[0])

    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        list(pool.map(shrink, failures[:args.shrink]))
    print(" ".join("%s=%d" % item for item in sorted(counts.items())))
    return 1 if any(not k.endswith((":ok", ":rejected", ":skip")) for k in counts) else 0


if __name__ == "__main__":
    sys.exit(main())
