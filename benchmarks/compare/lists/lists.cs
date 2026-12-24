// lists.cs — everyday list and iteration operations over numbers, strings and records,
// and in-place edits of lists.
// Prints "RESULT=<int>". See lists.lin for the definition.
using System;
using System.Collections.Generic;
using System.Linq;

public static class Lists
{
    const int Reps = 570;
    const int Shorts = 1000;
    const int Numbers = 5000;
    const int Words = 2000;
    const int Rounds = 88;
    const int Particles = 50000;
    const int Products = 20000;
    const int ShortRecordLists = 1000;
    const int EditReps = 100;
    const int Edits = 4;
    const int Sorted = 1000;
    const int Queue = 3000;
    static readonly string[] Syllables = { "ka", "lo", "mi", "ne", "ru", "sa", "ti", "vo" };

    record struct Particle(int Id, int X, int Y, int Weight, int Score, bool Alive);

    record struct Product(int Id, string Name, string Category, int Price, int Stock);

    static long state = 4321;

    static int Draw(int bound)
    {
        state = (state * 16807) % 2147483647;
        return (int)(state % bound);
    }

    static string Word()
    {
        var a = Syllables[Draw(8)];
        var b = Syllables[Draw(8)];
        var c = Syllables[Draw(8)];
        return a + b + c;
    }

    static long Mix(long h, int v) => (h * 31 + v) % 1000000007;

    static int Flag(bool b) => b ? 1 : 0;

    // Short lists

    static int ShortChain(int[] xs, int salt) => xs.Select(x => x * 3 + salt).Where(x => x % 4 != 0).Sum();

    static int ShortSearch(int[] xs, int salt)
    {
        var anyLow = Flag(xs.Any(x => (x + salt) % 1000 < 100));
        var allLow = Flag(xs.All(x => (x + salt) % 1000 < 900));
        var first = xs.Where(x => (x + salt) % 7 == 0).DefaultIfEmpty(1000).First();
        return anyLow + allLow * 2 + first * 4;
    }

    static int ShortIndexed(int[] xs, int salt) =>
        xs.Where(x => (x + salt) % 2 == 0).Select((x, i) => x * (i + 1)).Sum();

    static int ShortRotate(int[] xs, int salt)
    {
        var cut = salt % xs.Length;
        var rotated = xs.Skip(cut).Concat(xs.Take(cut)).Reverse().ToArray();
        var acc = 0;
        for (var i = 0; i < rotated.Length; i++) acc += rotated[i] * (i + 1);
        return acc;
    }

    static int ShortLookup(int[] xs, int salt)
    {
        var present = Array.IndexOf(xs, xs[salt % xs.Length]);
        var absent = xs.Contains(salt) ? 100 : 0;
        return present + absent;
    }

    static int ShortStats(int[] xs, int salt)
    {
        var part = xs[(salt % 4)..];
        return part.Min() + part.Max() * 1000 + part.Sum();
    }

    static int ShortZip(int[] xs, int salt) =>
        xs.Zip(Enumerable.Reverse(xs), (a, b) => (a * b + salt) % 1000).Sum();

    // Medium number lists

    static int[] Refresh(int[] basis, int salt) =>
        Enumerable.Range(0, basis.Length).Select(i => (basis[i] * 7 + salt + i) % 10000).ToArray();

    static int Chain(int[] xs, int salt) =>
        xs.Select(x => x + salt).Where(x => x % 3 == 0).Aggregate(0, (acc, x) => (acc + x) % 1000003);

    static int FilterIndexed(int[] xs, int salt) =>
        xs.Where(x => (x + salt) % 5 < 3).Select((x, i) => (x + i) % 1000).Sum();

    static int ForIndexed(int[] xs, int salt)
    {
        var acc = 0;
        for (var i = 0; i < xs.Length; i++) acc = (acc + xs[i] * (i % 7 + 1) + salt) % 1000003;
        return acc;
    }

    static int Search(int[] xs, int salt)
    {
        var acc = 0;
        for (var k = 0; k < 8; k++)
        {
            var stop = (salt * 37 + k * 631) % xs.Length;
            var big = 9990 - k * 10;
            var small = 9000 + salt + k * 100;
            var value = xs.Where((x, i) => i >= stop && x % 2 == 0).FirstOrDefault();
            var anyBig = Flag(xs.Any(x => x > big));
            var allSmall = Flag(xs.All(x => x < small));
            acc += value + anyBig * 3 + allSmall * 5;
        }
        var none = Flag(xs.Any(x => x < 0));
        var all = Flag(xs.All(x => x >= 0));
        return acc + none * 7 + all * 11;
    }

    static int Stats(int[] xs) => xs.Sum() + xs.Min() * 3 + xs.Max() * 5;

    static int SortNumbers(int[] xs, int salt)
    {
        var sorted = xs.Skip(salt % 100).Take(1000).OrderBy(x => (x * 13 + salt) % 10007).ToArray();
        return sorted[0] + sorted[500] * 3 + sorted[999] * 7;
    }

    static int DistinctNumbers(int[] xs, int salt)
    {
        var distinct = xs.Select(x => x % (500 + salt)).Distinct().ToArray();
        return distinct.Length * 10000 + distinct[^1];
    }

    static int ZipNumbers(int[] a, int[] b) => a.Zip(b, (p, q) => (p + q * 3) % 1000).Sum();

    static int Windows(int[] xs, int salt)
    {
        var length = 1000 + salt % 100;
        var sliding = 0;
        for (var i = 0; i + 8 <= length; i++) sliding += xs[i] + xs[i + 7] * 3;
        var chunked = xs.Chunk(8 + salt % 9).Select(c => c.Sum() % 1000).Sum();
        return sliding + chunked;
    }

    static int Rearrange(int[] a, int[] b, int salt)
    {
        var cut = salt * 4 % a.Length;
        var joined = a.Skip(cut).Concat(b.Take(cut)).ToArray();
        var back = Enumerable.Reverse(joined).ToArray();
        var middle = back[1000..3000];
        return middle[salt] + back[0] * 3 + joined.Length * 7;
    }

    static int Lookup(int[] xs, int salt)
    {
        var acc = 0;
        for (var k = 0; k < 16; k++)
        {
            var target = k % 2 == 0 ? xs[(salt * 53 + k * 311) % xs.Length] : 10000 + k;
            acc += Array.IndexOf(xs, target) + 1;
        }
        return acc;
    }

    // Strings

    static int JoinWords(List<string> ws, int salt)
    {
        var line = string.Join(",", ws.Where((w, i) => (i + salt) % 3 != 0).Select(w => $"{w}-{salt}"));
        return line.Length * 100 + line[salt * 7 % line.Length];
    }

    static int SortWords(List<string> ws, int salt)
    {
        var sorted = ws.GetRange(salt, 500).Distinct().Order(StringComparer.Ordinal).ToList();
        return sorted.Count * 1000 + sorted[salt % sorted.Count][0] + sorted[^1][2];
    }

    static int SearchWords(List<string> ws, int salt)
    {
        var acc = 0;
        for (var k = 0; k < 8; k++)
        {
            var target = ws[(salt * 29 + k * 233) % ws.Count];
            var prefix = (target[0] % 10).ToString();
            acc += ws.IndexOf(target);
            var after = k * 200;
            var syllable = Syllables[(salt + k) % 8];
            var found = ws.Where((w, i) => i > after && w.StartsWith(syllable, StringComparison.Ordinal))
                .FirstOrDefault();
            var size = found?.Length ?? 0;
            var digits = Flag(ws.Any(w => w.Contains(prefix)));
            var longs = Flag(ws.All(w => w.Length == 6));
            acc += size + digits * 3 + longs * 5;
        }
        return acc;
    }

    static int ExpandWords(List<string> ws, int salt)
    {
        var expanded = ws
            .SelectMany((w, i) => (i + salt) % 4 == 0 ? new[] { w, w + "s" } : new[] { w })
            .ToList();
        var acc = 0;
        for (var i = 0; i < expanded.Count; i++) acc = (acc + expanded[i].Length * (i % 5 + 1)) % 1000003;
        return acc;
    }

    // Records

    static Particle[] BuildParticles(Particle[] rows, int salt) =>
        rows.Select((p, i) => new Particle(i, (p.X + salt) % 10000, p.Y, p.Weight, 0, (i + salt) % 7 != 0))
            .ToArray();

    static int SumX(Particle[] rows, int salt)
    {
        var acc = salt;
        foreach (var p in rows) acc = (acc + p.X) % 1000003;
        return acc;
    }

    static int Weighted(Particle[] rows, int salt)
    {
        var acc = 0;
        foreach (var p in rows)
        {
            if (p.Alive) acc = (acc + p.X * p.Weight + p.Y + salt) % 1000003;
        }
        return acc;
    }

    static int Extremes(Particle[] rows, int salt)
    {
        var low = rows.MinBy(p => (p.X + salt) % 10000 * 100000 + p.Id);
        var high = rows.MaxBy(p => p.Weight * 100000 + p.Id);
        return low.Id + high.Id * 3;
    }

    static int TotalWeight(Particle[] rows) => rows.Sum(p => p.Weight) + rows.Length;

    static int Selected(Particle[] rows, int salt) =>
        TotalWeight(rows.Where(p => p.Alive && p.X > salt * 5).ToArray());

    static int SearchParticles(Particle[] rows, int salt)
    {
        var acc = 0;
        for (var k = 0; k < 4; k++)
        {
            var wanted = (salt * 41 + k * 12503) % rows.Length;
            var far = 9000 + k * 200 + salt % 100;
            var limit = 9999 - k;
            var x = rows.FirstOrDefault(p => p.Id == wanted).X;
            var heavy = Flag(rows.Any(p => p.Weight > 98 && p.X > far));
            var inRange = Flag(rows.All(p => p.X < limit && p.Weight > 0));
            acc += x + heavy * 3 + inRange * 5;
        }
        return acc;
    }

    static int SortParticles(Particle[] rows, int salt)
    {
        var off = salt * 7 % (rows.Length - 2000);
        var sorted = rows.Skip(off).Take(2000).OrderBy(p => p.X * 100000 + p.Id).ToArray();
        return sorted.Take(50).Select((p, i) => (p, i))
            .Aggregate(0, (acc, e) => (acc + e.p.Id * (e.i + 1)) % 1000003);
    }

    static int Moved(Particle[] rows, int salt)
    {
        var swapped = rows.Take(5000)
            .Select(p => new Particle(p.Id, p.Y, p.X, p.Weight + salt % 10, p.Score, !p.Alive))
            .ToArray();
        return Weighted(swapped, salt);
    }

    static int Split(Particle[] rows, int salt)
    {
        var parts = rows.Take(5000)
            .SelectMany(p => p.Alive
                ? new[] { p, new Particle(p.Id, p.X / 2, p.Y, 1, salt, false) }
                : Array.Empty<Particle>())
            .ToArray();
        return SumX(parts, salt) + parts.Length;
    }

    static int ShortRecords(Particle[][] lists, int salt)
    {
        var total = 0;
        foreach (var rows in lists)
        {
            var xw = rows.Sum(p => p.X + p.Weight);
            var id = rows.Where(p => (p.X + salt) % 5 == 0).Select(p => p.Id).DefaultIfEmpty(1).First();
            var kept = rows.Where(p => p.Alive).ToArray();
            total = (total + xw + id + kept.Length * 7) % 1000003;
        }
        return total;
    }

    static void Update(Particle[] rows, int salt)
    {
        for (var i = 0; i < rows.Length; i++)
        {
            ref var p = ref rows[i];
            p.Score = (p.Score + p.X + salt) % 100000;
        }
    }

    static int SumScore(Particle[] rows)
    {
        var acc = 0;
        foreach (var p in rows) acc = (acc + p.Score) % 1000003;
        return acc;
    }

    static int StockValue(IEnumerable<Product> rows, int salt) =>
        rows.Aggregate(0, (acc, p) => (acc + p.Price * p.Stock + salt) % 1000003);

    static int SearchProducts(Product[] rows, int salt)
    {
        var wanted = rows[salt * 17 % rows.Length].Name;
        var id = rows.FirstOrDefault(p => p.Name == wanted).Id;
        var cheap = Flag(rows.Any(p => p.Price < salt % 3));
        var named = Flag(rows.All(p => p.Name.Length == 6));
        return id + cheap * 3 + named * 5;
    }

    static int ByCategory(Product[] rows, int salt) =>
        rows.GroupBy(p => p.Category).Sum(group => group.Count() + StockValue(group, salt) % 10007);

    static int Labels(Product[] rows, int salt)
    {
        var text = string.Join(";", rows.Where((p, i) => (i + salt) % 20 == 0).Select((p, i) => $"{i}:{p.Name}"));
        return text.Length * 100 + text[salt % text.Length];
    }

    // Stacks, edits by index and queues

    static T Pop<T>(List<T> list)
    {
        var item = list[^1];
        list.RemoveAt(list.Count - 1);
        return item;
    }

    static int Brackets(int[] xs, int salt)
    {
        var open = new List<int>();
        var matched = 0;
        var unmatched = 0;
        foreach (var x in xs)
        {
            var token = (x + salt) % 6;
            if (token < 3) open.Add(token);
            else if (open.Count > 0 && Pop(open) == token - 3) matched++;
            else unmatched++;
        }
        return matched * 10000 + open.Count * 100 + unmatched;
    }

    static int Undo(int[] xs, int salt)
    {
        var history = new List<int>();
        var total = 0;
        foreach (var x in xs)
        {
            if ((x + salt) % 4 == 0)
            {
                if (history.Count > 0) total -= Pop(history);
            }
            else
            {
                history.Add(x);
                total += x;
            }
        }
        var top = history.Count > 0 ? Pop(history) : 0;
        return (total + top * 7 + history.Count) % 1000003;
    }

    // Removes and reinserts Edits items by index, then drops one.
    static List<T> EditList<T>(List<T> work, int salt, Func<T, int, T> bump)
    {
        for (var k = 0; k < Edits; k++)
        {
            var i = (salt + k * 5) % work.Count;
            var item = work[i];
            work.RemoveAt(i);
            work.Insert((salt * 3 + k * 7) % work.Count, bump(item, k));
        }
        work.RemoveAt(salt % work.Count);
        return work;
    }

    static int EditNumbers(int[] xs, int salt)
    {
        var work = EditList(new List<int>(xs), salt, (item, k) => item + k);
        return work[0] + work[salt % work.Count] * 3 + work[work.Count / 2] * 7;
    }

    static int EditWords(List<string> ws, int salt)
    {
        var work = EditList(new List<string>(ws), salt, (item, _) => item);
        return work[0][1] + work[salt % work.Count][3] * 128 + work[work.Count / 2][5] * 16384;
    }

    static int EditParticles(Particle[] rows, int salt)
    {
        var work = EditList(new List<Particle>(rows), salt, (item, _) => item);
        var at = salt % work.Count;
        return (work[0].Id + work[at].X * 3 + work[work.Count / 2].Id * 7) % 1000003;
    }

    static int SortedInsert(int[] xs, int salt)
    {
        var sorted = new List<int>();
        for (var i = 0; i < Sorted; i++)
        {
            var item = (xs[i] * 7 + salt + i) % 10000;
            var at = sorted.BinarySearch(item);
            sorted.Insert(at < 0 ? ~at : at, item);
        }
        return sorted[0] + sorted[Sorted / 2] * 3 + sorted[salt % Sorted] * 7 + sorted[Sorted - 1] * 11;
    }

    static int Drain(int[] xs, int salt)
    {
        var queue = new List<int>(xs[salt..(salt + Queue)]);
        var acc = 0;
        for (var i = 0; i < Queue; i++)
        {
            var item = queue[0];
            queue.RemoveAt(0);
            acc = (acc + item * (i % 7 + 1)) % 1000003;
        }
        return acc;
    }

    public static void Main()
    {
        var shorts = new int[Shorts][];
        for (var g = 0; g < Shorts; g++)
        {
            shorts[g] = new int[8 + Draw(9)];
            for (var i = 0; i < shorts[g].Length; i++) shorts[g][i] = Draw(1000);
        }
        var numbers = new int[Numbers];
        for (var i = 0; i < Numbers; i++) numbers[i] = Draw(10000);
        var words = new List<string>(Words);
        for (var i = 0; i < Words; i++) words.Add(Word());
        var particles = new Particle[Particles];
        for (var i = 0; i < Particles; i++)
        {
            var x = Draw(10000);
            var y = Draw(10000);
            var weight = Draw(100) + 1;
            var alive = Draw(8) != 0;
            particles[i] = new Particle(i, x, y, weight, 0, alive);
        }
        var particlesByY = particles.OrderBy(p => p.Y * 100000 + p.Id).ToArray();
        var shortParticles = new Particle[ShortRecordLists][];
        for (var g = 0; g < ShortRecordLists; g++)
        {
            shortParticles[g] = particlesByY[(g * 37)..(g * 37 + 8 + g % 9)];
        }
        var products = new Product[Products];
        for (var i = 0; i < Products; i++)
        {
            var name = Word();
            var category = "c" + Draw(32);
            var price = Draw(10000);
            var stock = Draw(100);
            products[i] = new Product(i, name, category, price, stock);
        }
        var productsByPrice = products.OrderBy(p => p.Price * 100000 + p.Id).ToArray();

        long check = 0;
        Func<int[], int, int>[] folds =
        {
            ShortChain, ShortSearch, ShortIndexed, ShortRotate, ShortLookup, ShortStats, ShortZip,
        };
        for (var r = 0; r < Reps; r++)
        {
            var salt = Draw(1000);

            foreach (var f in folds) check = shorts.Aggregate(check, (h, xs) => Mix(h, f(xs, salt)));
            var heads = shorts.SelectMany(xs => xs.Take(3)).ToArray();
            check = Mix(check, heads.Select(x => x + salt).Sum());

            var fresh = Refresh(numbers, salt);
            check = Mix(check, Chain(fresh, salt));
            check = Mix(check, FilterIndexed(fresh, salt));
            check = Mix(check, ForIndexed(fresh, salt));
            check = Mix(check, Search(fresh, salt));
            check = Mix(check, Stats(fresh));
            check = Mix(check, SortNumbers(fresh, salt));
            check = Mix(check, DistinctNumbers(fresh, salt));
            check = Mix(check, ZipNumbers(fresh, numbers));
            check = Mix(check, Windows(fresh, salt));
            check = Mix(check, Rearrange(fresh, numbers, salt));
            check = Mix(check, Lookup(fresh, salt));

            check = Mix(check, JoinWords(words, salt));
            check = Mix(check, SortWords(words, salt));
            check = Mix(check, SearchWords(words, salt));
            check = Mix(check, ExpandWords(words, salt));
        }

        for (var r = 0; r < Rounds; r++)
        {
            var salt = Draw(1000);

            var built = BuildParticles(particles, salt);
            check = Mix(check, SumX(built, salt));
            check = Mix(check, SumX(particles, salt));
            check = Mix(check, SumX(particlesByY, salt));
            check = Mix(check, Weighted(particles, salt));
            check = Mix(check, Weighted(particlesByY, salt));
            check = Mix(check, Extremes(particles, salt));
            check = Mix(check, Selected(particles, salt));
            check = Mix(check, Selected(particlesByY, salt));
            check = Mix(check, SearchParticles(particles, salt));
            check = Mix(check, SortParticles(particles, salt));
            check = Mix(check, Moved(particles, salt));
            check = Mix(check, Split(particlesByY, salt));
            check = Mix(check, ShortRecords(shortParticles, salt));
            Update(particles, salt);
            check = Mix(check, SumScore(particles));

            check = Mix(check, StockValue(products, salt));
            check = Mix(check, StockValue(productsByPrice, salt));
            check = Mix(check, SearchProducts(productsByPrice, salt));
            check = Mix(check, ByCategory(products, salt));
            check = Mix(check, Labels(productsByPrice, salt));
        }

        var shortWords = new List<string>[Shorts];
        for (var g = 0; g < Shorts; g++) shortWords[g] = words.GetRange(g, 8 + g % 9);
        for (var r = 0; r < EditReps; r++)
        {
            var salt = Draw(1000);

            foreach (var xs in shorts) check = Mix(check, Brackets(xs, salt));
            check = Mix(check, Undo(numbers, salt));
            foreach (var xs in shorts) check = Mix(check, EditNumbers(xs, salt));
            foreach (var ws in shortWords) check = Mix(check, EditWords(ws, salt));
            foreach (var rows in shortParticles) check = Mix(check, EditParticles(rows, salt));
            check = Mix(check, SortedInsert(numbers, salt));
            check = Mix(check, Drain(numbers, salt));
        }

        Console.WriteLine("RESULT=" + check);
    }
}
