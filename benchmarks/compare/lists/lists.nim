# lists.nim — everyday list and iteration operations over numbers, strings and records,
# and in-place edits of lists.
# Prints "RESULT=<int>". See lists.lin for the definition.
import std/[algorithm, math, sequtils, sets, strutils, tables]

const
  Reps = 570
  Shorts = 1000
  Numbers = 5000
  Words = 2000
  Rounds = 88
  Particles = 50000
  Products = 20000
  ShortRecordLists = 1000
  EditReps = 100
  Edits = 4
  Sorted = 1000
  Queue = 3000
  Syllables = ["ka", "lo", "mi", "ne", "ru", "sa", "ti", "vo"]

type
  Particle = object
    id, x, y, weight, score: int32
    alive: bool
  Product = object
    id: int32
    name, category: string
    price, stock: int32

var state: int64 = 4321

proc draw(bound: int32): int32 =
  state = (state * 16807) mod 2147483647
  int32(state mod bound)

proc word(): string =
  let a = Syllables[draw(8)]
  let b = Syllables[draw(8)]
  let c = Syllables[draw(8)]
  a & b & c

proc mix(h: int64, v: int32): int64 =
  (h * 31 + v) mod 1000000007

proc unique[T](xs: openArray[T]): seq[T] =
  var seen = initHashSet[T]()
  for x in xs:
    if not seen.containsOrIncl(x):
      result.add x

# Short lists

proc shortChain(xs: seq[int32], salt: int32): int32 =
  let mapped = xs.mapIt(it * 3 + salt)
  for x in mapped.filterIt(it mod 4 != 0):
    result += x

proc shortSearch(xs: seq[int32], salt: int32): int32 =
  let anyLow = int32(xs.anyIt((it + salt) mod 1000 < 100))
  let allLow = int32(xs.allIt((it + salt) mod 1000 < 900))
  var first = 1000'i32
  for x in xs:
    if (x + salt) mod 7 == 0:
      first = x
      break
  anyLow + allLow * 2 + first * 4

proc shortIndexed(xs: seq[int32], salt: int32): int32 =
  let kept = xs.filterIt((it + salt) mod 2 == 0)
  for i, x in kept:
    result += x * int32(i + 1)

proc shortRotate(xs: seq[int32], salt: int32): int32 =
  let cut = salt mod xs.len
  var rotated = concat(xs[cut .. ^1], xs[0 ..< cut])
  rotated.reverse()
  for i, x in rotated:
    result += x * int32(i + 1)

proc shortLookup(xs: seq[int32], salt: int32): int32 =
  let present = int32(xs.find(xs[salt mod xs.len]))
  let absent = if salt in xs: 100'i32 else: 0'i32
  present + absent

proc shortStats(xs: seq[int32], salt: int32): int32 =
  let part = xs[salt mod 4 .. ^1]
  min(part) + max(part) * 1000 + sum(part)

proc shortZip(xs: seq[int32], salt: int32): int32 =
  for (a, b) in zip(xs, xs.reversed()):
    result += (a * b + salt) mod 1000

# Medium number lists

proc refresh(base: seq[int32], salt: int32): seq[int32] =
  result = newSeq[int32](base.len)
  for i in 0 ..< base.len:
    result[i] = (base[i] * 7 + salt + int32(i)) mod 10000

proc chain(xs: seq[int32], salt: int32): int32 =
  for x in xs:
    let y = x + salt
    if y mod 3 == 0:
      result = (result + y) mod 1000003

proc filterIndexed(xs: seq[int32], salt: int32): int32 =
  let kept = xs.filterIt((it + salt) mod 5 < 3)
  for i, x in kept:
    result += (x + int32(i)) mod 1000

proc forIndexed(xs: seq[int32], salt: int32): int32 =
  for i, x in xs:
    result = (result + x * int32(i mod 7 + 1) + salt) mod 1000003

proc search(xs: seq[int32], salt: int32): int32 =
  for k in 0'i32 ..< 8'i32:
    let stop = (salt * 37 + k * 631) mod xs.len
    var value = 0'i32
    for i, x in xs:
      if i >= stop and x mod 2 == 0:
        value = x
        break
    let anyBig = int32(xs.anyIt(it > 9990 - k * 10))
    let allSmall = int32(xs.allIt(it < 9000 + salt + k * 100))
    result += value + anyBig * 3 + allSmall * 5
  let none = int32(xs.anyIt(it < 0))
  let all = int32(xs.allIt(it >= 0))
  result += none * 7 + all * 11

proc stats(xs: seq[int32]): int32 =
  sum(xs) + min(xs) * 3 + max(xs) * 5

proc sortNumbers(xs: seq[int32], salt: int32): int32 =
  let off = salt mod 100
  let sorted = xs[off ..< off + 1000].sortedByIt((it * 13 + salt) mod 10007)
  sorted[0] + sorted[500] * 3 + sorted[999] * 7

proc distinctNumbers(xs: seq[int32], salt: int32): int32 =
  let kept = unique(xs.mapIt(it mod (500 + salt)))
  int32(kept.len) * 10000 + kept[^1]

proc zipNumbers(a, b: seq[int32]): int32 =
  for i in 0 ..< min(a.len, b.len):
    result += (a[i] + b[i] * 3) mod 1000

proc windows(xs: seq[int32], salt: int32): int32 =
  let length = 1000 + salt mod 100
  for i in 0 .. length - 8:
    result += xs[i] + xs[i + 7] * 3
  let size = int(8 + salt mod 9)
  for start in countup(0, xs.len - 1, size):
    result += sum(xs.toOpenArray(start, min(start + size, xs.len) - 1)) mod 1000

proc rearrange(a, b: seq[int32], salt: int32): int32 =
  let cut = salt * 4 mod a.len
  let joined = concat(a[cut .. ^1], b[0 ..< cut])
  let back = joined.reversed()
  let middle = back[1000 ..< 3000]
  middle[salt] + back[0] * 3 + int32(joined.len) * 7

proc lookup(xs: seq[int32], salt: int32): int32 =
  for k in 0'i32 ..< 16'i32:
    let target = if k mod 2 == 0: xs[(salt * 53 + k * 311) mod xs.len] else: 10000 + k
    result += int32(xs.find(target)) + 1

# Strings

proc joinWords(ws: seq[string], salt: int32): int32 =
  var parts: seq[string]
  for i, w in ws:
    if (i + salt) mod 3 != 0:
      parts.add w & "-" & $salt
  let line = parts.join(",")
  int32(line.len) * 100 + int32(line[salt * 7 mod line.len])

proc sortWords(ws: seq[string], salt: int32): int32 =
  var sorted = unique(ws.toOpenArray(salt, salt + 499))
  sorted.sort()
  int32(sorted.len) * 1000 + int32(sorted[salt mod sorted.len][0]) + int32(sorted[^1][2])

proc searchWords(ws: seq[string], salt: int32): int32 =
  for k in 0'i32 ..< 8'i32:
    let target = ws[(salt * 29 + k * 233) mod ws.len]
    let prefix = $(ord(target[0]) mod 10)
    result += int32(ws.find(target))
    var size = 0'i32
    for i, w in ws:
      if i > k * 200 and w.startsWith(Syllables[(salt + k) mod 8]):
        size = int32(w.len)
        break
    let digits = int32(ws.anyIt(prefix in it))
    let long = int32(ws.allIt(it.len == 6))
    result += size + digits * 3 + long * 5

proc expandWords(ws: seq[string], salt: int32): int32 =
  var expanded: seq[string]
  for i, w in ws:
    expanded.add w
    if (i + salt) mod 4 == 0:
      expanded.add w & "s"
  for i, w in expanded:
    result = (result + int32(w.len) * int32(i mod 5 + 1)) mod 1000003

# Records

proc buildParticles(rows: seq[Particle], salt: int32): seq[Particle] =
  result = newSeq[Particle](rows.len)
  for i, p in rows:
    result[i] = Particle(id: int32(i), x: (p.x + salt) mod 10000, y: p.y, weight: p.weight,
                         score: 0, alive: (int32(i) + salt) mod 7 != 0)

proc sumX(rows: seq[Particle], salt: int32): int32 =
  result = salt
  for p in rows:
    result = (result + p.x) mod 1000003

proc weighted(rows: seq[Particle], salt: int32): int32 =
  for p in rows:
    if p.alive:
      result = (result + p.x * p.weight + p.y + salt) mod 1000003

proc extremes(rows: seq[Particle], salt: int32): int32 =
  var low = rows[0]
  var high = rows[0]
  for p in rows:
    if (p.x + salt) mod 10000 * 100000 + p.id < (low.x + salt) mod 10000 * 100000 + low.id:
      low = p
    if p.weight * 100000 + p.id > high.weight * 100000 + high.id:
      high = p
  low.id + high.id * 3

proc totalWeight(rows: seq[Particle]): int32 =
  for p in rows:
    result += p.weight
  result += int32(rows.len)

proc selected(rows: seq[Particle], salt: int32): int32 =
  totalWeight(rows.filterIt(it.alive and it.x > salt * 5))

proc searchParticles(rows: seq[Particle], salt: int32): int32 =
  for k in 0'i32 ..< 4'i32:
    let wanted = (salt * 41 + k * 12503) mod int32(rows.len)
    var x = 0'i32
    for p in rows:
      if p.id == wanted:
        x = p.x
        break
    let heavy = int32(rows.anyIt(it.weight > 98 and it.x > 9000 + k * 200 + salt mod 100))
    let inRange = int32(rows.allIt(it.x < 9999 - k and it.weight > 0))
    result += x + heavy * 3 + inRange * 5

proc sortParticles(rows: seq[Particle], salt: int32): int32 =
  let off = salt * 7 mod (rows.len - 2000)
  let sorted = rows[off ..< off + 2000].sortedByIt(it.x * 100000 + it.id)
  for i in 0 ..< 50:
    result = (result + sorted[i].id * int32(i + 1)) mod 1000003

proc moved(rows: seq[Particle], salt: int32): int32 =
  let swapped = rows[0 ..< 5000].mapIt(Particle(id: it.id, x: it.y, y: it.x,
    weight: it.weight + salt mod 10, score: it.score, alive: not it.alive))
  weighted(swapped, salt)

proc split(rows: seq[Particle], salt: int32): int32 =
  var parts: seq[Particle]
  for p in rows.toOpenArray(0, 4999):
    if p.alive:
      parts.add p
      parts.add Particle(id: p.id, x: p.x div 2, y: p.y, weight: 1, score: salt, alive: false)
  sumX(parts, salt) + int32(parts.len)

proc shortRecords(lists: seq[seq[Particle]], salt: int32): int32 =
  for rows in lists:
    var xw = 0'i32
    for p in rows:
      xw += p.x + p.weight
    var id = 1'i32
    for p in rows:
      if (p.x + salt) mod 5 == 0:
        id = p.id
        break
    let kept = rows.filterIt(it.alive)
    result = (result + xw + id + int32(kept.len) * 7) mod 1000003

proc update(rows: var seq[Particle], salt: int32) =
  for p in rows.mitems:
    p.score = (p.score + p.x + salt) mod 100000

proc sumScore(rows: seq[Particle]): int32 =
  for p in rows:
    result = (result + p.score) mod 1000003

proc stockValue(rows: seq[Product], salt: int32): int32 =
  for p in rows:
    result = (result + p.price * p.stock + salt) mod 1000003

proc searchProducts(rows: seq[Product], salt: int32): int32 =
  let wanted = rows[salt * 17 mod rows.len].name
  var id = 0'i32
  for p in rows:
    if p.name == wanted:
      id = p.id
      break
  let cheap = int32(rows.anyIt(it.price < salt mod 3))
  let named = int32(rows.allIt(it.name.len == 6))
  id + cheap * 3 + named * 5

proc byCategory(rows: seq[Product], salt: int32): int32 =
  var groups = initTable[string, seq[Product]]()
  for p in rows:
    groups.mgetOrPut(p.category, @[]).add p
  for group in groups.values:
    result += int32(group.len) + stockValue(group, salt) mod 10007

proc labels(rows: seq[Product], salt: int32): int32 =
  var picked: seq[string]
  for i, p in rows:
    if (i + salt) mod 20 == 0:
      picked.add $picked.len & ":" & p.name
  let text = picked.join(";")
  int32(text.len) * 100 + int32(text[salt mod text.len])

# Stacks, edits by index and queues

proc brackets(xs: seq[int32], salt: int32): int32 =
  var open: seq[int32]
  var matched, unmatched = 0'i32
  for x in xs:
    let token = (x + salt) mod 6
    if token < 3:
      open.add token
    elif open.len > 0 and open.pop() == token - 3:
      inc matched
    else:
      inc unmatched
  matched * 10000 + int32(open.len) * 100 + unmatched

proc undo(xs: seq[int32], salt: int32): int32 =
  var history: seq[int32]
  var total = 0'i32
  for x in xs:
    if (x + salt) mod 4 == 0:
      if history.len > 0:
        total -= history.pop()
    else:
      history.add x
      total += x
  let top = if history.len > 0: history.pop() else: 0'i32
  (total + top * 7 + int32(history.len)) mod 1000003

# Removes and reinserts Edits items by index, then drops one.
template editList(work, salt: untyped, bump: untyped) =
  for k {.inject.} in 0 ..< Edits:
    let i = (salt + k * 5) mod work.len
    var item {.inject.} = work[i]
    work.delete(i)
    work.insert(bump, (salt * 3 + k * 7) mod work.len)
  work.delete(salt mod work.len)

proc editNumbers(xs: seq[int32], salt: int32): int32 =
  var work = xs
  editList(work, int(salt), item + int32(k))
  work[0] + work[salt mod work.len] * 3 + work[work.len div 2] * 7

proc editWords(ws: seq[string], salt: int32): int32 =
  var work = ws
  editList(work, int(salt), item)
  int32(work[0][1]) + int32(work[salt mod work.len][3]) * 128 + int32(work[work.len div 2][5]) * 16384

proc editParticles(rows: seq[Particle], salt: int32): int32 =
  var work = rows
  editList(work, int(salt), item)
  let at = salt mod work.len
  (work[0].id + work[at].x * 3 + work[work.len div 2].id * 7) mod 1000003

proc sortedInsert(xs: seq[int32], salt: int32): int32 =
  var ordered: seq[int32]
  for i in 0 ..< Sorted:
    let item = (xs[i] * 7 + salt + int32(i)) mod 10000
    ordered.insert(item, ordered.lowerBound(item))
  ordered[0] + ordered[Sorted div 2] * 3 + ordered[salt mod Sorted] * 7 + ordered[Sorted - 1] * 11

proc drain(xs: seq[int32], salt: int32): int32 =
  var queue = xs[salt ..< salt + Queue]
  for i in 0 ..< Queue:
    let item = queue[0]
    queue.delete(0)
    result = (result + item * int32(i mod 7 + 1)) mod 1000003

proc main() =
  var shorts = newSeq[seq[int32]](Shorts)
  for g in 0 ..< Shorts:
    shorts[g] = newSeq[int32](8 + draw(9))
    for i in 0 ..< shorts[g].len:
      shorts[g][i] = draw(1000)
  var numbers = newSeq[int32](Numbers)
  for i in 0 ..< Numbers:
    numbers[i] = draw(10000)
  var words = newSeq[string](Words)
  for i in 0 ..< Words:
    words[i] = word()
  var particles = newSeq[Particle](Particles)
  for i in 0 ..< Particles:
    let x = draw(10000)
    let y = draw(10000)
    let weight = draw(100) + 1
    let alive = draw(8) != 0
    particles[i] = Particle(id: int32(i), x: x, y: y, weight: weight, score: 0, alive: alive)
  let particlesByY = particles.sortedByIt(it.y * 100000 + it.id)
  var shortParticles = newSeq[seq[Particle]](ShortRecordLists)
  for g in 0 ..< ShortRecordLists:
    shortParticles[g] = particlesByY[g * 37 ..< g * 37 + 8 + g mod 9]
  var products = newSeq[Product](Products)
  for i in 0 ..< Products:
    let name = word()
    let category = "c" & $draw(32)
    let price = draw(10000)
    let stock = draw(100)
    products[i] = Product(id: int32(i), name: name, category: category, price: price, stock: stock)
  let productsByPrice = products.sortedByIt(it.price * 100000 + it.id)

  var check: int64 = 0
  let folds = [shortChain, shortSearch, shortIndexed, shortRotate, shortLookup, shortStats, shortZip]
  for r in 0 ..< Reps:
    let salt = draw(1000)

    for f in folds:
      for xs in shorts:
        check = mix(check, f(xs, salt))
    var heads: seq[int32]
    for xs in shorts:
      heads.add xs.toOpenArray(0, 2)
    check = mix(check, sum(heads.mapIt(it + salt)))

    let fresh = refresh(numbers, salt)
    check = mix(check, chain(fresh, salt))
    check = mix(check, filterIndexed(fresh, salt))
    check = mix(check, forIndexed(fresh, salt))
    check = mix(check, search(fresh, salt))
    check = mix(check, stats(fresh))
    check = mix(check, sortNumbers(fresh, salt))
    check = mix(check, distinctNumbers(fresh, salt))
    check = mix(check, zipNumbers(fresh, numbers))
    check = mix(check, windows(fresh, salt))
    check = mix(check, rearrange(fresh, numbers, salt))
    check = mix(check, lookup(fresh, salt))

    check = mix(check, joinWords(words, salt))
    check = mix(check, sortWords(words, salt))
    check = mix(check, searchWords(words, salt))
    check = mix(check, expandWords(words, salt))

  for r in 0 ..< Rounds:
    let salt = draw(1000)

    let built = buildParticles(particles, salt)
    check = mix(check, sumX(built, salt))
    check = mix(check, sumX(particles, salt))
    check = mix(check, sumX(particlesByY, salt))
    check = mix(check, weighted(particles, salt))
    check = mix(check, weighted(particlesByY, salt))
    check = mix(check, extremes(particles, salt))
    check = mix(check, selected(particles, salt))
    check = mix(check, selected(particlesByY, salt))
    check = mix(check, searchParticles(particles, salt))
    check = mix(check, sortParticles(particles, salt))
    check = mix(check, moved(particles, salt))
    check = mix(check, split(particlesByY, salt))
    check = mix(check, shortRecords(shortParticles, salt))
    update(particles, salt)
    check = mix(check, sumScore(particles))

    check = mix(check, stockValue(products, salt))
    check = mix(check, stockValue(productsByPrice, salt))
    check = mix(check, searchProducts(productsByPrice, salt))
    check = mix(check, byCategory(products, salt))
    check = mix(check, labels(productsByPrice, salt))

  var shortWords = newSeq[seq[string]](Shorts)
  for g in 0 ..< Shorts:
    shortWords[g] = words[g ..< g + 8 + g mod 9]
  for r in 0 ..< EditReps:
    let salt = draw(1000)

    for xs in shorts:
      check = mix(check, brackets(xs, salt))
    check = mix(check, undo(numbers, salt))
    for xs in shorts:
      check = mix(check, editNumbers(xs, salt))
    for ws in shortWords:
      check = mix(check, editWords(ws, salt))
    for rows in shortParticles:
      check = mix(check, editParticles(rows, salt))
    check = mix(check, sortedInsert(numbers, salt))
    check = mix(check, drain(numbers, salt))

  echo "RESULT=", check

main()
