// revcomp.java — byte-buffer throughput (Computer Language Benchmarks Game
// "reverse-complement", checksum form). Prints exactly one stdout line "RESULT=<int>".
public class revcomp {
    static final int N = 100000000;

    public static void main(String[] args) {
        byte[] codes = {65, 67, 71, 84};
        byte[] comp = new byte[128];
        comp[65] = 84;
        comp[84] = 65;
        comp[67] = 71;
        comp[71] = 67;

        long state = 42;
        byte[] seq = new byte[N];
        for (int i = 0; i < N; i++) {
            state = (state * 16807) % 2147483647;
            seq[i] = codes[(int) (state % 4)];
        }

        byte[] out = new byte[N];
        for (int i = 0; i < N; i++) out[i] = comp[seq[N - 1 - i]];

        long h = 0;
        for (int j = 0; j < N; j++) h = (h * 31 + out[j]) % 1000000007L;
        System.out.println("RESULT=" + h);
    }
}
