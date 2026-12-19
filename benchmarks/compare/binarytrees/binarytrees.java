// binarytrees.java — allocation churn (Computer Language Benchmarks Game "binary-trees").
// Bottom-up allocate many short-lived 2-pointer tree nodes, traverse each to a node
// count, and let the GC reclaim them. Prints exactly one stdout line "RESULT=<int>".
public class binarytrees {
    static final int MIN_DEPTH = 4;
    static final int MAX_DEPTH = 19;

    static final class Tree {
        final Tree l, r;

        Tree(Tree l, Tree r) {
            this.l = l;
            this.r = r;
        }
    }

    static Tree make(int d) {
        if (d == 0) return new Tree(null, null);
        return new Tree(make(d - 1), make(d - 1));
    }

    static long check(Tree t) {
        if (t.l == null) return 1;
        return 1 + check(t.l) + check(t.r);
    }

    public static void main(String[] args) {
        int maxDepth = Math.max(MAX_DEPTH, MIN_DEPTH + 2);
        long stretchCheck = check(make(maxDepth + 1));
        Tree longLived = make(maxDepth);

        long total = stretchCheck;
        for (int depth = MIN_DEPTH; depth <= maxDepth; depth += 2) {
            long iterations = 1L << (maxDepth - depth + MIN_DEPTH);
            long s = 0;
            for (long i = 0; i < iterations; i++) s += check(make(depth));
            total += s;
        }

        total += check(longLived);
        System.out.println("RESULT=" + total);
    }
}
