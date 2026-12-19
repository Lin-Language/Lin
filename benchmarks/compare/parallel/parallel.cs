// parallel.cs — CPU-bound fan-out: 8 threads each run the same walk.
// Prints exactly one stdout line "RESULT=<int>".
using System;
using System.Threading;

static class Program
{
    const int START = 27;
    const int ITERS = 1_700_000_000;
    const int CHUNKS = 8;

    static long Chunk()
    {
        int start = START;
        int n = ITERS;
        long steps = 0;
        while (n != 0)
        {
            int next;
            if (start == 1) next = 27;
            else if (start % 2 == 0) next = start / 2;
            else next = 3 * start + 1;
            steps += start;
            start = next;
            n--;
        }
        return steps;
    }

    static void Main()
    {
        var results = new long[CHUNKS];
        var threads = new Thread[CHUNKS];
        for (int i = 0; i < CHUNKS; i++)
        {
            int idx = i;
            threads[i] = new Thread(() => { results[idx] = Chunk(); });
            threads[i].Start();
        }
        long sum = 0;
        for (int i = 0; i < CHUNKS; i++)
        {
            threads[i].Join();
            sum += results[i];
        }
        Console.WriteLine("RESULT=" + sum);
    }
}
