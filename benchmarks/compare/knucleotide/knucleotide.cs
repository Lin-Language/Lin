// knucleotide.cs — k-mer frequency count: Dictionary<string,long> throughput + per-window
// substring. A deterministic Park-Miller MINSTD generator builds an N-base ACGT
// sequence; a sliding K-wide window is counted into a string-keyed map. Each window
// allocates a new string key. Prints exactly one stdout line "RESULT=<int>".
//
// RESULT = (sum over keys of count^2) + (number of distinct keys) — order-independent.
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

static class Program
{
    const int N = 40000000;
    const int K = 8;
    const string CODES = "ACGT";

    static void Main()
    {
        long state = 42;
        var buf = new char[N];
        for (int i = 0; i < N; i++)
        {
            state = (state * 16807) % 2147483647;
            buf[i] = CODES[(int)(state % 4)];
        }
        string seq = new string(buf);

        var counts = new Dictionary<string, long>();
        int end = N - K + 1;
        for (int i = 0; i < end; i++)
        {
            CollectionsMarshal.GetValueRefOrAddDefault(counts, seq.Substring(i, K), out _)++;
        }

        long sumsq = 0;
        foreach (var v in counts.Values) sumsq += v * v;
        long result = sumsq + counts.Count;
        Console.WriteLine("RESULT=" + result);
    }
}
