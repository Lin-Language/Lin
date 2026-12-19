// records.cs — record-access-bound stateful simulation. A single value-semantics
// struct threaded through field-read + reconstruct cycles. Prints "RESULT=<int>".
using System;

static class Program
{
    const long N = 400_000_000;
    const long MOD = 2147483647;

    struct State
    {
        public long a, b, c, d, e, f;
    }

    static State Step(State s)
    {
        long a = (s.a * 1103515245 + s.f + 12345) % MOD;
        long b = (s.b + s.a * 3) % MOD;
        long c = (s.c * 5 + s.b) % MOD;
        long d = (s.d + s.c * 7) % MOD;
        long e = (s.e * 9 + s.d) % MOD;
        long f = (s.f + s.e * 11) % MOD;
        State r;
        r.a = a; r.b = b; r.c = c; r.d = d; r.e = e; r.f = f;
        return r;
    }

    static void Main()
    {
        State s;
        s.a = 1; s.b = 2; s.c = 3; s.d = 4; s.e = 5; s.f = 6;
        for (long i = 0; i < N; i++) s = Step(s);
        long sum = (s.a + s.b + s.c + s.d + s.e + s.f) % MOD;
        Console.WriteLine("RESULT=" + sum);
    }
}
