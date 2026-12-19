// binarytrees.cs — allocation churn (Computer Language Benchmarks Game "binary-trees").
// Bottom-up allocate many short-lived 2-pointer tree nodes, traverse each to a node
// count, and let the GC reclaim them. Prints exactly one stdout line "RESULT=<int>".
//
// RESULT = stretchCheck + (sum of all iteration checks) + longLivedCheck.
using System;

static class Program
{
    const int MIN_DEPTH = 4;
    const int MAX_DEPTH = 19;

    sealed class Tree
    {
        public Tree L, R;
    }

    static Tree Make(int d)
    {
        var t = new Tree();
        if (d != 0)
        {
            t.L = Make(d - 1);
            t.R = Make(d - 1);
        }
        return t;
    }

    static long Check(Tree t)
    {
        if (t.L == null) return 1;
        return 1 + Check(t.L) + Check(t.R);
    }

    static void Main()
    {
        int maxDepth = Math.Max(MAX_DEPTH, MIN_DEPTH + 2);
        long stretchCheck = Check(Make(maxDepth + 1));
        var longLived = Make(maxDepth);

        long total = stretchCheck;
        for (int depth = MIN_DEPTH; depth <= maxDepth; depth += 2)
        {
            long iterations = 1L << (maxDepth - depth + MIN_DEPTH);
            long s = 0;
            for (long i = 0; i < iterations; i++) s += Check(Make(depth));
            total += s;
        }

        total += Check(longLived);
        Console.WriteLine("RESULT=" + total);
    }
}
