#!/usr/bin/env python3
"""Every route found for writing to a variant of a union, built by two compilers and compared.

A change to how a union is represented must give the same result as before on all of them.

usage: union-write-routes.py BASE_LIN BASE_RUNTIME NEW_LIN NEW_RUNTIME WORKDIR
"""
import concurrent.futures as cf
import os
import re
import subprocess
import sys

# (name, top-level definitions, body run where g is narrowed to R)
F = [
 ('direct', '', 'g["u"] = NEW'),
 ('val_alias', '', 'val e = g\ne["u"] = NEW'),
 ('val_R', '', 'val e: R = g\ne["u"] = NEW'),
 ('var_R', '', 'var e: R = g\ne["u"] = NEW'),
 ('list_R', '', 'val m: R[] = [g]\nval d = m[0]\nd["u"] = NEW'),
 ('list_R_direct', '', 'val m: R[] = [g]\nm[0]["u"] = NEW'),
 ('list_R_push', '', 'val m: R[] = []\nm.push(g)\nm[0]["u"] = NEW'),
 ('list_R_index_set', '', 'val m: R[] = [{ "type": "r", "u": OLD, "next": null }]\nm[0] = g\nm[0]["u"] = NEW'),
 ('list_T', '', 'val m: T[] = [g]\nval d = m[0]\nif d is R then d["u"] = NEW'),
 ('map_R', '', 'val m: { String: R } = { "k": g }\nval d = m["k"]\nif d != null then\n  d["u"] = NEW'),
 ('map_R_set', '', 'val m: { String: R } = {}\nm["k"] = g\nval d = m["k"]\nif d != null then\n  d["u"] = NEW'),
 ('field_R', 'type Box = { "r": R }', 'val b: Box = { "r": g }\nb["r"]["u"] = NEW'),
 ('field_R_set', 'type Box = { "r": R }', 'val b: Box = { "r": { "type": "r", "u": OLD, "next": null } }\nb["r"] = g\nb["r"]["u"] = NEW'),
 ('field_anon', '', 'val b = { "r": g }\nb["r"]["u"] = NEW'),
 ('tuple', '', 'val t: [R, Int32] = [g, 1]\nt[0]["u"] = NEW'),
 ('destructure_obj', '', 'val { r } = { "r": g }\nr["u"] = NEW'),
 ('destructure_arr', '', 'val l: R[] = [g]\nif l is [a] then a["u"] = NEW'),
 ('destructure_tuple', '', 'val [a, n] = [g, 1]\na["u"] = NEW'),
 ('spread_list', '', 'val l: R[] = [g]\nval m = [...l]\nm[0]["u"] = NEW'),
 ('fn_R', 'val set = (r: R): Null => r["u"] = NEW', 'set(g)'),
 ('fn_T', 'val set = (t: T): Null =>\n  if t is R then t["u"] = NEW', 'set(g)'),
 ('fn_inline', 'val set = (r: { "type": "r", "u": 1 | 2, "next": T | Null }): Null => r["u"] = NEW', 'set(g)'),
 ('fn_dot', 'val set = (r: R): Null => r["u"] = NEW', 'g.set()'),
 ('fn_chain', 'val set = (r: R): Null => r["u"] = NEW\nval outer = (r: R): Null => set(r)', 'outer(g)'),
 ('fn_default', 'val set = (n: Int32, r: R = { "type": "r", "u": OLD, "next": null }): Null => r["u"] = NEW', 'set(1, g)'),
 ('fn_return', 'val same = (r: R): R => r', 'val e = same(g)\ne["u"] = NEW'),
 ('fn_return_direct', 'val same = (r: R): R => r', 'same(g)["u"] = NEW'),
 ('fn_value', 'val set = (r: R): Null => r["u"] = NEW', 'val f = set\nf(g)'),
 ('fn_as_T', 'val set = (r: R): Null => r["u"] = NEW\nval call = (f: (R) => Null, r: R): Null => f(r)', 'call(set, g)'),
 ('generic_id', 'val id = <A>(a: A): A => a', 'val e = id(g)\ne["u"] = NEW'),
 ('generic_at_R', 'val first = <A>(a: A[]): A => a[0]', 'val l: R[] = [g]\nfirst(l)["u"] = NEW'),
 ('generic_apply', 'val apply = <A>(a: A, f: (A) => Null): Null => f(a)', 'apply(g, x =>\n  x["u"] = NEW\n  return null\n)'),
 ('generic_explicit_R', 'val apply = <A>(a: A, f: (A) => Null): Null => f(a)\nval set = (r: R): Null => r["u"] = NEW', 'apply(g, set)'),
 ('for_lambda', '', '[g].for(x =>\n  x["u"] = NEW\n  return null\n)'),
 ('for_annotated', '', '[g].for((x: R) =>\n  x["u"] = NEW\n  return null\n)'),
 ('for_list_R', '', 'val l: R[] = [g]\nl.for(x =>\n  x["u"] = NEW\n  return null\n)'),
 ('for_named', 'val set = (r: R): Null => r["u"] = NEW', '[g].for(set)'),
 ('map_cb', '', 'val _ = [g].map(x =>\n  x["u"] = NEW\n  return 1\n)'),
 ('map_identity', '', 'val m = [g].map(x => x)\nm[0]["u"] = NEW'),
 ('filter', '', 'val m = [g].filter(x => true)\nm[0]["u"] = NEW'),
 ('find', '', 'val l: R[] = [g]\nval e = l.find(x => true)\nif e != null then e["u"] = NEW'),
 ('reduce', '', 'val _ = [g].reduce(0, (acc, x) =>\n  x["u"] = NEW\n  return acc\n)'),
 ('user_callback', 'val each = (r: R, f: (R) => Null): Null => f(r)', 'each(g, x =>\n  x["u"] = NEW\n  return null\n)'),
 ('closure_later', '', 'val e: R = g\nval f = (): Null => e["u"] = NEW\nf()'),
 ('closure_over_g', '', 'val f = (): Null => g["u"] = NEW\nf()'),
 ('closure_over_list', '', 'val l: R[] = [g]\nval f = (): Null => l[0]["u"] = NEW\nf()'),
 ('anyval', '', 'val a: AnyVal = g\na["u"] = NEW'),
 ('union_other', '', 'val o: R | String = g\nif o is R then o["u"] = NEW'),
 ('union_list', '', 'val l: (R | String)[] = [g]\nval d = l[0]\nif d is R then d["u"] = NEW'),
 ('nullable_R', '', 'val o: R | Null = g\nif o != null then o["u"] = NEW'),
 ('if_join', '', 'val e = if true then g else { "type": "r", "u": OLD, "next": null }\ne["u"] = NEW'),
 ('match_bind', '', 'match g\n  is R =>\n    val e = g\n    e["u"] = NEW\n  else => null'),
 ('keys_read_only', 'val get = (r: R): Int32 => r["u"]', 'print(get(g))'),
 ('list_read_only', '', 'val m: R[] = [g]\nprint(m[0]["u"])'),
 ('next_child', '', 'val c = g["next"]\nif c is R then c["u"] = NEW'),
 ('child_in_list', '', 'val c = g["next"]\nif c is R then\n  val m: R[] = [c]\n  m[0]["u"] = NEW'),
]
HOLD = {
 'nn': 'val h: T = LIT\nval g0 = h',
 'opt': 'val h: (T | Null)[] = [LIT]\nval g0 = h[0]',
}
def program(f, hold, field, old, new):
    name, top, body = f
    lit = '{ "type": "r", "u": OLD, "next": { "type": "r", "u": OLD, "next": null } }'
    ind = '\n'.join('  ' + l for l in body.split('\n'))
    src = f'''import {{ print }} from "std/io"
import {{ for, map, filter, reduce, find }} from "std/iter"
import {{ push }} from "std/array"
type R = {{ "type": "r", "u": FIELD, "next": T | Null }}
type L = {{ "type": "l", "n": Int32 }}
type T = L | R
{top}
{HOLD[hold].replace('LIT', lit)}
val run = (g: T | Null): Null =>
  if g is R then
{chr(10).join('  ' + l for l in ind.split(chr(10)))}
  return null
run(g0)
print(g0)
'''
    return src.replace('NEW', new).replace('OLD', old).replace('FIELD', field)

# Separate programs.
H = 'import { print } from "std/io"\nimport { push } from "std/array"\n'
C = {}
C['generic_alias'] = H + '''type L<A> = { "type": "l", "v": A }
type R<A> = { "type": "r", "v": A, "u": "x" | "y", "next": Tree<A> | Null }
type Tree<A> = L<A> | R<A>
val h: Tree<Int32> = { "type": "r", "v": 1, "u": "x", "next": null }
val g = h
if g is R then
  val e = g
  e["u"] = "y"
print(h)
'''
C['mutual'] = H + '''type A = { "type": "a", "u": "x" | "y", "b": U | Null }
type Z = { "type": "z", "n": Int32 }
type T = A | Z
type B = { "type": "b", "t": T | Null }
type E = { "type": "e" }
type U = B | E
val h: T = { "type": "a", "u": "x", "b": { "type": "b", "t": null } }
val g = h
if g is A then
  val e = g
  e["u"] = "y"
print(h)
'''
C['two_unions_share_variant'] = H + '''type R = { "type": "r", "u": "x" | "y", "next": T | Null }
type L = { "type": "l", "n": Int32 }
type M = { "type": "m", "k": "p" | "q", "next": V | Null }
type T = L | R
type V = R | M
val h: T = { "type": "r", "u": "x", "next": null }
val v: V = { "type": "r", "u": "x", "next": null }
val m: V = { "type": "m", "k": "p", "next": v }
val g = v
if g is R then
  val e = g
  e["u"] = "y"
print("${h} ${v} ${m}")
'''
C['written_in_nested_record'] = H + '''type P = { "x": "a" | "b" }
type R = { "type": "r", "p": P, "next": T | Null }
type L = { "type": "l", "n": "1" | "2" }
type T = L | R
val h: T = { "type": "r", "p": { "x": "a" }, "next": null }
val g = h
if g is R then
  val e = g
  val q = e["p"]
  q["x"] = "b"
print(h)
'''
C['anon_union_param'] = H + '''type R = { "type": "r", "u": "x" | "y", "next": T | Null }
type L = { "type": "l", "n": Int32 }
type T = L | R
val set = (t: L | R): Null =>
  if t is R then
    val e = t
    e["u"] = "y"
val h: T = { "type": "r", "u": "x", "next": null }
set(h)
print(h)
'''
C['compound'] = H + '''type R = { "type": "r", "u": "x" | "y", "c": Int32, "next": T | Null }
type L = { "type": "l", "n": Int32 }
type T = L | R
val h: T = { "type": "r", "u": "x", "c": 1, "next": null }
val g = h
if g is R then
  val e = g
  e["c"] = e["c"] + 1
print(h)
'''
C['computed_key'] = H + '''type R = { "type": "r", "u": "x" | "y", "next": T | Null }
type L = { "type": "l", "n": Int32 }
type T = L | R
val h: T = { "type": "r", "u": "x", "next": null }
val g = h
val k = "u"
if g is R then
  val a: AnyVal = g
  a[k] = "y"
print(h)
'''
C['list_child'] = H + '''type R = { "type": "r", "u": "x" | "y", "kids": T[] }
type N = { "type": "n", "next": T }
type L = { "type": "l", "n": Int32 }
type T = L | R | N
val h: T = { "type": "r", "u": "x", "kids": [] }
val g = h
if g is R then
  val e = g
  e["u"] = "y"
  e["kids"].push({ "type": "l", "n": 1 })
print(h)
'''

# Writes through a map or list view of a value that lost its static type.
VIEW_TYPES = '''type R = { "type": "r", "u": FIELD, "k": Int32[], "next": T | Null }
type S = { "type": "s", "u": FIELD }
type T = R | S
'''
VALUE = 'val h: T = { "type": "r", "u": OLD, "k": [1], "next": { "type": "s", "u": OLD } }'
# name -> expression of dynamic type holding the variant
SOURCES = {
    'anyval': ('AnyVal', 'h'),
    'union': ('R | S | String', 'h'),
    'map_or_string': ('{ String: AnyVal } | String', 'h'),
    'field': ('AnyVal', '{ "in": h }["in"]'),
    'in_list': ('AnyVal', '[h][0]'),
    'child': ('AnyVal', 'h'),
}
KEYS = {'const': '"u"', 'computed': 'key'}
# (name, top-level definitions, statements where `m: { String: AnyVal }` is the view)
HOLDS = [
    ('val', '', 'm[KEY] = NEW'),
    ('passed', 'val set = (m: { String: AnyVal }, key: String): Null => m[KEY] = NEW', 'set(m, key)'),
    ('returned', 'val same = (m: { String: AnyVal }): { String: AnyVal } => m', 'same(m)[KEY] = NEW'),
    ('in_list', '', 'val l: { String: AnyVal }[] = [m]\nl[0][KEY] = NEW'),
    ('in_record', '', 'val b = { "m": m }\nb["m"][KEY] = NEW'),
    ('closure', '', 'val f = (): Null => m[KEY] = NEW\nf()'),
    ('generic', 'val put = <V>(m: { String: V }, k: String, v: V): Null => m[k] = v', 'put(m, KEY, NEW)'),
]
NARROW = {
    'is': 'if a is { String: AnyVal } then\n  val m: { String: AnyVal } = a\nBODY',
    'match': 'match a\n  is { String: AnyVal } =>\n    val m: { String: AnyVal } = a\nBODY\n  else => null',
}
LIST_WRITES = {'push': 'l.push(2)', 'set': 'l[0] = 2'}
LIST_SOURCES = {
    'anyval_k': 'val a: AnyVal = h\nif a is { "k": AnyVal } then\n  val l = a["k"]\n  if l is AnyVal[] then\n    val x: AnyVal[] = l\n    WRITE',
    'int_view': 'val a: AnyVal = h\nif a is { "k": AnyVal } then\n  val l = a["k"]\n  if l is Int32[] then\n    val x: Int32[] = l\n    WRITE',
    'field': 'if h is R then\n  val a: AnyVal = h["k"]\n  if a is AnyVal[] then\n    val x: AnyVal[] = a\n    WRITE',
    'typed': 'if h is R then\n  val x = h["k"]\n  WRITE',
}

def indent(s, n):
    return '\n'.join(' ' * n + l for l in s.split('\n'))

def view_programs():
    imports = 'import { print } from "std/io"\nimport { push } from "std/array"\n'
    for field, old, new, t in (('"x" | "y"', '"x"', '"y"', 's'), ('Int32', '1', '2', 'i')):
        def fill(s):
            return s.replace('NEW', new).replace('OLD', old).replace('FIELD', field)
        for sn, (ty, expr) in SOURCES.items():
            if sn == 'child':
                expr = 'h["next"]'
            for kn, key in KEYS.items():
                for hn, top, stmt in HOLDS:
                    for nn, narrow in NARROW.items():
                        depth = 2 if nn == 'is' else 4
                        body = narrow.replace('BODY', indent(stmt.replace('KEY', key), depth))
                        src = (imports + VIEW_TYPES + VALUE + '\nval key = "u"\n' + top.replace('KEY', key) + '\n'
                               + f'val a: {ty} = {expr}\n' + body + '\nprint("${h}")\n')
                        if sn == 'child':
                            src = src.replace('val h: T', 'val h: R', 1)
                        yield f'view_{sn}_{kn}_{hn}_{nn}_{t}', {'': fill(src)}
        # across modules: the view is made and written in another module
        lib = ('export val set = (a: AnyVal, key: String): Null =>\n  if a is { String: AnyVal } then\n'
               '    val m: { String: AnyVal } = a\n    m[KEY] = NEW\n  return null\n')
        for kn, key in KEYS.items():
            main = imports + 'import { set } from "./LIB"\n' + VIEW_TYPES + VALUE + '\nset(h, "u")\nprint("${h}")\n'
            yield f'view_module_{kn}_{t}', {'': fill(main), 'lib': fill(lib.replace('KEY', key))}
    for sn, src in LIST_SOURCES.items():
        for wn, write in LIST_WRITES.items():
            body = src.replace('WRITE', write.replace('l', 'x', 1) if write.startswith('l') else write)
            p = imports + VIEW_TYPES + VALUE + '\n' + body + '\nprint("${h}")\n'
            yield f'list_{sn}_{wn}', {'': p.replace('OLD', '"x"').replace('FIELD', '"x" | "y"')}

def all_programs():
    for f in F:
        for h in HOLD:
            for fl, o, n in (('1 | 2', '1', '2'), ('"x" | "y"', '"x"', '"y"')):
                yield f'{f[0]}_{h}_{"i" if o == "1" else "s"}', {'': program(f, h, fl, o, n)}
    for name, src in C.items():
        yield 'case_' + name, {'': src}
    yield from view_programs()

def run(lin, runtime, work, tag, files):
    main = f'{work}/{tag}.lin'
    for part, src in files.items():
        with open(main if not part else f'{work}/{tag}_{part}.lin', 'w') as f:
            f.write(src.replace('./LIB', f'./{tag}_lib'))
    env = dict(os.environ, LIN_RUNTIME_LIB=runtime)
    r = subprocess.run([lin, 'build', main, '-o', f'{work}/{tag}.bin'], capture_output=True, text=True, env=env, timeout=300)
    text = re.sub(r'\x1b\[[0-9;]*m', '', r.stdout + r.stderr)
    if r.returncode:
        return ('refused', next((l for l in text.splitlines() if l.startswith('Error')), text[:100]))
    warned = any(l.startswith('Warning') and ('may' in l or 'would' in l or 'writes' in l) for l in text.splitlines())
    o = subprocess.run([f'{work}/{tag}.bin'], capture_output=True, text=True, timeout=30)
    os.remove(f'{work}/{tag}.bin')
    return ('warned' if warned else 'ran', (o.stdout + o.stderr).strip().replace('\n', ' / '))

def main():
    base_lin, base_rt, new_lin, new_rt, work = map(os.path.abspath, sys.argv[1:6])
    for side in ('base', 'new'):
        os.makedirs(f'{work}/{side}', exist_ok=True)

    def one(job):
        tag, files = job
        return tag, run(base_lin, base_rt, f'{work}/base', tag, files), run(new_lin, new_rt, f'{work}/new', tag, files)

    counts = {}
    with cf.ThreadPoolExecutor(8) as ex:
        for tag, base, new in ex.map(one, list(all_programs())):
            if base == new:
                kind = 'refused by both' if base[0] == 'refused' else 'same'
            else:
                kind = 'newly refused' if new[0] == 'refused' else 'DIFFERS'
                print(f'{kind}: {tag}\n  base {base[0]}: {base[1][:150]}\n  new  {new[0]}: {new[1][:150]}')
            counts[kind] = counts.get(kind, 0) + 1
    print(sum(counts.values()), counts)
    sys.exit(1 if 'DIFFERS' in counts or 'newly refused' in counts else 0)

main()
