// analytics.java — record-array analytics: partition, sort, take, group-by and min-by
// over an array of row objects, each stage materialising a new collection of row
// references. Prints "RESULT=<int>".
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.HashMap;

public class analytics {
    static final int ROWS = 60000;
    static final int ROUNDS = 600;
    static final int TOP = 500;

    static final class Row {
        final int id;
        final String region;
        final int qty;
        final long price;
        final int score;

        Row(int id, String region, int qty, long price, int score) {
            this.id = id;
            this.region = region;
            this.qty = qty;
            this.price = price;
            this.score = score;
        }
    }

    static long next(long s) {
        return (s * 16807) % 2147483647;
    }

    public static void main(String[] args) {
        ArrayList<Row> rows = new ArrayList<>(ROWS);
        long state = 2024;
        for (int i = 0; i < ROWS; i++) {
            long s1 = next(state);
            long s2 = next(s1);
            long s3 = next(s2);
            long s4 = next(s3);
            state = s4;
            rows.add(new Row(i, "r" + (s1 % 16), (int) (s2 % 50) + 1, s3 % 100000 + 100, (int) (s4 % 100)));
        }

        Comparator<Row> byPrice = Comparator.comparingLong(row -> row.price * 100000 + row.id);

        long total = 0;
        for (int r = 0; r < ROUNDS; r++) {
            int t = (r * 7) % 100;
            ArrayList<Row> hi = new ArrayList<>();
            ArrayList<Row> lo = new ArrayList<>();
            for (Row row : rows) {
                if (row.score >= t) hi.add(row);
                else lo.add(row);
            }

            Row[] sorted = hi.toArray(new Row[0]);
            Arrays.sort(sorted, byPrice);
            int top = Math.min(TOP, sorted.length);
            long topSum = 0;
            for (int i = 0; i < top; i++) topSum += (long) sorted[i].qty * sorted[i].price;

            HashMap<String, ArrayList<Row>> groups = new HashMap<>();
            for (Row row : lo) groups.computeIfAbsent(row.region, k -> new ArrayList<>()).add(row);
            long groupAcc = 0;
            for (ArrayList<Row> g : groups.values()) {
                Row cheapest = g.get(0);
                for (Row row : g) if (row.price < cheapest.price) cheapest = row;
                groupAcc += (long) g.size() * 31 + cheapest.price;
            }

            Row best = hi.get(0);
            for (Row row : hi) {
                if (row.qty * 100000 + row.id < best.qty * 100000 + best.id) best = row;
            }
            total += topSum + groupAcc + best.id;
        }

        System.out.println("RESULT=" + total);
    }
}
