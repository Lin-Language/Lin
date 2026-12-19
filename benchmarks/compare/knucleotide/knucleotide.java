// knucleotide.java — k-mer frequency count: HashMap<String,..> throughput + per-window
// substring. A Park-Miller MINSTD generator builds an N-base ACGT sequence; a sliding
// K-wide window is counted into a string-keyed map, allocating one String key per window.
// Prints exactly one stdout line "RESULT=<int>".
import java.nio.charset.StandardCharsets;
import java.util.HashMap;

public class knucleotide {
    static final int N = 40000000;
    static final int K = 8;
    static final byte[] CODES = {'A', 'C', 'G', 'T'};

    public static void main(String[] args) {
        long state = 42;
        byte[] buf = new byte[N];
        for (int i = 0; i < N; i++) {
            state = (state * 16807) % 2147483647;
            buf[i] = CODES[(int) (state % 4)];
        }

        HashMap<String, long[]> counts = new HashMap<>();
        int end = N - K + 1;
        for (int i = 0; i < end; i++) {
            String key = new String(buf, i, K, StandardCharsets.ISO_8859_1);
            long[] c = counts.get(key);
            if (c == null) counts.put(key, new long[] {1});
            else c[0]++;
        }

        long sumsq = 0;
        for (long[] v : counts.values()) sumsq += v[0] * v[0];
        long result = sumsq + counts.size();
        System.out.println("RESULT=" + result);
    }
}
