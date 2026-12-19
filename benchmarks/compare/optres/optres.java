// optres.java — optional and result values returned from small functions, forwarded
// through a second function and matched on every iteration.
// Prints exactly one stdout line "RESULT=<int>". The error is one shared preallocated string.
// Opt and Res are small final records standing in for Rust's by-value Option<i64> and
// Result<i64, &str>; C2 scalar-replaces them, whereas OptionalLong and a sealed Ok/Err
// pair with a shared Err constant are heap-allocated on every iteration.
public class optres {
    static final long EVENTS = 150_000_000L;
    static final long M = 1000003L;

    record Opt(boolean some, long v) {}

    record Res(boolean ok, long v, String err) {}

    static final String DIV_ZERO = "division by zero";

    static Opt halve(long x) {
        return x % 2 == 0 ? new Opt(true, x / 2) : new Opt(false, 0);
    }

    static Res divide(long a, long b) {
        return b == 0 ? new Res(false, 0, DIV_ZERO) : new Res(true, a / b, null);
    }

    static Res addOne(Res v) {
        return v.ok() ? new Res(true, v.v() + 1, null) : v;
    }

    public static void main(String[] args) {
        long state = 99;
        long sumA = 0, sumB = 0, misses = 0, errs = 0;

        for (long i = 0; i < EVENTS; i++) {
            state = (state * 16807) % 2147483647;
            long x = state % M;
            Opt first = halve(x);
            Opt second = first.some() ? halve(first.v()) : new Opt(false, 0);
            if (second.some()) sumA += second.v();
            else misses++;
            Res r = addOne(divide(x, x % 7));
            if (r.ok()) sumB += r.v();
            else errs++;
        }

        long result = sumA + sumB + misses * 1000003 + errs * 1000000007L;
        System.out.println("RESULT=" + result);
    }
}
