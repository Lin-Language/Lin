# dijkstra.nim — linear-scan priority-queue Dijkstra (O(V^2)) over an in-code graph.
# Graph generated in memory by a portable deterministic generator (no file I/O).
# Prints exactly one stdout line "RESULT=<int>". Generator: Park-Miller MINSTD.
const
  N = 90000
  INF = 1000000000

type Edge = tuple[to: int, w: int]

proc main() =
  var state = 1234
  template nxt(): int =
    state = (state * 16807) mod 2147483647
    state

  var adj = newSeq[seq[Edge]](N)
  for i in 0 ..< N:
    for d in 1 .. 8:
      let j = i + d
      if j < N:
        let w = nxt() mod 100 + 1
        adj[i].add((j, w))
    if i + 1 < N:
      let r = nxt()
      if r mod 10 < 3:
        let span = N - (i + 1)
        let j = (i + 1) + nxt() mod span
        let w = nxt() mod 100 + 1
        adj[i].add((j, w))

  var dist = newSeq[int](N)
  for k in 0 ..< N: dist[k] = INF
  var visited = newSeq[bool](N)
  dist[0] = 0
  let capn = N * 9 + 1
  var pqn = newSeq[int](capn)
  var pqd = newSeq[int](capn)
  var pql = 1
  while pql > 0:
    var mi = 0
    var md = pqd[0]
    for j in 1 ..< pql:
      if pqd[j] < md:
        mi = j
        md = pqd[j]
    let u = pqn[mi]
    let last = pql - 1
    pqn[mi] = pqn[last]
    pqd[mi] = pqd[last]
    pql = last
    if not visited[u]:
      visited[u] = true
      let du = dist[u]
      for k in 0 ..< adj[u].len:
        let (v, w) = adj[u][k]
        let nd = du + w
        if nd < dist[v]:
          dist[v] = nd
          pqn[pql] = v
          pqd[pql] = nd
          inc pql
  var total = 0
  for k in 0 ..< N:
    if dist[k] < INF:
      total += dist[k]
  let chk = dist[N - 1] * 1000003 + (total mod 1000000000)
  echo "RESULT=", chk

main()
