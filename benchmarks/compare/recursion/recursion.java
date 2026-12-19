// recursion.java — naive recursive fib + iterative sumTo. Prints "RESULT=<int>".
public class recursion {
    static final int FIB_N = 44;
    static final long SUM_N = 50_000_000L;

    static long fib(int n) {
        return n < 2 ? n : fib(n - 1) + fib(n - 2);
    }

    static long sumTo(long n) {
        long acc = 0;
        long i = 1;
        while (i <= n) {
            acc += i;
            i++;
        }
        return acc;
    }

    public static void main(String[] args) {
        long f = fib(FIB_N);
        long s = sumTo(SUM_N);
        System.out.println("RESULT=" + (f * 1_000_000_007L + s));
    }
}
