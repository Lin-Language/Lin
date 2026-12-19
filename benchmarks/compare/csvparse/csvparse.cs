// csvparse.cs — string processing: build a CSV document with interpolation and join,
// split it into lines and fields, parse integers, scan a field character by character
// and build output strings. Prints "RESULT=<int>".
using System;
using System.Collections.Generic;

static class Program
{
    const long ROWS = 20000;
    const int ROUNDS = 300;
    const long P = 1000000007;

    static long Next(long s)
    {
        return (s * 16807) % 2147483647;
    }

    static void Main()
    {
        long state = 31;
        long total = 0;

        for (int round = 0; round < ROUNDS; round++)
        {
            var lines = new List<string>();
            for (long i = 0; i < ROWS; i++)
            {
                long s1 = Next(state);
                long s2 = Next(s1);
                long s3 = Next(s2);
                state = s3;
                lines.Add($"{i},item{s1 % 1000},{s2 % 97},{s3 % 10007}");
            }
            string text = string.Join("\n", lines);

            foreach (string line in text.Split('\n'))
            {
                string[] f = line.Split(',');
                long id = long.Parse(f[0]);
                string name = f[1];
                long qp = long.Parse(f[2]) * long.Parse(f[3]);
                long h = 0;
                for (int k = 0; k < name.Length; k++) h = (h * 31 + name[k]) % P;
                string output = $"{name}:{qp}";
                total = (total + h + qp + 3 * output.Length + id) % P;
            }
        }

        Console.WriteLine("RESULT=" + total);
    }
}
