# The modules beyond lists, maps and strings. Cases are as in gen.py; a case walks a list of `n`
# inputs, so the time is per call.
from gen import C, block

def per(name, listname, lin, go, hand=None, hgo=None):
    loop = lambda e: block('var c = 0', f'{listname}.for(x => c = c + ({e}))', 'return c')
    return C(name, loop(lin), block('c := 0', f'for _, x := range {listname} {{ _ = x; c += {go} }}', 'return c'), None if hand is None else loop(hand))

def failing(expr, value='1'):
    return block('val r = ' + expr, f'return if r is Error then 0 else {value}')

def perr(name, listname, lin, value, go):
    return C(name, block('var c = 0', f'{listname}.for(x =>', f'  val r = {lin}', f'  c = c + (if r is Error then 0 else {value})', ')', 'return c'),
             block('c := 0', f'for _, x := range {listname} {{ _ = x; c += {go} }}', 'return c'))

INTS = ['val ints = range(0, n).map(i => i)']
GINTS = ['ints := make([]int32, n)', 'for i := range ints { ints[i] = int32(i) }']
ITER = 'iter for range map while'
ARR = 'array length push slice'
NUM = 'number toInt32 toInt64 toUInt64 toUInt8 toUInt16 toUInt32 toFloat64 toFloat32'
STR = 'string lengthBytes toString'

def register(program, imports, goimp):
    def add(group, mods, top, setup, gosetup, cases, gotop, goimports):
        keep = 'ints.length()'
        program(group, imports(*mods), top, INTS + setup, keep, cases, gotop, (GINTS + gosetup, 'len(ints)'), goimp(*goimports))

    add('bytes', ['bytes', ITER, ARR, NUM], [],
        ['val buf = range(0, n + 8).map(i => toUInt8(wide(i % 251)))', 'val u16s = ints.map(i => toUInt16(wide(i % 60000)))', 'val u32s = ints.map(i => toUInt32(wide(i)))', 'val u64s = ints.map(i => toUInt64(wide(i)))',
         'val f64s = ints.map(i => i.toFloat64())', 'val f32s = f64s.map(f => toFloat32(f))'],
        ['buf := make([]byte, n+8)', 'for i := range buf { buf[i] = byte(i % 251) }', 'u16s, u32s, u64s := make([]uint16, n), make([]uint32, n), make([]uint64, n)', 'f32s, f64s := make([]float32, n), make([]float64, n)',
         'for i := range n { u16s[i] = uint16(i % 60000); u32s[i] = uint32(i); u64s[i] = uint64(i); f64s[i] = float64(i); f32s[i] = float32(i) }'],
        [per('u16FromBe', 'ints', 'toInt32(toInt64(u16FromBe(buf, x)))', 'int(binary.BigEndian.Uint16(buf[x:]))'),
         per('u32FromBe', 'ints', 'toInt32(toInt64(u32FromBe(buf, x)))', 'int(binary.BigEndian.Uint32(buf[x:]))'),
         per('u64FromBe', 'ints', 'toInt32(toInt64(u64FromBe(buf, x)))', 'int(binary.BigEndian.Uint64(buf[x:]))'),
         per('u32FromLe', 'ints', 'toInt32(toInt64(u32FromLe(buf, x)))', 'int(binary.LittleEndian.Uint32(buf[x:]))'),
         per('u16ToBe', 'u16s', 'u16ToBe(x).length()', 'len(binary.BigEndian.AppendUint16(nil, x))'),
         per('u32ToBe', 'u32s', 'u32ToBe(x).length()', 'len(binary.BigEndian.AppendUint32(nil, x))'),
         per('u64ToLe', 'u64s', 'u64ToLe(x).length()', 'len(binary.LittleEndian.AppendUint64(nil, x))'),
         per('f64ToBits', 'f64s', 'toInt32(toInt64(f64ToBits(x)))', 'int(math.Float64bits(x))'),
         per('f64FromBits', 'u64s', 'toInt32(f64FromBits(x))', 'int(math.Float64frombits(x))'),
         per('f32ToBe', 'f32s', 'f32ToBe(x).length()', 'len(binary.BigEndian.AppendUint32(nil, math.Float32bits(x)))'),
         per('f64FromBe', 'ints', 'toInt32(f64FromBe(buf, x))', 'int(math.Float64frombits(binary.BigEndian.Uint64(buf[x:])))'),
         per('slice', 'ints', 'slice(buf, x, x + 8).length()', 'len(slices.Clone(buf[x:x+8]))')],
        [], ['encoding/binary', 'math', 'slices'])

    add('crypto', ['crypto sha256 sha256Hex sha512Hex sha1Hex md5Hex hashString hmacSha256Hex randomBytes uuidV4 uuidV7 constantTimeEqual toBytes toHex fromHex newHasher update digestHex', ITER, ARR, NUM, STR], [],
        ['val words = ints.map(i => "message number ${i}")', 'val datas = words.map(w => toBytes(w))', 'val key = toBytes("secret key")', 'val hexes = datas.map(d => toHex(d))'],
        ['words := make([]string, n)', 'datas := make([][]byte, n)', 'hexes := make([]string, n)', 'for i := range n { words[i] = "message number " + strconv.Itoa(i); datas[i] = []byte(words[i]); hexes[i] = hex.EncodeToString(datas[i]) }', 'key := []byte("secret key")'],
        [per('toBytes', 'words', 'toBytes(x).length()', 'len([]byte(x))'),
         per('toHex', 'datas', 'toHex(x).lengthBytes()', 'len(hex.EncodeToString(x))'),
         perr('fromHex', 'hexes', 'fromHex(x)', 'r.length()', 'unhex(x)'),
         per('sha256', 'datas', 'sha256(x).length()', 'len(sum256(x))'),
         per('sha256Hex', 'datas', 'sha256Hex(x).lengthBytes()', 'len(hex.EncodeToString(sum256(x)))'),
         per('sha512Hex', 'datas', 'sha512Hex(x).lengthBytes()', 'len(hex.EncodeToString(sum512(x)))'),
         per('sha1Hex', 'datas', 'sha1Hex(x).lengthBytes()', 'len(hex.EncodeToString(sum1(x)))'),
         per('md5Hex', 'datas', 'md5Hex(x).lengthBytes()', 'len(hex.EncodeToString(summd5(x)))'),
         per('hashString', 'words', 'hashString(x, "sha256").lengthBytes()', 'len(hex.EncodeToString(sum256([]byte(x))))'),
         per('hmacSha256Hex', 'datas', 'hmacSha256Hex(key, x).lengthBytes()', 'len(hex.EncodeToString(mac(key, x)))'),
         per('constantTimeEqual', 'datas', 'if constantTimeEqual(x, key) then 1 else 0', 'subtle.ConstantTimeCompare(x, key)'),
         per('randomBytes', 'ints', 'randomBytes(16).length()', 'len(random(16))'),
         per('uuidV4', 'ints', 'uuidV4().lengthBytes()', 'uuid()'),
         per('uuidV7', 'ints', 'uuidV7().lengthBytes()', 'uuid()'),
         C('hasher', block('var c = 0', 'datas.for(x =>', '  val h = newHasher("sha256")', '  if h is Error then c = c else c = c + digestHex(update(h, x)).lengthBytes()', ')', 'return c'),
           block('c := 0', 'for _, x := range datas { h := sha256.New(); h.Write(x); c += len(hex.EncodeToString(h.Sum(nil))) }', 'return c'))],
        ['func unhex(s string) int { b, _ := hex.DecodeString(s); return len(b) }', 'func sum256(b []byte) []byte { s := sha256.Sum256(b); return s[:] }', 'func sum512(b []byte) []byte { s := sha512.Sum512(b); return s[:] }',
         'func sum1(b []byte) []byte { s := sha1.Sum(b); return s[:] }', 'func summd5(b []byte) []byte { s := md5.Sum(b); return s[:] }', 'func mac(k, b []byte) []byte { h := hmac.New(sha256.New, k); h.Write(b); return h.Sum(nil) }',
         'func random(n int) []byte { b := make([]byte, n); rand.Read(b); return b }', 'func uuid() int { b := random(16); return len(fmt.Sprintf("%x-%x-%x-%x-%x", b[0:4], b[4:6], b[6:8], b[8:10], b[10:])) }'],
        ['crypto/hmac', 'crypto/md5', 'crypto/rand', 'crypto/sha1', 'crypto/sha256', 'crypto/sha512', 'crypto/subtle', 'encoding/hex'])

    add('encoding', ['encoding utf8Bytes base64Encode base64UrlEncode base64Decode base64UrlDecode hexEncode hexDecode urlEncode urlDecode parseQuery buildQuery base64EncodeString base64DecodeString hash', ITER, ARR, STR, 'object keys'], [],
        ['val words = ints.map(i => "a value & more ${i}")', 'val datas = words.map(w => utf8Bytes(w))', 'val b64s = datas.map(d => base64Encode(d))', 'val u64s = datas.map(d => base64UrlEncode(d))', 'val hexes = datas.map(d => hexEncode(d))',
         'val urls = words.map(w => urlEncode(w))', 'val queries = ints.map(i => "a=${i}&b=two+words&c=%26")', 'val params = queries.map(q => parseQuery(q))', 'val recs = ints.map(i => { "id": i, "name": "s${i}" })'],
        ['words, b64s, u64s, hexes, urls, queries := make([]string, n), make([]string, n), make([]string, n), make([]string, n), make([]string, n), make([]string, n)', 'datas := make([][]byte, n)', 'params := make([]url.Values, n)', 'recs := make([]R, n)',
         'for i := range n { words[i] = "a value & more " + strconv.Itoa(i); datas[i] = []byte(words[i]); b64s[i] = base64.StdEncoding.EncodeToString(datas[i]); u64s[i] = base64.RawURLEncoding.EncodeToString(datas[i]); hexes[i] = hex.EncodeToString(datas[i]); urls[i] = url.QueryEscape(words[i]); queries[i] = "a=" + strconv.Itoa(i) + "&b=two+words&c=%26"; params[i], _ = url.ParseQuery(queries[i]); recs[i] = R{i, "s" + strconv.Itoa(i)} }'],
        [per('utf8Bytes', 'words', 'utf8Bytes(x).length()', 'len([]byte(x))'),
         per('base64Encode', 'datas', 'base64Encode(x).lengthBytes()', 'len(base64.StdEncoding.EncodeToString(x))'),
         per('base64UrlEncode', 'datas', 'base64UrlEncode(x).lengthBytes()', 'len(base64.RawURLEncoding.EncodeToString(x))'),
         perr('base64Decode', 'b64s', 'base64Decode(x)', 'r.length()', 'blen(base64.StdEncoding.DecodeString(x))'),
         perr('base64UrlDecode', 'u64s', 'base64UrlDecode(x)', 'r.length()', 'blen(base64.RawURLEncoding.DecodeString(x))'),
         per('hexEncode', 'datas', 'hexEncode(x).lengthBytes()', 'len(hex.EncodeToString(x))'),
         perr('hexDecode', 'hexes', 'hexDecode(x)', 'r.length()', 'blen(hex.DecodeString(x))'),
         per('urlEncode', 'words', 'urlEncode(x).lengthBytes()', 'len(url.QueryEscape(x))'),
         perr('urlDecode', 'urls', 'urlDecode(x)', 'r.lengthBytes()', 'slen(url.QueryUnescape(x))'),
         per('parseQuery', 'queries', 'parseQuery(x).keys().length()', 'qlen(url.ParseQuery(x))'),
         per('buildQuery', 'params', 'buildQuery(x).lengthBytes()', 'len(x.Encode())'),
         per('base64EncodeString', 'words', 'base64EncodeString(x).lengthBytes()', 'len(base64.StdEncoding.EncodeToString([]byte(x)))'),
         perr('base64DecodeString', 'b64s', 'base64DecodeString(x)', 'r.lengthBytes()', 'blen(base64.StdEncoding.DecodeString(x))'),
         per('hash-record', 'recs', 'hash(x).lengthBytes()', 'len(fmt.Sprint(x))')],
        ['type R struct {\n\tid int\n\tname string\n}', 'func blen(b []byte, e error) int { return len(b) }', 'func slen(s string, e error) int { return len(s) }', 'func qlen(v url.Values, e error) int { return len(v) }'],
        ['encoding/base64', 'encoding/hex', 'net/url'])

    add('regex', ['regex compile isMatch find findAll replace replaceAll split matches', ITER, ARR, STR], [],
        ['val words = ints.map(i => "item ${i}: price 12.50, qty ${i % 9}")', 'val re = compile("[0-9]+")', 'val kv = compile("(\\\\w+) (\\\\d+)")'],
        ['words := make([]string, n)', 'for i := range words { words[i] = "item " + strconv.Itoa(i) + ": price 12.50, qty " + strconv.Itoa(i%9) }', 're := regexp.MustCompile(`[0-9]+`)', 'kv := regexp.MustCompile(`(\\w+) (\\d+)`)', '_, _ = re, kv'],
        [C(name, block('if re is Error || kv is Error then return 0', 'var c = 0', f'words.for(x => c = c + ({lin}))', 'return c'), block('c := 0', f'for _, x := range words {{ c += {go} }}', 'return c')) for name, lin, go in [
            ('isMatch', 'if isMatch(re, x) then 1 else 0', 'b2i(re.MatchString(x))'),
            ('find', 'if find(kv, x) == null then 0 else 1', 'b2i(kv.FindStringSubmatchIndex(x) != nil)'),
            ('findAll', 'findAll(re, x).length()', 'len(re.FindAllStringSubmatchIndex(x, -1))'),
            ('replace', 'replace(re, x, "#").lengthBytes()', 'len(re.ReplaceAllString(x, "#"))'),
            ('replaceAll', 'replaceAll(re, x, "#").lengthBytes()', 'len(re.ReplaceAllString(x, "#"))'),
            ('split', 'split(re, x).length()', 'len(re.Split(x, -1))')]] + [
         C('compile', block('var c = 0', 'range(0, n / 10 + 1).for(i =>', '  val r = compile("a${i}[0-9]+")', '  if r is Error then c = c else c = c + 1', ')', 'return c'), block('c := 0', 'for i := range n/10 + 1 { regexp.MustCompile("a" + strconv.Itoa(i) + "[0-9]+"); c++ }', 'return c')),
         C('matches', block('var c = 0', 'words.for(x =>', '  val r = matches("qty [0-9]+", x)', '  c = c + (if r == true then 1 else 0)', ')', 'return c'), block('c := 0', 'for _, x := range words { ok, _ := regexp.MatchString("qty [0-9]+", x); c += b2i(ok) }', 'return c'))],
        [], ['regexp'])

    add('path', ['path basename dirname extname stem isAbsolute normalize resolve join split relative', ITER, ARR, STR], [],
        ['val paths = ints.map(i => "/home/user/project/src/./../lib/module_${i}.test.lin")', 'val parts = ints.map(i => ["home", "user", "f${i}.txt"])'],
        ['paths := make([]string, n)', 'parts := make([][]string, n)', 'for i := range n { paths[i] = "/home/user/project/src/./../lib/module_" + strconv.Itoa(i) + ".test.lin"; parts[i] = []string{"home", "user", "f" + strconv.Itoa(i) + ".txt"} }'],
        [per('basename', 'paths', 'basename(x).lengthBytes()', 'len(path.Base(x))'), per('dirname', 'paths', 'dirname(x).lengthBytes()', 'len(path.Dir(x))'),
         per('extname', 'paths', 'extname(x).lengthBytes()', 'len(path.Ext(x))'), per('stem', 'paths', 'stem(x).lengthBytes()', 'len(strings.TrimSuffix(path.Base(x), path.Ext(x)))'),
         per('isAbsolute', 'paths', 'if isAbsolute(x) then 1 else 0', 'b2i(path.IsAbs(x))'), per('normalize', 'paths', 'normalize(x).lengthBytes()', 'len(path.Clean(x))'),
         per('resolve', 'paths', 'resolve(x).lengthBytes()', 'len(path.Clean(x))'), per('join', 'parts', 'join(x).lengthBytes()', 'len(path.Join(x...))'),
         per('split', 'paths', 'split(x).length()', 'len(strings.Split(x, "/"))'), per('relative', 'paths', 'relative("/home/user", x).lengthBytes()', 'len(strings.TrimPrefix(x, "/home/user/"))')],
        [], ['path', 'strings'])

    add('random', ['random seed nextInt float randInt boolean choice shuffle sample next int real flip pick shuffled', ITER, ARR, NUM], [],
        ['val rng = seed(toUInt64(wide(7)))', 'val xs = range(0, 100).map(i => i)'], ['rng := rand.New(rand.NewPCG(7, 7))', 'xs := make([]int32, 100)', 'for i := range xs { xs[i] = int32(i) }', '_, _ = rng, xs'],
        [per('nextInt', 'ints', 'nextInt(rng)["value"]', 'int(rng.Int32())'), per('float', 'ints', 'toInt32(float(rng)["value"])', 'int(rng.Float64())'),
         per('randInt', 'ints', 'randInt(rng, 0, 100)["value"]', 'int(rng.IntN(100))'), per('boolean', 'ints', 'if boolean(rng)["value"] then 1 else 0', 'b2i(rng.IntN(2) == 0)'),
         C('choice', block('var c = 0', 'ints.for(_ =>', '  val v = choice(rng, xs)["value"]', '  c = c + (if v != null then v else 0)', ')', 'return c'), block('c := 0', 'for range ints { c += int(xs[rng.IntN(len(xs))]) }', 'return c')),
         per('shuffle-100', 'ints', 'shuffle(rng, xs)["value"].length()', 'shuffled(rng, xs)'), per('sample-5', 'ints', 'sample(rng, xs, 5)["value"].length()', 'sampled(rng, xs)'),
         per('next', 'ints', 'if next() > 0 then 1 else 0', 'b2i(rand.Int32() > 0)'), per('int', 'ints', 'int(0, 100)', 'rand.IntN(100)'), per('real', 'ints', 'toInt32(real())', 'int(rand.Float64())'),
         per('flip', 'ints', 'if flip() then 1 else 0', 'b2i(rand.IntN(2) == 0)'),
         C('pick', block('var c = 0', 'ints.for(_ =>', '  val v = pick(xs)', '  c = c + (if v != null then v else 0)', ')', 'return c'), block('c := 0', 'for range ints { c += int(xs[rand.IntN(len(xs))]) }', 'return c')),
         per('shuffled-100', 'ints', 'shuffled(xs).length()', 'shuffled(rng, xs)')],
        ['func shuffled(r *rand.Rand, xs []int32) int { c := slices.Clone(xs); r.Shuffle(len(c), func(i, j int) { c[i], c[j] = c[j], c[i] }); return len(c) }', 'func sampled(r *rand.Rand, xs []int32) int { c := slices.Clone(xs); for i := range 5 { j := i + r.IntN(len(c)-i); c[i], c[j] = c[j], c[i] }; return len(c[:5]) }'],
        ['math/rand/v2', 'slices'])

    add('parse', ['number', ITER, ARR, STR], [],
        ['val small = ints.map(i => toString(i % 100))', 'val nums = ints.map(i => toString(i))', 'val fnums = ints.map(i => "${i}.5")'],
        ['small, nums, fnums := make([]string, n), make([]string, n), make([]string, n)', 'for i := range n { small[i] = strconv.Itoa(i % 100); nums[i] = strconv.Itoa(i); fnums[i] = nums[i] + ".5" }'],
        [per('parseUInt8', 'small', 'toInt32(toInt64(parseUInt8(x)))', 'int(uatoi(x, 8))'), per('parseUInt16', 'small', 'toInt32(toInt64(parseUInt16(x)))', 'int(uatoi(x, 16))'),
         per('parseUInt64', 'nums', 'toInt32(toInt64(parseUInt64(x)))', 'int(uatoi(x, 64))'), per('parseFloat32', 'fnums', 'if parseFloat32(x) > toFloat32(0.0) then 1 else 0', 'b2i(atof(x, 32) > 0)'),
         per('tryParseUInt8', 'small', 'if tryParseUInt8(x) == null then 0 else 1', 'b2i(uatoi(x, 8) >= 0)'), per('tryParseUInt32', 'nums', 'if tryParseUInt32(x) == null then 0 else 1', 'b2i(uatoi(x, 32) >= 0)'),
         per('tryParseFloat32', 'fnums', 'if tryParseFloat32(x) == null then 0 else 1', 'b2i(atof(x, 32) >= 0)')],
        ['func uatoi(s string, b int) uint64 { v, _ := strconv.ParseUint(s, 10, b); return v }', 'func atof(s string, b int) float64 { v, _ := strconv.ParseFloat(s, b); return v }'], [])

    add('datetime2', ['datetime atTime atStartOfDay offsetOf toInstant atOffset nowAt millis days hours minutes plus minus toMillis toMinutes toHours minusDuration isAfter toIsoTime toIsoOffset parseIsoTime parseIsoOffset fromTimestamp dateOf timeOf fromEpochDay withOffset toSeconds', ITER, ARR, NUM, STR], [],
        ['val stamps = ints.map(i => 1700000000000 + wide(i) * 3600000)', 'val dates = ints.map(i => fromEpochDay(19000 + wide(i) % 2000))', 'val dts = stamps.map(x => fromTimestamp(x))', 'val times = dts.map(d => timeOf(d))',
         'val odts = dts.map(d => withOffset(d, 60))', 'val timestrs = times.map(t => toIsoTime(t))', 'val offs = ints.map(i => if i % 2 == 0 then "+01:00" else "-05:30")'],
        ['stamps, dates, dts := make([]int64, n), make([]time.Time, n), make([]time.Time, n)', 'timestrs, offs := make([]string, n), make([]string, n)',
         'for i := range n { stamps[i] = 1700000000000 + int64(i)*3600000; dates[i] = time.Unix(int64(19000+i%2000)*86400, 0).UTC(); dts[i] = time.UnixMilli(stamps[i]).UTC(); timestrs[i] = dts[i].Format("15:04:05.000"); offs[i] = "+01:00"; if i%2 != 0 { offs[i] = "-05:30" } }', 'times, odts := dts, make([]time.Time, n)', 'for i := range n { odts[i] = dts[i].In(time.FixedZone("a", 3600)) }', '_, _ = times, odts'],
        [per('atTime', 'ints', 'atTime(dates[x], times[x])["hour"].toInt32()', 'time.Date(dates[x].Year(), dates[x].Month(), dates[x].Day(), dts[x].Hour(), dts[x].Minute(), dts[x].Second(), 0, time.UTC).Hour()'),
         per('atStartOfDay', 'dates', 'atStartOfDay(x)["day"].toInt32()', 'time.Date(x.Year(), x.Month(), x.Day(), 0, 0, 0, 0, time.UTC).Day()'),
         per('offsetOf', 'odts', 'offsetOf(x).toInt32()', 'offset(x.In(z1))'),
         per('toInstant', 'odts', 'if toInstant(x) > 0 then 1 else 0', 'b2i(x.UnixMilli() > 0)'),
         per('atOffset', 'stamps', 'atOffset(x, 60)["day"].toInt32()', 'time.UnixMilli(x).In(z1).Day()'),
         per('nowAt', 'ints', 'if nowAt(60)["year"] > 0 then 1 else 0', 'b2i(time.Now().In(z1).Year() > 0)'),
         per('duration-ctors', 'ints', 'toMillis(minus(days(wide(x)), millis(5))).toInt32()', 'int((time.Duration(x)*24*time.Hour - 5*time.Millisecond).Milliseconds())'),
         per('toMinutes+toHours', 'ints', 'toHours(hours(wide(x))).toInt32() + toMinutes(minutes(wide(x))).toInt32()', 'int((time.Duration(x)*time.Hour).Hours()) + int((time.Duration(x)*time.Minute).Minutes())'),
         per('minusDuration', 'dts', 'minusDuration(x, hours(30))["day"].toInt32()', 'x.Add(-30 * time.Hour).Day()'),
         per('isAfter', 'dts', 'if isAfter(x, dts[0]) then 1 else 0', 'b2i(x.After(dts[0]))'),
         per('toIsoTime', 'times', 'toIsoTime(x).lengthBytes()', 'len(dts[0].Format("15:04:05.000"))'),
         per('toIsoOffset', 'ints', 'toIsoOffset(wide(x % 900 - 450)).lengthBytes()', 'len(dts[0].In(z1).Format("Z07:00"))'),
         perr('parseIsoTime', 'timestrs', 'parseIsoTime(x)', '1', 'b2i(parses("15:04:05.000", x))'),
         perr('parseIsoOffset', 'offs', 'parseIsoOffset(x)', '1', 'b2i(parses("Z07:00", x))')],
        ['func parses(l, s string) bool { _, e := time.Parse(l, s); return e == nil }', 'var z1 = time.FixedZone("a", 3600)', 'func offset(t time.Time) int { _, o := t.Zone(); return o / 60 }'], [])

    add('bignum', ['bignum bigInt parseBigInt add sub mul div mod pow modPow neg abs cmp eq lt toString toInt64 toFloat64 sign', ITER, ARR, 'number toInt32', 'string lengthBytes'], [],
        ['val bigs = ints.map(i => bigInt(wide(i + 1)))', 'val big = mul(bigInt(1000000007), bigInt(998244353))', 'val strs = bigs.map(b => "123456789012345678901234567890")'],
        ['bigs := make([]*big.Int, n)', 'for i := range n { bigs[i] = big.NewInt(int64(i + 1)) }', 'bg := new(big.Int).Mul(big.NewInt(1000000007), big.NewInt(998244353))', 'strs := make([]string, n)', 'for i := range n { strs[i] = "123456789012345678901234567890" }', '_ = bg'],
        [per('bigInt', 'ints', 'sign(bigInt(wide(x)))', 'big.NewInt(int64(x)).Sign()'), per('add', 'bigs', 'sign(add(x, big))', 'new(big.Int).Add(x, bg).Sign()'),
         per('mul', 'bigs', 'sign(mul(x, big))', 'new(big.Int).Mul(x, bg).Sign()'), perr('div', 'bigs', 'div(big, x)', '1', 'new(big.Int).Quo(bg, x).Sign()'),
         perr('mod', 'bigs', 'mod(big, x)', '1', 'new(big.Int).Rem(bg, x).Sign()'), per('cmp', 'bigs', 'cmp(x, big)', 'x.Cmp(bg)'), per('eq', 'bigs', 'if eq(x, big) then 1 else 0', 'b2i(x.Cmp(bg) == 0)'),
         per('toString', 'bigs', 'toString(x).lengthBytes()', 'len(x.String())'), perr('parseBigInt', 'strs', 'parseBigInt(x)', '1', 'bparse(x)'),
         perr('toInt64', 'bigs', 'toInt64(x)', '1', 'b2i(x.Int64() > 0)')],
        ['func bparse(s string) int { v, _ := new(big.Int).SetString(s, 10); return v.Sign() }'], ['math/big'])

    add('decimal', ['decimal decimal fromInt fromFloat add sub mul div cmp eq round toString toInt64 toFloat64', ITER, ARR, 'number toInt32 toFloat64', 'string lengthBytes'], [],
        ['val decs = ints.map(i => fromInt(wide(i + 1)))', 'val step = fromFloat(1.25)', 'val strs = ints.map(i => "${i}.25")'], [],
        [C(name, block('var c = 0', f'{lst}.for(x => c = c + ({lin}))', 'return c'), 'return 0') for name, lst, lin in [
            ('fromInt', 'ints', 'cmp(fromInt(wide(x)), step)'), ('add', 'decs', 'cmp(add(x, step), step)'), ('mul', 'decs', 'cmp(mul(x, step), step)'),
            ('round', 'decs', 'cmp(round(x, 2, 1), step)'), ('toString', 'decs', 'toString(x).lengthBytes()'), ('toFloat64', 'decs', 'toInt32(toFloat64(x))'), ('cmp', 'decs', 'cmp(x, step)')]] + [
         C('parse', block('var c = 0', 'strs.for(x =>', '  val r = decimal(x)', '  c = c + (if r is Error then 0 else 1)', ')', 'return c'), 'return 0'),
         C('div', block('var c = 0', 'decs.for(x =>', '  val r = div(x, step, 10, 1)', '  c = c + (if r is Error then 0 else 1)', ')', 'return c'), 'return 0')],
        [], [])

    add('json', ['json toJson toJsonString fromJson', 'jq jq jqFirst', 'csv parse parseWithHeader stringify stringifyRecords', ITER, ARR, STR, 'object keys'], ['type P = { "id": Int32, "name": String, "tags": String[] }'],
        ['val recs: P[] = ints.map(i => { "id": i, "name": "s${i}", "tags": ["a", "b"] })', 'val anys: AnyVal[] = recs.map(r => r)', 'val rows = ints.map(i => ["${i}", "name", "x,y"])', 'val csvText = stringify(rows)',
         'val line = "1,name,\\"x,y\\""'],
        ['recs := make([]P, n)', 'rows := make([][]string, n)', 'for i := range n { recs[i] = P{i, "s" + strconv.Itoa(i), []string{"a", "b"}}; rows[i] = []string{strconv.Itoa(i), "name", "x,y"} }', 'var cb bytes.Buffer', 'csv.NewWriter(&cb).WriteAll(rows)', 'csvText := cb.String()'],
        [per('toJson', 'recs', 'toJson(x).lengthBytes()', 'jlen(x)'), per('toJsonString', 'recs', 'toJsonString(x["name"]).lengthBytes()', 'jlen(x.Name)'),
         C('fromJson', block('var c = 0', 'anys.for(x =>', '  val r = P.fromJson(x)', '  c = c + (if r is Error then 0 else 1)', ')', 'return c'), block('c := 0', 'for _, x := range recs { var p P; b, _ := json.Marshal(x); if json.Unmarshal(b, &p) == nil { c++ } }', 'return c')),
         C('jqFirst', block('var c = 0', 'anys.for(x =>', '  val r = jqFirst(x, ".name")', '  c = c + (if r is Error then 0 else 1)', ')', 'return c'), block('c := 0', 'for _, x := range recs { c += b2i(x.Name != "") }', 'return c')),
         C('csv-parse', block('val r = parse(csvText)', 'return if r is Error then 0 else r.length()'), block('r, _ := csv.NewReader(strings.NewReader(csvText)).ReadAll()', 'return len(r)')),
         C('csv-parseWithHeader', block('val r = parseWithHeader(csvText)', 'return if r is Error then 0 else r.length()'), block('r, _ := csv.NewReader(strings.NewReader(csvText)).ReadAll()', 'h := r[0]', 'out := []map[string]string{}', 'for _, row := range r[1:] { m := map[string]string{}; for i, k := range h { m[k] = row[i] }; out = append(out, m) }', 'return len(out)')),
         C('csv-parse-line', block('var c = 0', 'ints.for(_ =>', '  val r = parse(line)', '  c = c + (if r is Error then 0 else r.length())', ')', 'return c'), block('c := 0', 'for range ints { r, _ := csv.NewReader(strings.NewReader("1,name,\\"x,y\\"")).ReadAll(); c += len(r) }', 'return c')),
         C('csv-stringify', 'stringify(rows).lengthBytes()', block('var b bytes.Buffer', 'csv.NewWriter(&b).WriteAll(rows)', 'return b.Len()'))],
        ['type P struct {\n\tId int `json:"id"`\n\tName string `json:"name"`\n\tTags []string `json:"tags"`\n}', 'func jlen(v any) int { b, _ := json.Marshal(v); return len(string(b)) }'],
        ['bytes', 'encoding/csv', 'encoding/json', 'strings'])

    add('yaml', ['yaml parse stringify', ITER, ARR, STR], [],
        ['val recs: AnyVal[] = ints.map(i => { "id": i, "name": "s${i}", "tags": ["a", "b"] })', 'val texts = recs.map(r => stringify(r))'], [],
        [C('yaml-parse', block('var c = 0', 'texts.for(x =>', '  val r = parse(x)', '  c = c + (if r is Error then 0 else 1)', ')', 'return c'), 'return 0'),
         C('yaml-stringify', block('var c = 0', 'recs.for(x => c = c + stringify(x).lengthBytes())', 'return c'), 'return 0')],
        [], [])

    add('stream', ['stream readStream lines chunks collect drain readText', 'fs writeFile', 'iter for range while map filter reduce', ARR, STR], [],
        ['val path = "lin-stdlib-survey-${n}.txt"', 'var text = ""', 'ints.for(i => text = "${text}line number ${i}\\n")', 'writeFile(path, text)'],
        ['path := "lin-stdlib-survey-go-" + strconv.Itoa(n) + ".txt"', 'var sb strings.Builder', 'for i := range n { sb.WriteString("line number " + strconv.Itoa(i) + "\\n") }', 'os.WriteFile(path, []byte(sb.String()), 0o644)'],
        [C('lines', block('val r = readStream(path).lines().reduce(0, (a, l) => a + l.lengthBytes())', 'return if r is Error then 0 else r'), 'return scan(path, func(l string) int { return len(l) })'),
         C('lines-map-filter', block('val r = readStream(path).lines().map(l => l.lengthBytes()).filter(k => k > 3).reduce(0, (a, k) => a + k)', 'return if r is Error then 0 else r'), 'return scan(path, func(l string) int { if len(l) > 3 { return len(l) }; return 0 })'),
         C('lines-collect', block('val r = readStream(path).lines().collect()', 'return if r is Error then 0 else r.length()'), block('b, _ := os.ReadFile(path)', 'return len(strings.Split(string(b), "\\n"))')),
         C('chunks', block('val r = readStream(path).chunks(4096).reduce(0, (a, c) => a + c.length())', 'return if r is Error then 0 else r'), block('b, _ := os.ReadFile(path)', 'return len(b)')),
         C('readText', block('val r = readStream(path).readText()', 'return if r is Error then 0 else r.lengthBytes()'), block('b, _ := os.ReadFile(path)', 'return len(string(b))'))],
        ['func scan(p string, f func(string) int) int { h, _ := os.Open(p); defer h.Close(); s := bufio.NewScanner(h); c := 0; for s.Scan() { c += f(s.Text()) }; return c }'], ['bufio', 'strings'])

    add('misc', ['math asin acos', 'object isError isOk isNull unwrapOr', ITER, 'array length arrayAllocate', NUM], [],
        ['val floats = ints.map(i => i.toFloat64() / n.toFloat64())', 'val opts: (Int32 | Null)[] = ints.map(i => if i % 3 == 0 then null else i)'],
        ['floats := make([]float64, n)', 'for i := range floats { floats[i] = float64(i) / float64(n) }', 'opts := make([]*int32, n)', 'for i := range opts { if i%3 != 0 { opts[i] = &ints[i] } }'],
        [per('asin', 'floats', 'toInt32(asin(x))', 'int(math.Asin(x))'), per('acos', 'floats', 'toInt32(acos(x))', 'int(math.Acos(x))'),
         per('isError', 'opts', 'if isError(x) then 1 else 0', 'b2i(x == nil)'), per('isOk', 'opts', 'if isOk(x) then 1 else 0', 'b2i(x != nil)'),
         per('isNull', 'opts', 'if isNull(x) then 1 else 0', 'b2i(x == nil)'), per('unwrapOr', 'opts', 'unwrapOr(x, 7)', 'int(or(x, 7))'),
         per('arrayAllocate', 'ints', 'length(arrayAllocate(8))', 'len(make([]any, 8))')],
        ['func or(p *int32, d int32) int32 { if p == nil { return d }; return *p }'], ['math'])
