// pipeline.java — range -> map -> filter -> reduce, materializing each stage into
// an explicit array (no lazy fusion). Prints "RESULT=<int>".
public class pipeline {
    static final int N = 20_000_000;
    static final int REPS = 40;

    public static void main(String[] args) {
        long total = 0;
        for (int r = 0; r < REPS; r++) {
            long[] a = new long[N];
            for (int i = 0; i < N; i++) a[i] = (long) r + i;
            long[] b = new long[N];
            for (int i = 0; i < N; i++) b[i] = a[i] * 2;
            long[] c = new long[16];
            int len = 0;
            for (int i = 0; i < N; i++) {
                long x = b[i];
                if (x % 3 == 0) {
                    if (len == c.length) c = java.util.Arrays.copyOf(c, len * 2);
                    c[len++] = x;
                }
            }
            for (int i = 0; i < len; i++) total += c[i];
        }
        System.out.println("RESULT=" + total);
    }
}
