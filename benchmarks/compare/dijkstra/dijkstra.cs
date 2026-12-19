// dijkstra.cs — linear-scan priority-queue Dijkstra (O(V^2)) over an in-code graph.
// Graph generated in memory by a portable deterministic generator (no file I/O).
// Prints exactly one stdout line "RESULT=<int>". Generator: Park-Miller MINSTD.
using System;
using System.Collections.Generic;

static class Program
{
    const int N = 90000;
    const long INF = 1000000000;
    static long state = 1234;

    static long Nxt()
    {
        state = (state * 16807) % 2147483647;
        return state;
    }

    static void Main()
    {
        var adj = new List<(int, long)>[N];
        for (int i = 0; i < N; i++) adj[i] = new List<(int, long)>();
        for (int i = 0; i < N; i++)
        {
            for (int d = 1; d <= 8; d++)
            {
                int j = i + d;
                if (j < N)
                {
                    long w = Nxt() % 100 + 1;
                    adj[i].Add((j, w));
                }
            }
            if (i + 1 < N)
            {
                long r = Nxt();
                if (r % 10 < 3)
                {
                    long span = N - (i + 1);
                    int j = (i + 1) + (int)(Nxt() % span);
                    long w = Nxt() % 100 + 1;
                    adj[i].Add((j, w));
                }
            }
        }

        var dist = new long[N];
        Array.Fill(dist, INF);
        var visited = new bool[N];
        dist[0] = 0;
        int capn = N * 9 + 1;
        var pqn = new int[capn];
        var pqd = new long[capn];
        int pql = 1;
        while (pql > 0)
        {
            int mi = 0;
            for (int j = 1; j < pql; j++)
            {
                if (pqd[j] < pqd[mi]) mi = j;
            }
            int u = pqn[mi];
            int last = pql - 1;
            pqn[mi] = pqn[last];
            pqd[mi] = pqd[last];
            pql = last;
            if (!visited[u])
            {
                visited[u] = true;
                long du = dist[u];
                var edges = adj[u];
                for (int k = 0; k < edges.Count; k++)
                {
                    var (v, w) = edges[k];
                    long nd = du + w;
                    if (nd < dist[v])
                    {
                        dist[v] = nd;
                        pqn[pql] = v;
                        pqd[pql] = nd;
                        pql++;
                    }
                }
            }
        }
        long total = 0;
        for (int k = 0; k < N; k++)
        {
            if (dist[k] < INF) total += dist[k];
        }
        long chk = dist[N - 1] * 1000003 + (total % 1000000000);
        Console.WriteLine("RESULT=" + chk);
    }
}
