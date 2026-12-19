// hashjoin.java — hash-map heavy: join an event stream against a customer table using
// integer-keyed and string-keyed HashMaps with read-modify-write updates.
// Prints "RESULT=<int>".
import java.util.HashMap;

public class hashjoin {
    static final int CUSTOMERS = 60000;
    static final int EVENTS = 32_000_000;

    static long next(long s) {
        return (s * 16807) % 2147483647;
    }

    public static void main(String[] args) {
        HashMap<Integer, Integer> customers = new HashMap<>();
        for (int i = 0; i < CUSTOMERS; i++) customers.put(i * 5 + 1, i % 16);

        HashMap<String, long[]> totals = new HashMap<>();
        HashMap<Integer, Integer> misses = new HashMap<>();
        long state = 5;

        for (int i = 0; i < EVENTS; i++) {
            state = next(state);
            int id = (int) (state % 300000);
            long amount = (state / 1000) % 1000;
            if (customers.get(id) != null) {
                String key = "c" + id;
                long[] t = totals.get(key);
                if (t == null) totals.put(key, new long[] {amount});
                else t[0] += amount;
            } else {
                misses.merge(id % 1024, 1, Integer::sum);
            }
        }

        long result = 0;
        for (int i = 0; i < CUSTOMERS; i++) {
            int id = i * 5 + 1;
            long[] t = totals.get("c" + id);
            Integer region = customers.get(id);
            if (t != null && region != null) result += t[0] * (region + 1);
        }
        for (int b = 0; b < 1024; b++) {
            Integer m = misses.get(b);
            if (m != null) result += (long) m * (b + 1);
        }

        System.out.println("RESULT=" + result);
    }
}
