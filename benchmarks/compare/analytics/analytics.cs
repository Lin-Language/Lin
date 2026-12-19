// analytics.cs — record-array analytics: partition, sort, take, group-by and min-by
// over a List of class rows, each stage materialising a new collection of row
// references. Prints "RESULT=<int>".
using System;
using System.Collections.Generic;

static class Program
{
    const int ROWS = 60000;
    const int ROUNDS = 600;
    const int TOP = 500;

    sealed class Row
    {
        public int Id;
        public string Region;
        public int Qty;
        public long Price;
        public int Score;
    }

    static long Next(long s)
    {
        return (s * 16807) % 2147483647;
    }

    static void Main()
    {
        var rows = new List<Row>(ROWS);
        long state = 2024;
        for (int i = 0; i < ROWS; i++)
        {
            long s1 = Next(state);
            long s2 = Next(s1);
            long s3 = Next(s2);
            long s4 = Next(s3);
            state = s4;
            rows.Add(new Row
            {
                Id = i,
                Region = "r" + (s1 % 16),
                Qty = (int)(s2 % 50) + 1,
                Price = s3 % 100000 + 100,
                Score = (int)(s4 % 100),
            });
        }

        long total = 0;
        for (int r = 0; r < ROUNDS; r++)
        {
            int t = (r * 7) % 100;
            var hi = new List<Row>();
            var lo = new List<Row>();
            for (int i = 0; i < rows.Count; i++)
            {
                Row row = rows[i];
                if (row.Score >= t) hi.Add(row);
                else lo.Add(row);
            }

            Row[] sorted = hi.ToArray();
            Array.Sort(sorted, (a, b) => (a.Price * 100000 + a.Id).CompareTo(b.Price * 100000 + b.Id));
            int topN = Math.Min(TOP, sorted.Length);
            long topSum = 0;
            for (int i = 0; i < topN; i++) topSum += sorted[i].Qty * sorted[i].Price;

            var groups = new Dictionary<string, List<Row>>();
            for (int i = 0; i < lo.Count; i++)
            {
                Row row = lo[i];
                if (!groups.TryGetValue(row.Region, out var g))
                {
                    g = new List<Row>();
                    groups.Add(row.Region, g);
                }
                g.Add(row);
            }
            long groupAcc = 0;
            foreach (var g in groups.Values)
            {
                Row cheapest = g[0];
                for (int i = 1; i < g.Count; i++)
                {
                    if (g[i].Price < cheapest.Price) cheapest = g[i];
                }
                groupAcc += g.Count * 31L + cheapest.Price;
            }

            Row best = hi[0];
            int bestKey = best.Qty * 100000 + best.Id;
            for (int i = 1; i < hi.Count; i++)
            {
                int k = hi[i].Qty * 100000 + hi[i].Id;
                if (k < bestKey)
                {
                    bestKey = k;
                    best = hi[i];
                }
            }
            total += topSum + groupAcc + best.Id;
        }

        Console.WriteLine("RESULT=" + total);
    }
}
