// revcomp.cs — byte-buffer throughput (Computer Language Benchmarks Game
// "reverse-complement", checksum form). A deterministic Park-Miller MINSTD
// generator fills an N-base ACGT byte[]; it is reverse-complemented (A<->T, C<->G,
// read back-to-front) into a second buffer; then a rolling checksum is folded over
// the result. Prints exactly one stdout line "RESULT=<int>".
//
// RESULT = fold h = (h*31 + code) mod 1000000007 over the reverse-complement.
using System;

static class Program
{
    const int N = 100000000;

    static void Main()
    {
        byte[] codes = { 65, 67, 71, 84 };
        var comp = new byte[128];
        comp[65] = 84;
        comp[84] = 65;
        comp[67] = 71;
        comp[71] = 67;

        long state = 42;
        var seq = new byte[N];
        for (int i = 0; i < N; i++)
        {
            state = (state * 16807) % 2147483647;
            seq[i] = codes[(int)(state % 4)];
        }

        var output = new byte[N];
        for (int i = 0; i < N; i++) output[i] = comp[seq[N - 1 - i]];

        long h = 0;
        for (int j = 0; j < N; j++) h = (h * 31 + output[j]) % 1000000007;
        Console.WriteLine("RESULT=" + h);
    }
}
