# lists.py — everyday list and iteration operations over numbers, strings and records,
# and in-place edits of lists.
# Prints "RESULT=<int>". See lists.lin for the definition.
from bisect import insort
from collections import defaultdict
from dataclasses import dataclass
from itertools import islice

REPS = 570
SHORTS = 1000
NUMBERS = 5000
WORDS = 2000
ROUNDS = 88
PARTICLES = 50000
PRODUCTS = 20000
SHORT_RECORDS = 1000
EDIT_REPS = 100
EDITS = 4
SORTED = 1000
QUEUE = 3000
SYLLABLES = ["ka", "lo", "mi", "ne", "ru", "sa", "ti", "vo"]


@dataclass(slots=True)
class Particle:
    id: int
    x: int
    y: int
    weight: int
    score: int
    alive: bool


@dataclass(slots=True)
class Product:
    id: int
    name: str
    category: str
    price: int
    stock: int


state = 4321


def draw(bound):
    global state
    state = (state * 16807) % 2147483647
    return state % bound


def word():
    a = SYLLABLES[draw(8)]
    b = SYLLABLES[draw(8)]
    c = SYLLABLES[draw(8)]
    return a + b + c


def mix(h, v):
    return (h * 31 + v) % 1000000007


# Short lists

def short_chain(xs, salt):
    mapped = [x * 3 + salt for x in xs]
    return sum(x for x in mapped if x % 4 != 0)


def short_search(xs, salt):
    any_low = int(any((x + salt) % 1000 < 100 for x in xs))
    all_low = int(all((x + salt) % 1000 < 900 for x in xs))
    first = next((x for x in xs if (x + salt) % 7 == 0), 1000)
    return any_low + all_low * 2 + first * 4


def short_indexed(xs, salt):
    kept = [x for x in xs if (x + salt) % 2 == 0]
    return sum(x * i for i, x in enumerate(kept, 1))


def short_rotate(xs, salt):
    cut = salt % len(xs)
    rotated = (xs[cut:] + xs[:cut])[::-1]
    return sum(x * i for i, x in enumerate(rotated, 1))


def short_lookup(xs, salt):
    present = xs.index(xs[salt % len(xs)])
    absent = 100 if salt in xs else 0
    return present + absent


def short_stats(xs, salt):
    part = xs[salt % 4:]
    return min(part) + max(part) * 1000 + sum(part)


def short_zip(xs, salt):
    return sum((a * b + salt) % 1000 for a, b in zip(xs, reversed(xs)))


# Medium number lists

def refresh(base, salt):
    return [(b * 7 + salt + i) % 10000 for i, b in enumerate(base)]


def chain(xs, salt):
    acc = 0
    for x in (x + salt for x in xs):
        if x % 3 == 0:
            acc = (acc + x) % 1000003
    return acc


def filter_indexed(xs, salt):
    kept = [x for x in xs if (x + salt) % 5 < 3]
    return sum((x + i) % 1000 for i, x in enumerate(kept))


def for_indexed(xs, salt):
    acc = 0
    for i, x in enumerate(xs):
        acc = (acc + x * (i % 7 + 1) + salt) % 1000003
    return acc


def search(xs, salt):
    acc = 0
    for k in range(8):
        stop = (salt * 37 + k * 631) % len(xs)
        value = next((x for i, x in enumerate(xs) if i >= stop and x % 2 == 0), 0)
        any_big = int(any(x > 9990 - k * 10 for x in xs))
        all_small = int(all(x < 9000 + salt + k * 100 for x in xs))
        acc += value + any_big * 3 + all_small * 5
    none = int(any(x < 0 for x in xs))
    every = int(all(x >= 0 for x in xs))
    return acc + none * 7 + every * 11


def stats(xs):
    return sum(xs) + min(xs) * 3 + max(xs) * 5


def sort_numbers(xs, salt):
    off = salt % 100
    ordered = sorted(xs[off:off + 1000], key=lambda x: (x * 13 + salt) % 10007)
    return ordered[0] + ordered[500] * 3 + ordered[999] * 7


def distinct_numbers(xs, salt):
    distinct = list(dict.fromkeys(x % (500 + salt) for x in xs))
    return len(distinct) * 10000 + distinct[-1]


def zip_numbers(a, b):
    return sum((p + q * 3) % 1000 for p, q in zip(a, b))


def windows(xs, salt):
    length = 1000 + salt % 100
    sliding = sum(xs[i] + xs[i + 7] * 3 for i in range(length - 7))
    size = 8 + salt % 9
    chunked = sum(sum(xs[i:i + size]) % 1000 for i in range(0, len(xs), size))
    return sliding + chunked


def rearrange(a, b, salt):
    cut = salt * 4 % len(a)
    joined = a[cut:] + b[:cut]
    back = joined[::-1]
    middle = back[1000:3000]
    return middle[salt] + back[0] * 3 + len(joined) * 7


def lookup(xs, salt):
    acc = 0
    for k in range(16):
        target = xs[(salt * 53 + k * 311) % len(xs)] if k % 2 == 0 else 10000 + k
        try:
            acc += xs.index(target) + 1
        except ValueError:
            pass
    return acc


# Strings

def join_words(ws, salt):
    line = ",".join([f"{w}-{salt}" for i, w in enumerate(ws) if (i + salt) % 3 != 0])
    return len(line) * 100 + ord(line[salt * 7 % len(line)])


def sort_words(ws, salt):
    ordered = sorted(dict.fromkeys(ws[salt:salt + 500]))
    return len(ordered) * 1000 + ord(ordered[salt % len(ordered)][0]) + ord(ordered[-1][2])


def search_words(ws, salt):
    acc = 0
    for k in range(8):
        target = ws[(salt * 29 + k * 233) % len(ws)]
        prefix = str(ord(target[0]) % 10)
        acc += ws.index(target)
        syllable = SYLLABLES[(salt + k) % 8]
        size = next((len(w) for w in islice(ws, k * 200 + 1, None) if w.startswith(syllable)), 0)
        digits = int(any(prefix in w for w in ws))
        long = int(all(len(w) == 6 for w in ws))
        acc += size + digits * 3 + long * 5
    return acc


def expand_words(ws, salt):
    expanded = [
        v
        for i, w in enumerate(ws)
        for v in ((w, f"{w}s") if (i + salt) % 4 == 0 else (w,))
    ]
    acc = 0
    for i, w in enumerate(expanded):
        acc = (acc + len(w) * (i % 5 + 1)) % 1000003
    return acc


# Records

def build_particles(rows, salt):
    return [
        Particle(i, (p.x + salt) % 10000, p.y, p.weight, 0, (i + salt) % 7 != 0)
        for i, p in enumerate(rows)
    ]


def sum_x(rows, salt):
    acc = salt
    for p in rows:
        acc = (acc + p.x) % 1000003
    return acc


def weighted(rows, salt):
    acc = 0
    for p in rows:
        if p.alive:
            acc = (acc + p.x * p.weight + p.y + salt) % 1000003
    return acc


def extremes(rows, salt):
    low = min(rows, key=lambda p: (p.x + salt) % 10000 * 100000 + p.id)
    high = max(rows, key=lambda p: p.weight * 100000 + p.id)
    return low.id + high.id * 3


def total_weight(rows):
    return sum(p.weight for p in rows) + len(rows)


def selected(rows, salt):
    return total_weight([p for p in rows if p.alive and p.x > salt * 5])


def search_particles(rows, salt):
    acc = 0
    for k in range(4):
        wanted = (salt * 41 + k * 12503) % len(rows)
        x = next((p.x for p in rows if p.id == wanted), 0)
        heavy = int(any(p.weight > 98 and p.x > 9000 + k * 200 + salt % 100 for p in rows))
        in_range = int(all(p.x < 9999 - k and p.weight > 0 for p in rows))
        acc += x + heavy * 3 + in_range * 5
    return acc


def sort_particles(rows, salt):
    off = salt * 7 % (len(rows) - 2000)
    ordered = sorted(rows[off:off + 2000], key=lambda p: p.x * 100000 + p.id)
    acc = 0
    for i, p in enumerate(ordered[:50]):
        acc = (acc + p.id * (i + 1)) % 1000003
    return acc


def moved(rows, salt):
    swapped = [
        Particle(p.id, p.y, p.x, p.weight + salt % 10, p.score, not p.alive)
        for p in rows[:5000]
    ]
    return weighted(swapped, salt)


def split(rows, salt):
    parts = [
        q
        for p in rows[:5000]
        if p.alive
        for q in (p, Particle(p.id, p.x // 2, p.y, 1, salt, False))
    ]
    return sum_x(parts, salt) + len(parts)


def short_records(lists, salt):
    total = 0
    for rows in lists:
        xw = sum(p.x + p.weight for p in rows)
        found = next((p.id for p in rows if (p.x + salt) % 5 == 0), 1)
        kept = [p for p in rows if p.alive]
        total = (total + xw + found + len(kept) * 7) % 1000003
    return total


def update(rows, salt):
    for p in rows:
        p.score = (p.score + p.x + salt) % 100000


def sum_score(rows):
    acc = 0
    for p in rows:
        acc = (acc + p.score) % 1000003
    return acc


def stock_value(rows, salt):
    acc = 0
    for p in rows:
        acc = (acc + p.price * p.stock + salt) % 1000003
    return acc


def search_products(rows, salt):
    wanted = rows[salt * 17 % len(rows)].name
    found = next((p.id for p in rows if p.name == wanted), 0)
    cheap = int(any(p.price < salt % 3 for p in rows))
    named = int(all(len(p.name) == 6 for p in rows))
    return found + cheap * 3 + named * 5


def by_category(rows, salt):
    groups = defaultdict(list)
    for p in rows:
        groups[p.category].append(p)
    return sum(len(g) + stock_value(g, salt) % 10007 for g in groups.values())


def labels(rows, salt):
    picked = [p for i, p in enumerate(rows) if (i + salt) % 20 == 0]
    text = ";".join([f"{i}:{p.name}" for i, p in enumerate(picked)])
    return len(text) * 100 + ord(text[salt % len(text)])


# Stacks, edits by index and queues

def brackets(xs, salt):
    opened = []
    matched = 0
    unmatched = 0
    for x in xs:
        token = (x + salt) % 6
        if token < 3:
            opened.append(token)
        elif opened and opened.pop() == token - 3:
            matched += 1
        else:
            unmatched += 1
    return matched * 10000 + len(opened) * 100 + unmatched


def undo(xs, salt):
    history = []
    total = 0
    for x in xs:
        if (x + salt) % 4 == 0:
            if history:
                total -= history.pop()
        else:
            history.append(x)
            total += x
    top = history.pop() if history else 0
    return (total + top * 7 + len(history)) % 1000003


def edit_list(work, salt, bump):
    """Removes and reinserts EDITS items by index, then drops one."""
    for k in range(EDITS):
        item = work.pop((salt + k * 5) % len(work))
        work.insert((salt * 3 + k * 7) % len(work), bump(item, k))
    work.pop(salt % len(work))
    return work


def same(item, _):
    return item


def edit_numbers(xs, salt):
    work = edit_list(xs[:], salt, lambda item, k: item + k)
    return work[0] + work[salt % len(work)] * 3 + work[len(work) // 2] * 7


def edit_words(ws, salt):
    work = edit_list(ws[:], salt, same)
    return (ord(work[0][1]) + ord(work[salt % len(work)][3]) * 128
            + ord(work[len(work) // 2][5]) * 16384)


def edit_particles(rows, salt):
    work = edit_list(rows[:], salt, same)
    at = salt % len(work)
    return (work[0].id + work[at].x * 3 + work[len(work) // 2].id * 7) % 1000003


def sorted_insert(xs, salt):
    ordered = []
    for i in range(SORTED):
        insort(ordered, (xs[i] * 7 + salt + i) % 10000)
    return (ordered[0] + ordered[SORTED // 2] * 3 + ordered[salt % SORTED] * 7
            + ordered[SORTED - 1] * 11)


def drain(xs, salt):
    queue = xs[salt:salt + QUEUE]
    acc = 0
    for i in range(QUEUE):
        item = queue.pop(0)
        acc = (acc + item * (i % 7 + 1)) % 1000003
    return acc


def main():
    shorts = []
    for _ in range(SHORTS):
        n = 8 + draw(9)
        shorts.append([draw(1000) for _ in range(n)])
    numbers = [draw(10000) for _ in range(NUMBERS)]
    words = [word() for _ in range(WORDS)]
    particles = []
    for i in range(PARTICLES):
        x = draw(10000)
        y = draw(10000)
        weight = draw(100) + 1
        alive = draw(8) != 0
        particles.append(Particle(i, x, y, weight, 0, alive))
    particles_by_y = sorted(particles, key=lambda p: p.y * 100000 + p.id)
    short_particles = [
        particles_by_y[g * 37:g * 37 + 8 + g % 9] for g in range(SHORT_RECORDS)
    ]
    products = []
    for i in range(PRODUCTS):
        name = word()
        category = f"c{draw(32)}"
        price = draw(10000)
        stock = draw(100)
        products.append(Product(i, name, category, price, stock))
    products_by_price = sorted(products, key=lambda p: p.price * 100000 + p.id)

    check = 0
    folds = [short_chain, short_search, short_indexed, short_rotate, short_lookup,
             short_stats, short_zip]
    for _ in range(REPS):
        salt = draw(1000)

        for f in folds:
            for xs in shorts:
                check = mix(check, f(xs, salt))
        heads = [x for xs in shorts for x in xs[:3]]
        check = mix(check, sum(x + salt for x in heads))

        fresh = refresh(numbers, salt)
        check = mix(check, chain(fresh, salt))
        check = mix(check, filter_indexed(fresh, salt))
        check = mix(check, for_indexed(fresh, salt))
        check = mix(check, search(fresh, salt))
        check = mix(check, stats(fresh))
        check = mix(check, sort_numbers(fresh, salt))
        check = mix(check, distinct_numbers(fresh, salt))
        check = mix(check, zip_numbers(fresh, numbers))
        check = mix(check, windows(fresh, salt))
        check = mix(check, rearrange(fresh, numbers, salt))
        check = mix(check, lookup(fresh, salt))

        check = mix(check, join_words(words, salt))
        check = mix(check, sort_words(words, salt))
        check = mix(check, search_words(words, salt))
        check = mix(check, expand_words(words, salt))

    for _ in range(ROUNDS):
        salt = draw(1000)

        built = build_particles(particles, salt)
        check = mix(check, sum_x(built, salt))
        check = mix(check, sum_x(particles, salt))
        check = mix(check, sum_x(particles_by_y, salt))
        check = mix(check, weighted(particles, salt))
        check = mix(check, weighted(particles_by_y, salt))
        check = mix(check, extremes(particles, salt))
        check = mix(check, selected(particles, salt))
        check = mix(check, selected(particles_by_y, salt))
        check = mix(check, search_particles(particles, salt))
        check = mix(check, sort_particles(particles, salt))
        check = mix(check, moved(particles, salt))
        check = mix(check, split(particles_by_y, salt))
        check = mix(check, short_records(short_particles, salt))
        update(particles, salt)
        check = mix(check, sum_score(particles))

        check = mix(check, stock_value(products, salt))
        check = mix(check, stock_value(products_by_price, salt))
        check = mix(check, search_products(products_by_price, salt))
        check = mix(check, by_category(products, salt))
        check = mix(check, labels(products_by_price, salt))

    short_words = [words[g:g + 8 + g % 9] for g in range(SHORTS)]
    for _ in range(EDIT_REPS):
        salt = draw(1000)

        for xs in shorts:
            check = mix(check, brackets(xs, salt))
        check = mix(check, undo(numbers, salt))
        for xs in shorts:
            check = mix(check, edit_numbers(xs, salt))
        for ws in short_words:
            check = mix(check, edit_words(ws, salt))
        for rows in short_particles:
            check = mix(check, edit_particles(rows, salt))
        check = mix(check, sorted_insert(numbers, salt))
        check = mix(check, drain(numbers, salt))

    print(f"RESULT={check}")


main()
