// optres.cs — long? and a Result struct returned from small functions, forwarded
// through a second function and matched on every iteration.
// Prints "RESULT=<int>". The error is one shared preallocated string.
using System;

static class Program
{
    const long EVENTS = 150_000_000;
    const long M = 1000003;

    const string DIV_ZERO = "division by zero";

    readonly struct Result
    {
        public readonly long Value;
        public readonly string Err;
        public Result(long value, string err) { Value = value; Err = err; }
    }

    static long? Halve(long x)
    {
        if (x % 2 == 0) return x / 2;
        return null;
    }

    static Result Divide(long a, long b)
    {
        if (b == 0) return new Result(0, DIV_ZERO);
        return new Result(a / b, null);
    }

    static Result AddOne(Result v)
    {
        if (v.Err != null) return v;
        return new Result(v.Value + 1, null);
    }

    static void Main()
    {
        long state = 99;
        long sumA = 0, sumB = 0, misses = 0, errs = 0;

        for (long i = 0; i < EVENTS; i++)
        {
            state = (state * 16807) % 2147483647;
            long x = state % M;
            long? first = Halve(x);
            long? second = first.HasValue ? Halve(first.Value) : null;
            if (second.HasValue) sumA += second.Value;
            else misses++;
            Result r = AddOne(Divide(x, x % 7));
            if (r.Err != null) errs++;
            else sumB += r.Value;
        }

        long result = sumA + sumB + misses * 1000003 + errs * 1000000007;
        Console.WriteLine("RESULT=" + result);
    }
}
