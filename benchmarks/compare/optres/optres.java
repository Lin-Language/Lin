// optres.java — optional and result values returned from small functions, forwarded
// through a second function and matched on every iteration.
// Prints "RESULT=<int>". The error is one shared preallocated value.
import java.util.OptionalLong;

public class optres {
    static final long EVENTS = 150_000_000L;
    static final long M = 1000003L;

    sealed interface Result permits Ok, Err {}
    record Ok(long v) implements Result {}
    record Err(String msg) implements Result {}
    static final Err DIV_ZERO = new Err("division by zero");

    static OptionalLong halve(long x) {
        return x % 2 == 0 ? OptionalLong.of(x / 2) : OptionalLong.empty();
    }

    static Result divide(long a, long b) {
        return b == 0 ? DIV_ZERO : new Ok(a / b);
    }

    static Result addOne(Result v) {
        return switch (v) {
            case Err e -> e;
            case Ok o -> new Ok(o.v() + 1);
        };
    }

    public static void main(String[] args) {
        long state = 99;
        long sumA = 0, sumB = 0, misses = 0, errs = 0;

        for (long i = 0; i < EVENTS; i++) {
            state = (state * 16807) % 2147483647;
            long x = state % M;
            OptionalLong first = halve(x);
            OptionalLong second = first.isPresent() ? halve(first.getAsLong()) : OptionalLong.empty();
            if (second.isPresent()) sumA += second.getAsLong();
            else misses++;
            switch (addOne(divide(x, x % 7))) {
                case Err e -> errs++;
                case Ok o -> sumB += o.v();
            }
        }

        long result = sumA + sumB + misses * 1000003 + errs * 1000000007L;
        System.out.println("RESULT=" + result);
    }
}
