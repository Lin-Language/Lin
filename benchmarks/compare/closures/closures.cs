// closures.cs — closure-heavy event pipeline: capturing closures (Func<long,long>)
// stored in a struct inside an array, folded by a user-defined higher-order fn and
// composed into one nested closure. Prints "RESULT=<int>".
using System;

static class Program
{
    const long EVENTS = 6_000_000;
    const long HANDLERS = 16;
    const long M = 1000003;

    struct Handler
    {
        public int Kind;
        public Func<long, long> Run;
    }

    static Handler MakeHandler(int kind, long k)
    {
        Func<long, long> run;
        switch (kind)
        {
            case 0: run = x => (x + k) % M; break;
            case 1: run = x => (x * (k + 1)) % M; break;
            case 2: run = x => x % 2 == 0 ? x / 2 : (3 * x + k) % M; break;
            default: run = x => (x * x + k) % M; break;
        }
        return new Handler { Kind = kind, Run = run };
    }

    static long ApplyAll(Handler[] handlers, long x)
    {
        long acc = x;
        for (int i = 0; i < handlers.Length; i++) acc = handlers[i].Run(acc);
        return acc;
    }

    static Func<long, long> Compose(Func<long, long> f, Func<long, long> g)
    {
        return x => f(g(x));
    }

    static void Main()
    {
        var handlers = new Handler[HANDLERS];
        for (int i = 0; i < HANDLERS; i++) handlers[i] = MakeHandler(i % 4, i + 1);

        Func<long, long> chain = x => x;
        for (int i = 0; i < handlers.Length; i++) chain = Compose(chain, handlers[i].Run);

        long state = 7;
        long total = 0;
        for (long e = 0; e < EVENTS; e++)
        {
            state = (state * 16807) % 2147483647;
            long x = state % M;
            total += ApplyAll(handlers, x) + chain(x);
        }
        Console.WriteLine("RESULT=" + total);
    }
}
