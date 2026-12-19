// recursion.cs — naive recursive fib + iterative sumTo. Prints "RESULT=<int>".
using System;

static class Program
{
    const int FIB_N = 44;
    const long SUM_N = 50_000_000;

    static long Fib(int n)
    {
        if (n < 2) return n;
        return Fib(n - 1) + Fib(n - 2);
    }

    static long SumTo(long n)
    {
        long acc = 0;
        long i = 1;
        while (i <= n)
        {
            acc += i;
            i++;
        }
        return acc;
    }

    static void Main()
    {
        long f = Fib(FIB_N);
        long s = SumTo(SUM_N);
        long result = f * 1_000_000_007 + s;
        Console.WriteLine("RESULT=" + result);
    }
}
