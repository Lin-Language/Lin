// csvparse.java — string processing: build a CSV document with a StringBuilder and join,
// split it into lines and fields, parse integers, scan a field char by char and build
// output strings. Prints "RESULT=<int>".
import java.util.ArrayList;

public class csvparse {
    static final long ROWS = 20000;
    static final int ROUNDS = 300;
    static final long P = 1000000007L;

    static long next(long s) {
        return (s * 16807) % 2147483647;
    }

    public static void main(String[] args) {
        long state = 31;
        long total = 0;

        for (int round = 0; round < ROUNDS; round++) {
            ArrayList<String> lines = new ArrayList<>();
            for (long i = 0; i < ROWS; i++) {
                long s1 = next(state);
                long s2 = next(s1);
                long s3 = next(s2);
                state = s3;
                lines.add(i + ",item" + (s1 % 1000) + "," + (s2 % 97) + "," + (s3 % 10007));
            }
            String text = String.join("\n", lines);

            for (String line : text.split("\n")) {
                String[] f = line.split(",");
                long id = Long.parseLong(f[0]);
                String name = f[1];
                long qp = Long.parseLong(f[2]) * Long.parseLong(f[3]);
                long h = 0;
                for (int k = 0; k < name.length(); k++) h = (h * 31 + name.charAt(k)) % P;
                String out = name + ":" + qp;
                total = (total + h + qp + 3 * out.length() + id) % P;
            }
        }

        System.out.println("RESULT=" + total);
    }
}
