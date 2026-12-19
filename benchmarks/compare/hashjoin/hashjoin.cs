// hashjoin.cs — hash-map heavy: join an event stream against a customer table using
// integer-keyed and string-keyed Dictionaries with read-modify-write updates.
// Prints "RESULT=<int>".
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

static class Program
{
    const int CUSTOMERS = 60000;
    const int EVENTS = 32_000_000;

    static long Next(long s)
    {
        return (s * 16807) % 2147483647;
    }

    static void Main()
    {
        var customers = new Dictionary<int, int>();
        for (int i = 0; i < CUSTOMERS; i++) customers[i * 5 + 1] = i % 16;

        var totals = new Dictionary<string, long>();
        var misses = new Dictionary<int, int>();
        long state = 5;

        for (int e = 0; e < EVENTS; e++)
        {
            state = Next(state);
            int id = (int)(state % 300000);
            long amount = (state / 1000) % 1000;
            if (customers.ContainsKey(id))
                CollectionsMarshal.GetValueRefOrAddDefault(totals, $"c{id}", out _) += amount;
            else
                CollectionsMarshal.GetValueRefOrAddDefault(misses, id % 1024, out _)++;
        }

        long result = 0;
        for (int i = 0; i < CUSTOMERS; i++)
        {
            int id = i * 5 + 1;
            if (totals.TryGetValue($"c{id}", out long t) && customers.TryGetValue(id, out int region))
                result += t * (region + 1L);
        }
        for (int b = 0; b < 1024; b++)
        {
            if (misses.TryGetValue(b, out int m)) result += m * (b + 1L);
        }

        Console.WriteLine("RESULT=" + result);
    }
}
