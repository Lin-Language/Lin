// records.java — record-access-bound stateful simulation: an immutable state record
// threaded through field-read + reconstruct cycles. Prints "RESULT=<int>".
public class records {
    static final long N = 400_000_000L;
    static final long MOD = 2147483647L;

    record State(long a, long b, long c, long d, long e, long f) {}

    static State step(State s) {
        long a = (s.a() * 1103515245L + s.f() + 12345) % MOD;
        long b = (s.b() + s.a() * 3) % MOD;
        long c = (s.c() * 5 + s.b()) % MOD;
        long d = (s.d() + s.c() * 7) % MOD;
        long e = (s.e() * 9 + s.d()) % MOD;
        long f = (s.f() + s.e() * 11) % MOD;
        return new State(a, b, c, d, e, f);
    }

    public static void main(String[] args) {
        State s = new State(1, 2, 3, 4, 5, 6);
        for (long i = 0; i < N; i++) s = step(s);
        long sum = (s.a() + s.b() + s.c() + s.d() + s.e() + s.f()) % MOD;
        System.out.println("RESULT=" + sum);
    }
}
