// closures.java — closure-heavy event pipeline: capturing lambdas stored in a record
// inside an array, folded by a user-defined higher-order fn and composed into one
// nested closure. Prints "RESULT=<int>".
import java.util.ArrayList;
import java.util.function.LongUnaryOperator;

public class closures {
    static final long EVENTS = 6_000_000L;
    static final int HANDLERS = 16;
    static final long M = 1000003L;

    record Handler(int kind, LongUnaryOperator run) {}

    static Handler makeHandler(int kind, long k) {
        LongUnaryOperator run = switch (kind) {
            case 0 -> x -> (x + k) % M;
            case 1 -> x -> (x * (k + 1)) % M;
            case 2 -> x -> x % 2 == 0 ? x / 2 : (3 * x + k) % M;
            default -> x -> (x * x + k) % M;
        };
        return new Handler(kind, run);
    }

    static long applyAll(ArrayList<Handler> handlers, long x) {
        long acc = x;
        for (Handler h : handlers) acc = h.run().applyAsLong(acc);
        return acc;
    }

    static LongUnaryOperator compose(LongUnaryOperator f, LongUnaryOperator g) {
        return x -> f.applyAsLong(g.applyAsLong(x));
    }

    public static void main(String[] args) {
        ArrayList<Handler> handlers = new ArrayList<>();
        for (int i = 0; i < HANDLERS; i++) handlers.add(makeHandler(i % 4, i + 1));

        LongUnaryOperator chain = x -> x;
        for (Handler h : handlers) chain = compose(chain, h.run());

        long state = 7;
        long total = 0;
        for (long i = 0; i < EVENTS; i++) {
            state = (state * 16807) % 2147483647;
            long x = state % M;
            total += applyAll(handlers, x) + chain.applyAsLong(x);
        }
        System.out.println("RESULT=" + total);
    }
}
