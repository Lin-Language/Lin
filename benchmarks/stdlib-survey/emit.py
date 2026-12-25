import os, re, sys
from gen import *
S = os.path.dirname(os.path.abspath(__file__))
P = os.path.abspath(sys.argv[1]) + '/prog'
os.makedirs(P, exist_ok=True)

def names(mod):
    W = S + '/../../stdlib/'
    return list(dict.fromkeys(re.findall(r'^export val (\w+)', open(W + mod + '.lin').read(), re.M)))

def imports(*specs):
    out = []
    for s in specs:
        mod, *ns = s.split(' ')
        out.append('import { ' + ', '.join(ns or [n for n in names(mod) if not n.startswith('_')]) + ' } from "std/' + mod + '"')
    return out

def lin_body(body):
    ls = body.split('\n')
    if len(ls) == 1 and not ls[0].startswith('return '):
        ls = ['return ' + ls[0]]
    return ['    ' + l for l in ls]

def go_body(body):
    ls = body.split('\n')
    if len(ls) == 1 and not ls[0].startswith('return '):
        ls = ['return ' + ls[0]]
    return ['\t\t' + l for l in ls]

DRIVER = '''val wide = (x: Int32): Int64 => x
val wanted = getEnv("SURV_ONLY")
var index = 0
val run = (name: String, n: Int32, op: () => Int32): Null =>
  index = index + 1
  if wanted != null then
    if wanted != "${index}" then return null
  if getEnv("SURV_CHECK") != null then
    print("${index} ${name} ${n} = ${op()}")
    return null
  var reps = 0
  var batch = 1
  var sink = 0
  var ms: Int64 = 0
  val timer = startTimer()
  val more = (): Boolean =>
    var i = 0
    val one = (): Boolean =>
      sink = sink + op()
      i = i + 1
      return i < batch
    while(one)
    reps = reps + batch
    ms = elapsed(timer)
    if ms < 4 then batch = batch * 2
    return ms < 40
  while(more)
  print("${index} ${name} ${n} ${ms} ${reps} ${sink % 2}")
'''

GODRIVER = '''var only = os.Getenv("SURV_ONLY")
var index = 0

func run(name string, n int, op func() int) {
	index++
	if only != "" && only != strconv.Itoa(index) {
		return
	}
	if os.Getenv("SURV_CHECK") != "" {
		fmt.Println(index, name, n, "=", op())
		return
	}
	reps, batch, sink := 0, 1, 0
	start := time.Now()
	var ms int64
	for {
		for range batch {
			sink += op()
		}
		reps += batch
		ms = time.Since(start).Milliseconds()
		if ms < 4 {
			batch *= 2
		}
		if ms >= 40 {
			break
		}
	}
	fmt.Println(index, name, n, ms, reps, sink&1)
}
func b2i(b bool) int {
	if b {
		return 1
	}
	return 0
}
'''

SIZES = [int(x) for x in os.environ.get('SURV_SIZES', '10,100000').split(',')]

def program(group, imps, top, setup, keep, cases, gotop, gosetup, goimports):
    base = ['import { print } from "std/io"', 'import { startTimer, elapsed } from "std/time"' if group != 'time' else '', 'import { getEnv } from "std/env"']
    hands = []
    for flavour in ('lin', 'hand'):
        lin = base + imps + [''] + top + ['', DRIVER, 'val bench = (n: Int32): Null =>']
        lin += ['  ' + l for l in setup]
        count = 0
        for i, (name, l, g, h) in enumerate(cases):
            body = l if flavour == 'lin' else h
            if body is None:
                continue
            count += 1
            lin += [f'  val op{i} = (): Int32 =>'] + lin_body(body) + [f'  run("{name}", n, op{i})']
        lin += ['  print("kept ${' + keep + '}")', ''] + [f'bench({n})' for n in SIZES]
        if count:
            open(f'{P}/{group}.{flavour}.lin', 'w').write('\n'.join(lin) + '\n')
    go = ['package main', 'import (', *[f'\t"{m}"' for m in goimports], ')', GODRIVER, *gotop, 'func bench(n int) {']
    go += ['\t' + l for l in gosetup[0]]
    for i, (name, l, g, h) in enumerate(cases):
        go += [f'\trun("{name}", n, func() int {{'] + go_body(g) + ['\t})']
    go += ['\tfmt.Println("kept", ' + gosetup[1] + ')', '}', 'func main() {'] + [f'\tbench({n})' for n in SIZES] + ['}']
    os.makedirs(f'{P}/go/{group}', exist_ok=True)
    open(f'{P}/go/{group}/main.go', 'w').write('\n'.join(go) + '\n')

def goimp(*extra):
    return ['fmt', 'os', 'strconv', 'time', *extra]

for t, d in T.items():
    L, G = d['lin'], d['go']
    rec = ['type R = { "id": Int32, "name": String }'] if t == 'rec' else []
    gorec = ['type R struct {\n\tid int32\n\tname string\n}'] if t == 'rec' else []
    top = rec + [f'val key = (x: {L}): Int32 => {d["key"]}', f'val cmpT = (x: {L}, y: {L}): Int32 => {d["cmp"]}', f'val absent: {L} = {d["absent"]}',
                 'val names = ["k0", "k1", "k2", "k3", "k4", "k5", "k6", "k7", "k8", "k9"]']
    gotop = gorec + [f'type T = {G}', f'type pair struct{{ a, b {G} }}', f'func key(x {G}) int32 {{ return {d["gkey"]} }}', f'func cmpT(x, y {G}) int {{ return {d["gcmp"]} }}',
                     f'var absent {G} = {d["gabsent"]}', 'var names = []string{"k0", "k1", "k2", "k3", "k4", "k5", "k6", "k7", "k8", "k9"}']
    setup = [f'val xs: {L}[] = {d["mk"]}', 'val ys = xs.slice(0, n)', 'val sorted = xs.sort((x, y) => cmpT(x, y))', 'val probe = sorted[n / 2]',
             f'val opt: ({L} | Null)[] = xs.map(x => if key(x) % 3 == 0 then null else x)', 'val nested = xs.map(x => [x, x])']
    if t == 'int':
        setup += ['val floats = xs.map(x => x.toFloat64())', 'val longs = xs.map(x => wide(x))']
    gosetup = [f'xs := make([]{G}, n)', f'for i := range xs {{ xs[i] = {d["gmk"]} }}', 'ys := slices.Clone(xs)', 'sorted := slices.Clone(xs)', 'slices.SortStableFunc(sorted, cmpT)', 'probe := sorted[n/2]',
               f'opt := make([]*{G}, n)', 'for i := range xs { if key(xs[i])%3 != 0 { opt[i] = &xs[i] } }', f'nested := make([][]{G}, n)', f'for i, x := range xs {{ nested[i] = []{G}{{x, x}} }}',
               '_, _, _, _, _ = ys, probe, opt, nested, sorted']
    if t == 'int':
        gosetup += ['floats := make([]float64, n)', 'longs := make([]int64, n)', 'for i, x := range xs { floats[i] = float64(x); longs[i] = int64(x) }', '_, _ = floats, longs']
    arr = imports('array', 'iter for range while map', 'object keys') + (imports('number toFloat64 toInt32') if t == 'int' else []) + (imports('string lengthBytes byteAt') if t == 'str' else [])
    program(f'array-{t}', arr, top, setup, 'xs.length() + ys.length() + sorted.length() + opt.length() + nested.length()', array_cases(t), gotop,
            (gosetup, 'len(xs)+len(ys)+len(sorted)+len(opt)+len(nested)'), goimp('slices', 'cmp', 'sort', *(['strings'] if t == 'str' else [])))
    it = imports('iter', 'array length push slice', 'object error') + (imports('string lengthBytes byteAt') if t == 'str' else [])
    isetup = [setup[0], 'val nested = xs.map(x => [x, x])']
    igosetup = [gosetup[0], gosetup[1], f'nested := make([][]{G}, n)', f'for i, x := range xs {{ nested[i] = []{G}{{x, x}} }}', '_ = nested']
    program(f'iter-{t}', it, top[:-1], isetup, 'xs.length() + nested.length()', iter_cases(t), gotop, (igosetup, 'len(xs)+len(nested)'), goimp('slices', 'strings' if t == 'str' else 'cmp'))
    value = {'int': 'i', 'str': '"v${i}"', 'rec': '{ "id": i, "name": "s${i}" }'}[t]
    gvalue = {'int': 'int32(i)', 'str': '"v" + strconv.Itoa(i)', 'rec': 'R{int32(i), "s" + strconv.Itoa(i)}'}[t]
    osetup = [f'var m: {{ String: {L} }} = {{}}', 'val add = (i: Int32): Null =>', f'  m["k${{i}}"] = {value}', 'range(0, n).for(add)', f'var small: {{ String: {L} }} = {{}}', 'val addSmall = (i: Int32): Null =>', f'  small["k${{i * 2}}"] = {value}', 'range(0, 5).for(addSmall)',
              'val ks = m.keys()', 'val half = ks.slice(0, n / 2)', 'val pairs = m.entries()', f'val fallback: {L} = absent']
    ogo = ['ks := make([]string, n)', f'm := map[string]{G}{{}}', f'for i := range n {{ ks[i] = "k" + strconv.Itoa(i); m[ks[i]] = {gvalue} }}', f'small := map[string]{G}{{}}', f'for i := range 5 {{ small["k"+strconv.Itoa(i*2)] = {gvalue} }}',
           'half := ks[:n/2]', 'pairs := []kv{}', 'for k, v := range m { pairs = append(pairs, kv{k, v}) }', 'fallback := absent', '_, _, _, _ = small, half, pairs, fallback']
    program(f'object-{t}', imports('object', 'iter for range while', 'array length push slice') + (imports('string lengthBytes byteAt') if t == 'str' else []), top[:-1], osetup,
            'ks.length() + half.length() + pairs.length() + small.keys().length()', object_cases(t), gotop + [f'type kv struct {{\n\tk string\n\tv {G}\n}}'],
            (ogo, 'len(ks)+len(half)+len(pairs)+len(small)'), goimp('maps', 'slices', 'strings' if t == 'str' else 'cmp'))

LOOP = ['val ints = range(0, n).map(i => i)', 'val floats = ints.map(i => i.toFloat64() * 0.5)']
GLOOP = ['ints := make([]int32, n)', 'floats := make([]float64, n)', 'for i := range ints { ints[i] = int32(i); floats[i] = float64(i) * 0.5 }']

program('string', imports('string', 'iter for range map while', 'array length push', 'number toUInt8 toFloat64'), [],
  LOOP + ['val letter = (i: Int32): String => if i % 8 == 7 then "," else fromCharCode(97 + i % 26)', 'val s = range(0, n).map(letter).join("")', 's.lengthBytes()', 'val s2 = s.substringBytes(0, n / 2)',
   'val padded = "   ${s}   "', 'val blank = " ".repeat(n)', 'val parts = s.split(",")', 'val text = s.replaceAll(",", "\\n")', 'val codes = range(0, n).map(i => 97 + i % 26)',
   'val rows = range(0, n / 10 + 1).map(i => "  abcdefg")', 'val indented = rows.join("\\n")', 'val margined = rows.map(r => "  |abcdefg").join("\\n")', 'val bytes = range(0, n).map(i => toUInt8(wide(97 + i % 26)))'],
  's.lengthBytes() + s2.lengthBytes() + padded.lengthBytes() + blank.lengthBytes() + parts.length() + text.lengthBytes() + codes.length() + indented.lengthBytes() + margined.lengthBytes() + bytes.length() + floats.length()',
  STRING_CASES, [],
  (GLOOP + ['sb := []byte{}', 'for i := range n { if i%8 == 7 { sb = append(sb, \',\') } else { sb = append(sb, byte(97+i%26)) } }', 's := string(sb)', 's2 := s[:n/2]', 'padded := "   " + s + "   "', 'blank := strings.Repeat(" ", n)',
    'parts := strings.Split(s, ",")', 'text := strings.ReplaceAll(s, ",", "\\n")', 'codes := make([]int32, n)', 'for i := range codes { codes[i] = int32(97 + i%26) }', 'rows := []string{}', 'for range n/10 + 1 { rows = append(rows, "  abcdefg") }',
    'indented := strings.Join(rows, "\\n")', 'margined := strings.ReplaceAll(indented, "  ", "  |")', 'bytes := []byte(s)'],
   'len(s)+len(s2)+len(padded)+len(blank)+len(parts)+len(text)+len(codes)+len(indented)+len(margined)+len(bytes)+len(floats)+len(ints)'), goimp('strings', 'unicode/utf8'))

program('number', imports('number', 'iter for range map while', 'array length', 'string lengthBytes toString'), [],
  LOOP + ['val nums = ints.map(i => toString(i))', 'val fnums = ints.map(i => "${i}.5")'], 'ints.length() + floats.length() + nums.length() + fnums.length()', NUMBER_CASES,
  ['func atoi(s string) int { v, _ := strconv.Atoi(s); return v }', 'func atof(s string) float64 { v, _ := strconv.ParseFloat(s, 64); return v }'],
  (GLOOP + ['nums, fnums := make([]string, n), make([]string, n)', 'for i := range n { nums[i] = strconv.Itoa(i); fnums[i] = nums[i] + ".5" }'], 'len(ints)+len(floats)+len(nums)+len(fnums)'), goimp())

program('math', imports('math', 'iter for range map while', 'array length', 'number toInt32 toFloat64', 'string lengthBytes'), [], LOOP, 'ints.length() + floats.length()', MATH_CASES, [], (GLOOP, 'len(ints)+len(floats)'), goimp('math', 'math/rand/v2'))

program('time', imports('time', 'iter for range map while', 'array length', 'number', 'string lengthBytes'), [],
  ['val ints = range(0, n).map(i => i)', 'val stamps = ints.map(i => 1700000000000 + wide(i) * 1000)', 'val isos = stamps.map(x => toIso(x))', 'val plains = stamps.map(x => format(x, "%Y-%m-%d %H:%M:%S"))'],
  'ints.length() + stamps.length() + isos.length() + plains.length()', TIME_CASES,
  ['func parses(l, s string) bool { _, e := time.Parse(l, s); return e == nil }'],
  (GLOOP[:1] + ['stamps, isos, plains := make([]int64, n), make([]string, n), make([]string, n)', 'for i := range n { ints[i] = int32(i); stamps[i] = 1700000000000 + int64(i)*1000; u := time.UnixMilli(stamps[i]).UTC(); isos[i] = u.Format("2006-01-02T15:04:05.000Z07:00"); plains[i] = u.Format("2006-01-02 15:04:05") }'], 'len(ints)+len(stamps)+len(isos)+len(plains)'), goimp())

dnames = [n for n in names('datetime')]
program('datetime', imports('datetime ' + ' '.join(dnames), 'iter for range map while', 'array length', 'number toInt32', 'string lengthBytes'), [],
  ['val ints = range(0, n).map(i => i)', 'val stamps = ints.map(i => 1700000000000 + wide(i) * 3600000)', 'val dates = ints.map(i => fromEpochDay(19000 + wide(i) % 2000))', 'val dts = stamps.map(x => fromTimestamp(x))',
   'val datestrs = dates.map(d => toIsoDate(d))', 'val dtstrs = dts.map(d => toIso(d))', 'val isos = dtstrs.map(s => "${s}+01:00")'],
  'ints.length() + stamps.length() + dates.length() + dts.length() + datestrs.length() + dtstrs.length() + isos.length()', DATETIME_CASES,
  ['func parses(l, s string) bool { _, e := time.Parse(l, s); return e == nil }', 'var z1 = time.FixedZone("a", 3600)', 'var z2 = time.FixedZone("b", 7200)'],
  (GLOOP[:1] + ['stamps, dates, dts := make([]int64, n), make([]time.Time, n), make([]time.Time, n)', 'datestrs, dtstrs, isos := make([]string, n), make([]string, n), make([]string, n)',
    'for i := range n { ints[i] = int32(i); stamps[i] = 1700000000000 + int64(i)*3600000; dates[i] = time.Unix(int64(19000+i%2000)*86400, 0).UTC(); dts[i] = time.UnixMilli(stamps[i]).UTC(); datestrs[i] = dates[i].Format("2006-01-02"); dtstrs[i] = dts[i].Format("2006-01-02T15:04:05"); isos[i] = dtstrs[i] + "+01:00" }'],
   'len(ints)+len(stamps)+len(dates)+len(dts)+len(datestrs)+len(dtstrs)+len(isos)'), goimp())

program('template', imports('template', 'iter for range map while', 'array length', 'string lengthBytes'), [],
  ['val ints = range(0, n).map(i => i)', 'val tpl = "Hello {{ name }}, you have {{ count }} messages about {{ topic }}."', 'val data = { "name": "Ada", "count": n, "topic": "engines" }', 'val loopTpl = "{% for x in xs %}{{ x }},{% endfor %}"', 'val loopData = { "xs": ints }'],
  'ints.length()', TEMPLATE_CASES, [],
  (GLOOP[:1] + ['for i := range ints { ints[i] = int32(i) }', 'data := map[string]any{"name": "Ada", "count": n, "topic": "engines"}', 'loopData := map[string]any{"xs": ints}',
    'gtpl := template.Must(template.New("a").Parse("Hello {{.name}}, you have {{.count}} messages about {{.topic}}."))', 'gloop := template.Must(template.New("b").Parse("{{range .xs}}{{.}},{{end}}"))'], 'len(ints)'), goimp('bytes', 'text/template'))
import more
more.register(program, imports, goimp)
print(len(os.listdir(P)))
