# Cases are (name, lin, go, hand). lin/go/hand are bodies: an expression, or lines ending in `return e`.
T = {
 'int': dict(lin='Int32', go='int32', absent='-1', gabsent='int32(-1)',
   mk='range(0, n).map(i => (i * 7919) % n)', gmk='int32((i * 7919) % n)',
   key='x', gkey='x', cmp='x - y', gcmp='cmp.Compare(x, y)'),
 'str': dict(lin='String', go='string', absent='"zz"', gabsent='"zz"',
   mk='range(0, n).map(i => "s${(i * 7919) % n}")', gmk='"s" + strconv.Itoa((i*7919)%n)',
   key='x.lengthBytes() * 7 + x.byteAt(x.lengthBytes() - 1)', gkey='int32(len(x)*7) + int32(x[len(x)-1])',
   cmp='if x < y then -1 else if x > y then 1 else 0', gcmp='strings.Compare(x, y)'),
 'rec': dict(lin='R', go='R', absent='{ "id": -1, "name": "zz" }', gabsent='R{-1, "zz"}',
   mk='range(0, n).map(i => { "id": (i * 7919) % n, "name": "s${i}" })', gmk='R{int32((i * 7919) % n), "s" + strconv.Itoa(i)}',
   key='x["id"]', gkey='x.id', cmp='x["id"] - y["id"]', gcmp='cmp.Compare(x.id, y.id)'),
}

def C(name, lin, go, hand=None):
    return (name, lin, go, hand)

def block(*ls):
    return '\n'.join(ls)

def array_cases(t):
    d = T[t]; L, G = d['lin'], d['go']
    pred = 'key(x) % 2 == 0'
    hand_filter = block(f'var r: {L}[] = []', 'range(0, xs.length()).for(i =>', '  val x = xs[i]', f'  if {pred} then r.push(x) else null', ')', 'return r.length()')
    find_loop = lambda cond, res, miss: block('var i = 0', 'var found = -1', 'while(() =>', f'  if i < xs.length() && found < 0 then', f'    val x = xs[i]', f'    if {cond} then found = i else i = i + 1', '    true', '  else false', ')', f'return found')
    cs = [
     C('push', block(f'var r: {L}[] = []', 'xs.for(x => r.push(x))', 'return r.length()'), block(f'r := []{G}{{}}', 'for _, x := range xs { r = append(r, x) }', 'return len(r)')),
     C('slice', 'xs.slice(0, xs.length() / 2).length()', 'return len(slices.Clone(xs[:len(xs)/2]))'),
     C('arrayAllocateFilled', 'arrayAllocateFilled(xs.length(), xs[0]).length()', block(f'r := make([]{G}, len(xs))', 'for i := range r { r[i] = xs[0] }', 'return len(r)')),
     C('indexOf', 'xs.indexOf(absent)', 'return slices.Index(xs, absent)', find_loop('x == absent', 0, 0)),
     C('contains', 'if xs.contains(absent) then 1 else 0', 'return b2i(slices.Contains(xs, absent))'),
     C('reverse', 'xs.reverse().length()', block('r := slices.Clone(xs)', 'slices.Reverse(r)', 'return len(r)')),
     C('set', block('range(0, xs.length()).for(i => ys.set(i, xs[i]))', 'return ys.length()'), block('for i := range ys { ys[i] = xs[i] }', 'return len(ys)')),
     C('at', block('var s = 0', 'range(0, xs.length()).for(i =>', '  val v = xs.at(i)', '  if v != null then s = s + 1 else null', ')', 'return s'), block('s := 0', 'for i := range xs { if i < len(xs) { s += b2i(key(xs[i]) >= 0) } }', 'return s'),
       block('var s = 0', 'range(0, xs.length()).for(i =>', '  val v = xs[i]', '  s = s + 1', ')', 'return s')),
     C('pop+push', block('range(0, ys.length()).for(_ =>', '  val v = ys.pop()', '  if v != null then ys.push(v) else null', ')', 'return ys.length()'), block('for range ys { v := ys[len(ys)-1]; ys = ys[:len(ys)-1]; ys = append(ys, v) }', 'return len(ys)')),
     C('removeAt+insertAt', block('val v = ys.removeAt(ys.length() / 2)', 'if v != null then ys.insertAt(ys.length() / 2, v) else null', 'return ys.length()'), block('m := len(ys) / 2', 'v := ys[m]', 'ys = slices.Delete(ys, m, m+1)', 'ys = slices.Insert(ys, len(ys)/2, v)', 'return len(ys)')),
     C('partition', f'xs.partition(x => {pred})[0].length()', block(f'a, b := []{G}{{}}, []{G}{{}}', 'for _, x := range xs { if key(x)%2 == 0 { a = append(a, x) } else { b = append(b, x) } }', 'return len(a) + 0*len(b)')),
     C('zip', 'xs.zip(xs).length()', block(f'r := make([]pair, len(xs))', 'for i := range xs { r[i] = pair{xs[i], xs[i]} }', 'return len(r)')),
     C('unique', 'xs.unique().length()', block(f'seen := map[{G}]bool{{}}', f'r := []{G}{{}}', 'for _, x := range xs { if !seen[x] { seen[x] = true; r = append(r, x) } }', 'return len(r)')),
     C('chunk', 'xs.chunk(3).length()', block(f'r := [][]{G}{{}}', 'for c := range slices.Chunk(xs, 3) { r = append(r, slices.Clone(c)) }', 'return len(r)')),
     C('compact', 'opt.compact().length()', block(f'r := []{G}{{}}', 'for _, p := range opt { if p != nil { r = append(r, *p) } }', 'return len(r)')),
     C('sort', 'xs.sort((x, y) => cmpT(x, y)).length()', block('r := slices.Clone(xs)', 'slices.SortStableFunc(r, cmpT)', 'return len(r)')),
     C('sortBy', 'xs.sortBy(x => key(x)).length()', block('r := slices.Clone(xs)', 'slices.SortStableFunc(r, func(x, y T) int { return cmp.Compare(key(x), key(y)) })', 'return len(r)')),
     C('lowerBound', 'sorted.lowerBound(probe, (x, y) => cmpT(x, y))', block('i, _ := slices.BinarySearchFunc(sorted, probe, cmpT)', 'return i')),
     C('upperBound', 'sorted.upperBound(probe, (x, y) => cmpT(x, y))', block('return sort.Search(len(sorted), func(i int) bool { return cmpT(sorted[i], probe) > 0 })')),
     C('bisectLeft', 'sorted.bisectLeft(probe, (x, y) => cmpT(x, y))', block('i, _ := slices.BinarySearchFunc(sorted, probe, cmpT)', 'return i')),
     C('bisectRight', 'sorted.bisectRight(probe, (x, y) => cmpT(x, y))', block('return sort.Search(len(sorted), func(i int) bool { return cmpT(sorted[i], probe) > 0 })')),
     C('binarySearch', 'sorted.binarySearch(probe, (x, y) => cmpT(x, y))["index"]', block('i, _ := slices.BinarySearchFunc(sorted, probe, cmpT)', 'return i')),
     C('searchBy', 'sorted.searchBy(key(probe), x => key(x))["index"]', block('i, _ := slices.BinarySearchFunc(sorted, key(probe), func(x T, k int32) int { return cmp.Compare(key(x), k) })', 'return i')),
     C('insertSorted', 'sorted.insertSorted(probe, (x, y) => cmpT(x, y)).length()', block('i, _ := slices.BinarySearchFunc(sorted, probe, cmpT)', 'r := slices.Insert(slices.Clone(sorted), i, probe)', 'return len(r)')),
     C('countInRange', 'sorted.countInRange(sorted[1], probe, (x, y) => cmpT(x, y))', block('a, _ := slices.BinarySearchFunc(sorted, sorted[1], cmpT)', 'b := sort.Search(len(sorted), func(i int) bool { return cmpT(sorted[i], probe) > 0 })', 'return b - a')),
     C('minBy', 'key(xs.minBy(x => key(x)))', 'return int(key(slices.MinFunc(xs, func(x, y T) int { return cmp.Compare(key(x), key(y)) })))'),
     C('maxBy', 'key(xs.maxBy(x => key(x)))', 'return int(key(slices.MaxFunc(xs, func(x, y T) int { return cmp.Compare(key(x), key(y)) })))'),
     C('append', 'xs.append(absent).length()', 'return len(append(slices.Clone(xs), absent))'),
     C('prepend', 'xs.prepend(absent).length()', block(f'r := make([]{G}, 0, len(xs)+1)', 'r = append(r, absent)', 'return len(append(r, xs...))')),
     C('scan', 'xs.scan(0, (a, x) => a + key(x) % 7).length()', block('a := int32(0)', 'r := []int32{}', 'for _, x := range xs { a += key(x) % 7; r = append(r, a) }', 'return len(r)')),
     C('groupBy', 'xs.groupBy(x => names[key(x) % 10]).keys().length()', block(f'm := map[string][]{G}{{}}', 'for _, x := range xs { k := names[key(x)%10]; m[k] = append(m[k], x) }', 'return len(m)')),
     C('countBy', 'xs.countBy(x => names[key(x) % 10]).keys().length()', block('m := map[string]int32{}', 'for _, x := range xs { m[names[key(x)%10]]++ }', 'return len(m)')),
     C('findIndex', 'xs.findIndex(x => key(x) < 0)', 'return slices.IndexFunc(xs, func(x T) bool { return key(x) < 0 })'),
     C('findLast', block('val v = xs.findLast(x => key(x) < 0)', 'return if v != null then 1 else 0'), block('for i := len(xs) - 1; i >= 0; i-- { if key(xs[i]) < 0 { return 1 } }', 'return 0')),
     C('findLastIndex', 'xs.findLastIndex(x => key(x) < 0)', block('for i := len(xs) - 1; i >= 0; i-- { if key(xs[i]) < 0 { return i } }', 'return -1')),
     C('dedupBy', 'xs.dedupBy(x => key(x) % 3).length()', block(f'r := [][]{G}{{}}', 'last := int32(-99)', 'for _, x := range xs { k := key(x) % 3; if len(r) == 0 || k != last { r = append(r, []T{x}); last = k } else { r[len(r)-1] = append(r[len(r)-1], x) } }', 'return len(r)')),
    ]
    if t in ('int', 'str'):
        cs += [
         C('min', 'key(xs.min())', 'return int(key(slices.Min(xs)))'),
         C('max', 'key(xs.max())', 'return int(key(slices.Max(xs)))'),
        ]
    if t == 'int':
        cs += [
         C('sum', 'xs.sum()', block('s := int32(0)', 'for _, x := range xs { s += x }', 'return int(s)')),
         C('product', 'xs.product()', block('s := int32(1)', 'for _, x := range xs { s *= x }', 'return int(s)')),
         C('sum-float', 'floats.sum().toInt32()', block('s := 0.0', 'for _, x := range floats { s += x }', 'return int(s)')),
         C('sum-int64', 'longs.sum().toInt32()', block('s := int64(0)', 'for _, x := range longs { s += x }', 'return int(s)')),
        ]
    return cs

def iter_cases(t):
    d = T[t]; L, G = d['lin'], d['go']
    cnt = lambda body: block('var s = 0', *body, 'return s')
    return [
     C('for', cnt(['xs.for(x => s = s + key(x))']), block('s := int32(0)', 'for _, x := range xs { s += key(x) }', 'return int(s)')),
     C('for-range', cnt(['range(0, xs.length()).for(i => s = s + key(xs[i]))']), block('s := int32(0)', 'for i := 0; i < len(xs); i++ { s += key(xs[i]) }', 'return int(s)')),
     C('range-step', cnt(['range(0, xs.length() * 2, 2).for(i => s = s + i)']), block('s := int32(0)', 'for i := int32(0); i < int32(len(xs))*2; i += 2 { s += i }', 'return int(s)')),
     C('while-fn', block('var i = 0', 'var s = 0', 'while(() =>', '  if i < xs.length() then', '    s = s + key(xs[i])', '    i = i + 1', '    true', '  else false', ')', 'return s'), block('s := int32(0)', 'i := 0', 'for i < len(xs) { s += key(xs[i]); i++ }', 'return int(s)')),
     C('while-list', cnt(['xs.while((x, i) =>', '  s = s + key(x)', '  return true', ')']), block('s := int32(0)', 'for _, x := range xs { s += key(x) }', 'return int(s)')),
     C('iterOf-reduce', 'iterOf(xs).reduce(0, (a, x) => a + key(x))', block('s := int32(0)', 'for x := range slices.Values(xs) { s += key(x) }', 'return int(s)')),
     C('iter-custom', 'iter(() => 0, i => i < xs.length(), i => i + 1, i => xs[i]).reduce(0, (a, x) => a + key(x))', block('s := int32(0)', 'for x := range slices.Values(xs) { s += key(x) }', 'return int(s)')),
     C('concat', 'xs.concat(xs).length()', 'return len(slices.Concat(xs, xs))'),
     C('map', 'xs.map(x => key(x) + 1).length()', block('r := make([]int32, len(xs))', 'for i, x := range xs { r[i] = key(x) + 1 }', 'return len(r)')),
     C('map-same', 'xs.map(x => x).length()', block(f'r := make([]{G}, len(xs))', 'for i, x := range xs { r[i] = x }', 'return len(r)')),
     C('filter', 'xs.filter(x => key(x) % 2 == 0).length()', block(f'r := []{G}{{}}', 'for _, x := range xs { if key(x)%2 == 0 { r = append(r, x) } }', 'return len(r)')),
     C('reduce', 'xs.reduce(0, (a, x) => a + key(x))', block('s := int32(0)', 'for _, x := range xs { s += key(x) }', 'return int(s)')),
     C('find', block('val v = xs.find(x => key(x) < 0)', 'return if v != null then 1 else 0'), 'return slices.IndexFunc(xs, func(x T) bool { return key(x) < 0 })'),
     C('some', 'if xs.some(x => key(x) < 0) then 1 else 0', 'return b2i(slices.ContainsFunc(xs, func(x T) bool { return key(x) < 0 }))'),
     C('every', 'if xs.every(x => key(x) >= 0) then 1 else 0', 'return b2i(!slices.ContainsFunc(xs, func(x T) bool { return key(x) < 0 }))'),
     C('findMap', block('val v = xs.findMap(x => if key(x) < 0 then key(x) else null)', 'return if v != null then v else 0'), block('for _, x := range xs { if key(x) < 0 { return int(key(x)) } }', 'return 0')),
     C('tryMap', block('val r = xs.tryMap(x => if key(x) >= 0 then key(x) else error("no"))', 'return if r is Error then 0 else r.length()'), block('r := []int32{}', 'for _, x := range xs { if key(x) < 0 { return 0 }; r = append(r, key(x)) }', 'return len(r)')),
     C('flatMap', 'xs.flatMap(x => [x, x]).length()', block(f'r := []{G}{{}}', 'for _, x := range xs { r = append(r, x, x) }', 'return len(r)')),
     C('take', 'xs.take(xs.length() / 2).length()', 'return len(slices.Clone(xs[:len(xs)/2]))'),
     C('drop', 'xs.drop(xs.length() / 2).length()', 'return len(slices.Clone(xs[len(xs)/2:]))'),
     C('takeWhile', 'xs.takeWhile(x => key(x) >= 0).length()', block(f'r := []{G}{{}}', 'for _, x := range xs { if key(x) < 0 { break }; r = append(r, x) }', 'return len(r)')),
     C('dropWhile', 'xs.dropWhile((x, i) => i < xs.length() / 2).length()', 'return len(slices.Clone(xs[len(xs)/2:]))'),
     C('flatten', 'nested.flatten().length()', 'return len(slices.Concat(nested...))'),
     C('sliding', 'xs.sliding(3).length()', block(f'r := [][]{G}{{}}', 'for i := 0; i+3 <= len(xs); i++ { r = append(r, slices.Clone(xs[i:i+3])) }', 'return len(r)')),
     C('pairwise', 'xs.pairwise().length()', block('r := []pair{}', 'for i := 0; i+1 < len(xs); i++ { r = append(r, pair{xs[i], xs[i+1]}) }', 'return len(r)')),
     C('zipWith', 'xs.zipWith(xs, (a, b) => key(a) + key(b)).length()', block('r := make([]int32, len(xs))', 'for i := range xs { r[i] = key(xs[i]) + key(xs[i]) }', 'return len(r)')),
     C('intersperse', 'xs.intersperse(absent).length()', block(f'r := []{G}{{}}', 'for i, x := range xs { if i > 0 { r = append(r, absent) }; r = append(r, x) }', 'return len(r)')),
     C('dedup', 'xs.dedup().length()', 'return len(slices.Compact(slices.Clone(xs)))'),
     C('count.take', 'count(0).take(xs.length()).length()', block('r := []int32{}', 'for i := range len(xs) { r = append(r, int32(i)) }', 'return len(r)')),
     C('repeat.take', 'repeat(xs[0]).take(xs.length()).length()', block(f'r := []{G}{{}}', 'for range len(xs) { r = append(r, xs[0]) }', 'return len(r)')),
     C('cycle.take', 'cycle(xs).take(xs.length()).length()', block(f'r := []{G}{{}}', 'for i := range len(xs) { r = append(r, xs[i%len(xs)]) }', 'return len(r)')),
    ]

def object_cases(t):
    d = T[t]; L, G = d['lin'], d['go']
    cp = block(f'm2 := map[string]{G}{{}}')
    cs = [
     C('keys', 'm.keys().length()', 'return len(slices.Collect(maps.Keys(m)))'),
     C('values', 'm.values().length()', 'return len(slices.Collect(maps.Values(m)))'),
     C('entries', 'm.entries().length()', block('r := []kv{}', 'for k, v := range m { r = append(r, kv{k, v}) }', 'return len(r)')),
     C('entries-fn', block('var s = 0', 'm.entries(([k, v]) => s = s + key(v))', 'return s'), block('s := int32(0)', 'for _, v := range m { s += key(v) }', 'return int(s)')),
     C('fromEntries', 'fromEntries(pairs).keys().length()', block(f'r := map[string]{G}{{}}', 'for _, p := range pairs { r[p.k] = p.v }', 'return len(r)')),
     C('merge', 'merge(m, small).keys().length()', block('r := maps.Clone(m)', 'maps.Copy(r, small)', 'return len(r)')),
     C('pick', 'm.pick(half).keys().length()', block(f'r := map[string]{G}{{}}', 'for _, k := range half { if v, ok := m[k]; ok { r[k] = v } }', 'return len(r)')),
     C('omit', 'm.omit(half).keys().length()', block('r := maps.Clone(m)', 'for _, k := range half { delete(r, k) }', 'return len(r)')),
     C('mapValues', 'm.mapValues(v => key(v)).keys().length()', block('r := map[string]int32{}', 'for k, v := range m { r[k] = key(v) }', 'return len(r)')),
     C('get', block('var s = 0', 'ks.for(k =>', '  val v = m.get(k)', '  if v != null then s = s + 1 else null', ')', 'return s'), block('s := 0', 'for _, k := range ks { if _, ok := m[k]; ok { s++ } }', 'return s')),
     C('get-default', block('var s = 0', 'ks.for(k => s = s + key(m.get(k, fallback)))', 'return s'), block('s := int32(0)', 'for _, k := range ks { v, ok := m[k]; if !ok { v = fallback }; s += key(v) }', 'return int(s)')),
     C('isEmpty', block('var s = 0', 'ks.for(_ => if m.isEmpty() then s = s + 1 else null)', 'return s'), block('s := 0', 'for range ks { s += b2i(len(m) == 0) }', 'return s')),
    ]
    if t in ('int', 'str'):
        cs.append(C('invert', 'm.invert().keys().length()', block(f'r := map[{G}]string{{}}', 'for k, v := range m { r[v] = k }', 'return len(r)')))
    return cs

STRING_CASES = [
 C('trim', 'padded.trim().lengthBytes()', 'return len(strings.Clone(strings.TrimSpace(padded)))'),
 C('trimStart', 'padded.trimStart().lengthBytes()', 'return len(strings.Clone(strings.TrimLeft(padded, " \\t\\n")))'),
 C('trimEnd', 'padded.trimEnd().lengthBytes()', 'return len(strings.Clone(strings.TrimRight(padded, " \\t\\n")))'),
 C('toUpper', 's.toUpper().lengthBytes()', 'return len(strings.ToUpper(s))'),
 C('toLower', 's.toLower().lengthBytes()', 'return len(strings.ToLower(s))'),
 C('substring', 's.substring(n / 4, n * 3 / 4).lengthBytes()', 'return len(strings.Clone(s[n/4 : n*3/4]))'),
 C('substringBytes', 's.substringBytes(n / 4, n * 3 / 4).lengthBytes()', 'return len(strings.Clone(s[n/4 : n*3/4]))'),
 C('indexOf', 's.indexOf("#@")', 'return strings.Index(s, "#@")'),
 C('lastIndexOf', 's.lastIndexOf("#@")', 'return strings.LastIndex(s, "#@")'),
 C('isBlank', 'if blank.isBlank() then 1 else 0', 'return b2i(strings.TrimSpace(blank) == "")'),
 C('contains', 'if s.contains("#@") then 1 else 0', 'return b2i(strings.Contains(s, "#@"))'),
 C('startsWith', 'if s.startsWith(s2) then 1 else 0', 'return b2i(strings.HasPrefix(s, s2))'),
 C('endsWith', 'if s.endsWith(s2) then 1 else 0', 'return b2i(strings.HasSuffix(s, s2))'),
 C('split', 's.split(",").length()', 'return len(strings.Split(s, ","))'),
 C('join', 'parts.join(",").lengthBytes()', 'return len(strings.Join(parts, ","))'),
 C('replace', 's.replace(",", ";").lengthBytes()', 'return len(strings.Replace(s, ",", ";", 1))'),
 C('replaceAll', 's.replaceAll(",", ";;").lengthBytes()', 'return len(strings.ReplaceAll(s, ",", ";;"))'),
 C('repeat', '"ab".repeat(n / 2).lengthBytes()', 'return len(strings.Repeat("ab", n/2))'),
 C('at-loop', block('var c = 0', 'range(0, n).for(i => c = c + s.at(i).lengthBytes())', 'return c'), block('c := 0', 'for i := range n { c += len(s[i : i+1]) }', 'return c')),
 C('charCode-loop', block('var c = 0', 'range(0, n).for(i => c = c + s.charCode(i))', 'return c'), block('c := int32(0)', 'for i := range n { c += int32(s[i]) }', 'return int(c)')),
 C('byteAt-loop', block('var c = 0', 'range(0, n).for(i => c = c + s.byteAt(i))', 'return c'), block('c := int32(0)', 'for i := range n { c += int32(s[i]) }', 'return int(c)')),
 C('codePointAt-loop', block('var c = 0', 'range(0, n).for(i => c = c + s.codePointAt(i))', 'return c'), block('c := int32(0)', 'for i := range n { c += int32(s[i]) }', 'return int(c)')),
 C('lengthBytes', 's.lengthBytes()', 'return len(s)'),
 C('fromCharCode', block('var c = 0', 'range(0, n).for(i => c = c + fromCharCode(97 + i % 26).lengthBytes())', 'return c'), block('c := 0', 'for i := range n { c += len(string(rune(97 + i%26))) }', 'return c')),
 C('lines', 'text.lines().length()', 'return len(strings.Split(text, "\\n"))'),
 C('fromCodePoints', 'fromCodePoints(codes).lengthBytes()', block('r := make([]rune, len(codes))', 'for i, c := range codes { r[i] = rune(c) }', 'return len(string(r))')),
 C('padStart', 's2.padStart(n, "*").lengthBytes()', 'return len(strings.Repeat("*", max(0, n-len(s2))) + s2)'),
 C('padEnd', 's2.padEnd(n, "*").lengthBytes()', 'return len(s2 + strings.Repeat("*", max(0, n-len(s2))))'),
 C('stripIndent', 'indented.stripIndent().lengthBytes()', block('ls := strings.Split(indented, "\\n")', 'for i := range ls { ls[i] = strings.TrimPrefix(ls[i], "  ") }', 'return len(strings.Join(ls, "\\n"))')),
 C('stripMargin', 'margined.stripMargin().lengthBytes()', block('ls := strings.Split(margined, "\\n")', 'for i := range ls { _, a, ok := strings.Cut(ls[i], "|"); if ok { ls[i] = a } }', 'return len(strings.Join(ls, "\\n"))')),
 C('fromUtf8', block('val r = fromUtf8(bytes)', 'return if r is Error then 0 else r.lengthBytes()'), block('if !utf8.Valid(bytes) { return 0 }', 'return len(string(bytes))')),
 C('toString-int', block('var c = 0', 'range(0, n).for(i => c = c + toString(i).lengthBytes())', 'return c'), block('c := 0', 'for i := range n { c += len(strconv.Itoa(i)) }', 'return c')),
 C('toString-float', block('var c = 0', 'floats.for(f => c = c + toString(f).lengthBytes())', 'return c'), block('c := 0', "for _, f := range floats { c += len(strconv.FormatFloat(f, 'g', -1, 64)) }", 'return c')),
 C('toString-list', 'toString(ints).lengthBytes()', block('b := []byte{\'[\'}', 'for i, x := range ints { if i > 0 { b = append(b, \',\', \' \') }; b = strconv.AppendInt(b, int64(x), 10) }', 'return len(string(append(b, \']\')))')),
 C('interpolate', block('var c = 0', 'ints.for(x => c = c + "a${x}b".lengthBytes())', 'return c'), block('c := 0', 'for _, x := range ints { c += len("a" + strconv.Itoa(int(x)) + "b") }', 'return c')),
]

def per_elem(name, listname, lin_expr, go_expr, lin_t='Int32'):
    return C(name, block('var c = 0', f'{listname}.for(x => c = c + ({lin_expr}))', 'return c'), block('c := 0', f'for _, x := range {listname} {{ _ = x; c += {go_expr} }}', 'return c'))

NUMBER_CASES = [
 per_elem('parseInt32', 'nums', 'parseInt32(x)', 'atoi(x)'),
 per_elem('parseInt64', 'nums', 'parseInt64(x).toInt32()', 'atoi(x)'),
 per_elem('parseUInt32', 'nums', 'parseUInt32(x).toInt32()', 'atoi(x)'),
 per_elem('parseFloat64', 'fnums', 'parseFloat64(x).toInt32()', 'int(atof(x))'),
 per_elem('tryParseInt32', 'nums', 'if tryParseInt32(x) == null then 0 else 1', 'b2i(atoi(x) >= 0)'),
 per_elem('tryParseInt64', 'nums', 'if tryParseInt64(x) == null then 0 else 1', 'b2i(atoi(x) >= 0)'),
 per_elem('tryParseFloat64', 'fnums', 'if tryParseFloat64(x) == null then 0 else 1', 'b2i(atof(x) >= 0)'),
 per_elem('isInt32', 'nums', 'if isInt32(x) then 1 else 0', 'b2i(atoi(x) >= 0)'),
 per_elem('isFloat64', 'fnums', 'if isFloat64(x) then 1 else 0', 'b2i(atof(x) >= 0)'),
 per_elem('toInt32-f', 'floats', 'toInt32(x)', 'int(int32(x))'),
 per_elem('toFloat64', 'ints', 'toInt32(toFloat64(x))', 'int(int32(float64(x)))'),
 per_elem('toUInt8', 'ints', 'toInt32(toUInt8(wide(x)))', 'int(uint8(x))'),
 per_elem('toInt64', 'ints', 'toInt32(toInt64(toUInt64(wide(x))))', 'int(int64(x))'),
 per_elem('toUInt32', 'ints', 'toInt32(toUInt32(wide(x)))', 'int(uint32(x))'),
]

MATH_CASES = [per_elem(n, 'floats', f'{n}({a}).toInt32()', f'int(math.{g}({ga}))') for n, a, g, ga in [
  ('floor','x','Floor','x'), ('ceil','x','Ceil','x'), ('round','x','Round','x'), ('trunc','x','Trunc','x'), ('sqrt','x','Sqrt','x'), ('exp','x / 1000.0','Exp','x/1000.0'),
  ('log','x + 1.0','Log','x+1.0'), ('log2','x + 1.0','Log2','x+1.0'), ('log10','x + 1.0','Log10','x+1.0'), ('sin','x','Sin','x'), ('cos','x','Cos','x'), ('tan','x','Tan','x'),
  ('abs','x','Abs','x'), ('atan','x','Atan','x')]] + [
 per_elem('pow', 'floats', 'pow(x, 1.5).toInt32()', 'int(math.Pow(x, 1.5))'),
 per_elem('atan2', 'floats', 'atan2(x, 2.0).toInt32()', 'int(math.Atan2(x, 2.0))'),
 per_elem('min', 'floats', 'min(x, 7.0).toInt32()', 'int(min(x, 7.0))'),
 per_elem('max', 'floats', 'max(x, 7.0).toInt32()', 'int(max(x, 7.0))'),
 per_elem('clamp', 'floats', 'clamp(x, 1.0, 7.0).toInt32()', 'int(min(max(x, 1.0), 7.0))'),
 per_elem('sign', 'floats', 'sign(x).toInt32()', 'b2i(x > 0) - b2i(x < 0)'),
 per_elem('isNaN', 'floats', 'if isNaN(x) then 1 else 0', 'b2i(math.IsNaN(x))'),
 per_elem('isFinite', 'floats', 'if isFinite(x) then 1 else 0', 'b2i(!math.IsInf(x, 0) && !math.IsNaN(x))'),
 per_elem('random', 'floats', 'if random() < 2.0 then 1 else 0', 'b2i(rand.Float64() < 2.0)'),
 per_elem('toFixed', 'floats', 'toFixed(x, 2).lengthBytes()', "len(strconv.FormatFloat(x, 'f', 2, 64))"),
]

TIME_CASES = [
 per_elem('now', 'ints', 'if now() > 0 then 1 else 0', 'b2i(time.Now().UnixMilli() > 0)'),
 per_elem('startTimer+elapsed', 'ints', 'if elapsed(startTimer()) >= 0 then 1 else 0', 'b2i(time.Since(time.Now()) >= 0)'),
 per_elem('toIso', 'stamps', 'toIso(x).lengthBytes()', 'len(time.UnixMilli(x).UTC().Format("2006-01-02T15:04:05.000Z07:00"))'),
 per_elem('format', 'stamps', 'format(x, "%Y-%m-%d %H:%M").lengthBytes()', 'len(time.UnixMilli(x).UTC().Format("2006-01-02 15:04"))'),
 per_elem('fromIso', 'isos', 'if fromIso(x) is Error then 0 else 1', 'b2i(parses(time.RFC3339, x))'),
 per_elem('parse', 'plains', 'if parse(x, "%Y-%m-%d %H:%M:%S") is Error then 0 else 1', 'b2i(parses("2006-01-02 15:04:05", x))'),
]

def dt(name, listname, lin, go):
    return per_elem(name, listname, lin, go)

DATETIME_CASES = [
 dt('isLeapYear', 'ints', 'if isLeapYear(wide(x)) then 1 else 0', 'b2i(x%4 == 0 && (x%100 != 0 || x%400 == 0))'),
 dt('daysInMonth', 'ints', 'daysInMonth(2024, wide(x % 12 + 1)).toInt32()', 'time.Date(2024, time.Month(x%12+2), 0, 0, 0, 0, 0, time.UTC).Day()'),
 dt('toEpochDay', 'dates', 'toEpochDay(x).toInt32()', 'int(x.Unix() / 86400)'),
 dt('fromEpochDay', 'ints', 'fromEpochDay(wide(x))["day"].toInt32()', 'time.Unix(int64(x)*86400, 0).UTC().Day()'),
 dt('date', 'ints', 'if date(2024, 1, wide(x % 28 + 1)) is Error then 0 else 1', 'b2i(!time.Date(2024, 1, int(x%28+1), 0, 0, 0, 0, time.UTC).IsZero())'),
 dt('dateTime', 'ints', 'if dateTime(2024, 1, wide(x % 28 + 1), 12, 30) is Error then 0 else 1', 'b2i(!time.Date(2024, 1, int(x%28+1), 12, 30, 0, 0, time.UTC).IsZero())'),
 dt('toTimestamp', 'dts', 'if toTimestamp(x) > 0 then 1 else 0', 'b2i(x.UnixMilli() > 0)'),
 dt('fromTimestamp', 'stamps', 'fromTimestamp(x)["day"].toInt32()', 'time.UnixMilli(x).UTC().Day()'),
 dt('now', 'ints', 'if now()["year"] > 0 then 1 else 0', 'b2i(time.Now().UTC().Year() > 0)'),
 dt('today', 'ints', 'if today()["year"] > 0 then 1 else 0', 'b2i(time.Now().UTC().Year() > 0)'),
 dt('dateOf+timeOf', 'dts', 'dateOf(x)["day"].toInt32() + timeOf(x)["hour"].toInt32()', 'x.Day() + x.Hour()'),
 dt('withOffset+toOffset+toUtc', 'dts', 'toUtc(toOffset(withOffset(x, 60), 120))["hour"].toInt32()', 'x.In(z1).In(z2).UTC().Hour()'),
 dt('weekday', 'dates', 'weekday(x).toInt32()', 'int(x.Weekday())'),
 dt('dayOfYear', 'dates', 'dayOfYear(x).toInt32()', 'x.YearDay()'),
 dt('addDays', 'dates', 'addDays(x, 40)["day"].toInt32()', 'x.AddDate(0, 0, 40).Day()'),
 dt('addMonths', 'dates', 'addMonths(x, 5)["day"].toInt32()', 'x.AddDate(0, 5, 0).Day()'),
 dt('addYears', 'dates', 'addYears(x, 2)["day"].toInt32()', 'x.AddDate(2, 0, 0).Day()'),
 dt('addPeriod', 'dates', 'addPeriod(x, period(1, 2, 3))["day"].toInt32()', 'x.AddDate(1, 2, 3).Day()'),
 dt('duration-ops', 'ints', 'toSeconds(plus(seconds(wide(x)), scale(minutes(2), 3))).toInt32()', 'int((time.Duration(x)*time.Second + 2*time.Minute*3) / time.Second)'),
 dt('between', 'dts', 'toDays(between(x, x)).toInt32()', 'int(x.Sub(x) / (24 * time.Hour))'),
 dt('plusDuration', 'dts', 'plusDuration(x, hours(30))["day"].toInt32()', 'x.Add(30 * time.Hour).Day()'),
 dt('compareDate', 'dates', 'compareDate(x, dates[0]).toInt32()', 'x.Compare(dates[0])'),
 dt('compare', 'dts', 'compare(x, dts[0]).toInt32()', 'x.Compare(dts[0])'),
 dt('isBefore', 'dts', 'if isBefore(x, dts[0]) then 1 else 0', 'b2i(x.Before(dts[0]))'),
 dt('toIsoDate', 'dates', 'toIsoDate(x).lengthBytes()', 'len(x.Format("2006-01-02"))'),
 dt('toIso', 'dts', 'toIso(x).lengthBytes()', 'len(x.Format("2006-01-02T15:04:05"))'),
 dt('toIsoOffsetDateTime', 'dts', 'toIsoOffsetDateTime(withOffset(x, 60)).lengthBytes()', 'len(x.In(z1).Format(time.RFC3339))'),
 dt('parseIsoDate', 'datestrs', 'if parseIsoDate(x) is Error then 0 else 1', 'b2i(parses("2006-01-02", x))'),
 dt('parseIso', 'dtstrs', 'if parseIso(x) is Error then 0 else 1', 'b2i(parses("2006-01-02T15:04:05", x))'),
 dt('parseIsoOffsetDateTime', 'isos', 'if parseIsoOffsetDateTime(x) is Error then 0 else 1', 'b2i(parses(time.RFC3339, x))'),
]

TEMPLATE_CASES = [
 C('renderWith-vars', block('val r = renderWith(tpl, data)', 'return if r is Error then 0 else r.lengthBytes()'), block('var b bytes.Buffer', 'if err := gtpl.Execute(&b, data); err != nil { return 0 }', 'return b.Len()')),
 C('renderWith-loop', block('val r = renderWith(loopTpl, loopData)', 'return if r is Error then 0 else r.lengthBytes()'), block('var b bytes.Buffer', 'if err := gloop.Execute(&b, loopData); err != nil { return 0 }', 'return b.Len()')),
]
