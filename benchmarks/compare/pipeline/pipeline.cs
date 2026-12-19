// pipeline.cs — range -> map -> filter -> reduce, materializing each stage into
// an explicit array/list (no lazy fusion). Prints "RESULT=<int>".
using System;
using System.Collections.Generic;

static class Program
{
    const long N = 20_000_000;
    const long REPS = 40;

    static void Main()
    {
        long total = 0;
        for (long r = 0; r < REPS; r++)
        {
            var a = new long[N];
            for (long i = 0; i < N; i++) a[i] = r + i;
            var b = new long[N];
            for (int i = 0; i < a.Length; i++) b[i] = a[i] * 2;
            var c = new List<long>();
            for (int i = 0; i < b.Length; i++)
            {
                long x = b[i];
                if (x % 3 == 0) c.Add(x);
            }
            for (int i = 0; i < c.Count; i++) total += c[i];
        }
        Console.WriteLine("RESULT=" + total);
    }
}
