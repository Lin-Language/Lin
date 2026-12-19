// parallel.java — CPU-bound fan-out: 8 platform threads each run the same walk.
// Prints exactly one stdout line "RESULT=<int>".
public class parallel {
    static final int START = 27;
    static final int ITERS = 1_700_000_000;
    static final int CHUNKS = 8;

    static long chunk() {
        int start = START;
        int n = ITERS;
        long steps = 0;
        while (n != 0) {
            int next;
            if (start == 1) {
                next = 27;
            } else if (start % 2 == 0) {
                next = start / 2;
            } else {
                next = 3 * start + 1;
            }
            steps += start;
            start = next;
            n--;
        }
        return steps;
    }

    public static void main(String[] args) throws InterruptedException {
        long[] results = new long[CHUNKS];
        Thread[] threads = new Thread[CHUNKS];
        for (int i = 0; i < CHUNKS; i++) {
            final int idx = i;
            threads[i] = new Thread(() -> results[idx] = chunk());
            threads[i].start();
        }
        long sum = 0;
        for (int i = 0; i < CHUNKS; i++) {
            threads[i].join();
            sum += results[i];
        }
        System.out.println("RESULT=" + sum);
    }
}
