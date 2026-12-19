// dijkstra.java — linear-scan priority-queue Dijkstra (O(V^2)) over an in-code graph.
// Prints exactly one stdout line "RESULT=<int>". Generator: Park-Miller MINSTD.
public class dijkstra {
    static final int N = 90000;
    static final long INF = 1000000000L;
    static long state = 1234;

    static long nxt() {
        state = (state * 16807) % 2147483647;
        return state;
    }

    static final long[] EMPTY = new long[0];

    // Per-node growable array of (to, weight) pairs stored inline, doubling from 4 like Vec.
    static void push(long[][] adj, int[] deg, int i, int to, long w) {
        int n = deg[i];
        long[] e = adj[i];
        if (2 * n == e.length) {
            e = java.util.Arrays.copyOf(e, Math.max(8, e.length * 2));
            adj[i] = e;
        }
        e[2 * n] = to;
        e[2 * n + 1] = w;
        deg[i] = n + 1;
    }

    public static void main(String[] args) {
        long[][] adj = new long[N][];
        int[] deg = new int[N];
        for (int i = 0; i < N; i++) adj[i] = EMPTY;
        for (int i = 0; i < N; i++) {
            for (int d = 1; d <= 8; d++) {
                int j = i + d;
                if (j < N) {
                    long w = nxt() % 100 + 1;
                    push(adj, deg, i, j, w);
                }
            }
            if (i + 1 < N) {
                long r = nxt();
                if (r % 10 < 3) {
                    long span = N - (i + 1);
                    int j = (i + 1) + (int) (nxt() % span);
                    long w = nxt() % 100 + 1;
                    push(adj, deg, i, j, w);
                }
            }
        }

        long[] dist = new long[N];
        java.util.Arrays.fill(dist, INF);
        boolean[] visited = new boolean[N];
        dist[0] = 0;
        int capn = N * 9 + 1;
        int[] pqn = new int[capn];
        long[] pqd = new long[capn];
        int pql = 1;
        while (pql > 0) {
            int mi = 0;
            long best = pqd[0];
            for (int j = 1; j < pql; j++) {
                long d = pqd[j];
                if (d < best) {
                    best = d;
                    mi = j;
                }
            }
            int u = pqn[mi];
            int last = pql - 1;
            pqn[mi] = pqn[last];
            pqd[mi] = pqd[last];
            pql = last;
            if (!visited[u]) {
                visited[u] = true;
                long du = dist[u];
                long[] edges = adj[u];
                int n = deg[u];
                for (int k = 0; k < n; k++) {
                    int v = (int) edges[2 * k];
                    long nd = du + edges[2 * k + 1];
                    if (nd < dist[v]) {
                        dist[v] = nd;
                        pqn[pql] = v;
                        pqd[pql] = nd;
                        pql++;
                    }
                }
            }
        }
        long total = 0;
        for (int k = 0; k < N; k++) {
            if (dist[k] < INF) total += dist[k];
        }
        long chk = dist[N - 1] * 1000003 + (total % 1000000000);
        System.out.println("RESULT=" + chk);
    }
}
