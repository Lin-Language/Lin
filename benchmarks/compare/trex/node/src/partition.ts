import type { Station } from './feed.ts';
import { int32 } from './memory.ts';
import type { Timetable } from './timetable.ts';

export interface Partition {
  levels: number;
  cell: Int32Array;
  cells: number;
  cut: number;
}

interface Layout {
  weight: number[];
  x: number[];
  y: number[];
  /** The neighbours of `v` are `neighbour[first[v]]` to `neighbour[first[v + 1]]`, with the trips between them. */
  first: Int32Array;
  neighbour: Int32Array;
  trips: Int32Array;
  vertexOf: Int32Array;
}

export function partition(timetable: Timetable, stations: Station[], levels: number, imbalance: number): Partition {
  const layout = buildLayout(timetable, stations);
  const vertexCell = new Int32Array(layout.weight.length);
  const local = new Int32Array(layout.weight.length).fill(-1);
  let sets = [layout.weight.map((_, v) => v)];
  for (let level = 0; level < levels; level++) {
    const next: number[][] = [];
    for (const set of sets) {
      const [a, b] = bisect(layout, set, imbalance, local);
      for (const v of a) vertexCell[v] = vertexCell[v]! * 2;
      for (const v of b) vertexCell[v] = vertexCell[v]! * 2 + 1;
      next.push(a, b);
    }
    sets = next;
  }

  const cell = int32(timetable.stations);
  cell.set(Int32Array.from(layout.vertexOf, v => vertexCell[v]!));
  let cut = 0;
  for (let u = 0; u < layout.weight.length; u++) {
    for (let e = layout.first[u]!; e < layout.first[u + 1]!; e++) {
      const v = layout.neighbour[e]!;
      if (u < v && vertexCell[u] !== vertexCell[v]) cut += layout.trips[e]!;
    }
  }
  return { levels, cell, cells: new Set(cell).size, cut };
}

function buildLayout(timetable: Timetable, stations: Station[]): Layout {
  const parent = Int32Array.from(stations, (_, s) => s);
  const find = (s: number) => {
    while (parent[s] !== s) s = parent[s] = parent[parent[s]!]!;
    return s;
  };
  for (let w = 0; w < timetable.walkTo.length; w++) {
    const a = find(timetable.walkFrom[w]!);
    const b = find(timetable.walkTo[w]!);
    parent[Math.max(a, b)] = Math.min(a, b);
  }

  const vertexOf = new Int32Array(stations.length);
  const weight: number[] = [];
  const x: number[] = [];
  const y: number[] = [];
  stations.forEach((station, s) => {
    const root = find(s);
    if (root === s) {
      vertexOf[s] = weight.length;
      weight.push(0);
      x.push(0);
      y.push(0);
    }
    const v = (vertexOf[s] = vertexOf[root]!);
    weight[v]!++;
    x[v]! += Math.floor((Math.floor(station.lon * 1e6 + 0.5) * 6) / 10);
    y[v]! += Math.floor(station.lat * 1e6 + 0.5);
  });
  for (let v = 0; v < weight.length; v++) {
    x[v] = Math.floor(x[v]! / weight[v]!);
    y[v] = Math.floor(y[v]! / weight[v]!);
  }

  const edges = weight.map(() => new Map<number, number>());
  const { lineTrip, tripEvent, eventStation } = timetable;
  for (let line = 0; line < timetable.lines; line++) {
    const trip = lineTrip[line]!;
    const trips = lineTrip[line + 1]! - trip;
    for (let e = tripEvent[trip]!; e + 1 < tripEvent[trip + 1]!; e++) {
      const u = vertexOf[eventStation[e]!]!;
      const v = vertexOf[eventStation[e + 1]!]!;
      if (u === v) continue;
      edges[u]!.set(v, (edges[u]!.get(v) ?? 0) + trips);
      edges[v]!.set(u, (edges[v]!.get(u) ?? 0) + trips);
    }
  }
  const first = new Int32Array(weight.length + 1);
  for (let v = 0; v < weight.length; v++) first[v + 1] = first[v]! + edges[v]!.size;
  const neighbour = new Int32Array(first[weight.length]!);
  const trips = new Int32Array(first[weight.length]!);
  for (let v = 0, e = 0; v < weight.length; v++) {
    for (const [to, count] of edges[v]!) {
      neighbour[e] = to;
      trips[e++] = count;
    }
  }
  return { weight, x, y, first, neighbour, trips, vertexOf };
}

interface Attempt {
  cut: number;
  smaller: number;
  side: Uint8Array;
}

/** More than the vertices, so that a value and a vertex pack into one key that sorts by both. */
const VERTICES = 2 ** 24;

/** The set ordered by (value, vertex number). */
function orderBy(set: number[], value: (v: number) => number): Int32Array {
  const keys = new Float64Array(set.length);
  for (let i = 0; i < set.length; i++) keys[i] = value(set[i]!) * VERTICES + set[i]!;
  keys.sort();
  const order = new Int32Array(set.length);
  for (let i = 0; i < set.length; i++) order[i] = keys[i]! - Math.floor(keys[i]! / VERTICES) * VERTICES;
  return order;
}

/**
 * Splits a set of vertices in two by the cheapest of the minimum cuts between its ends in four directions. `local` is
 * scratch, -1 for every vertex.
 */
function bisect(layout: Layout, set: number[], imbalance: number, local: Int32Array): [number[], number[]] {
  const { weight, x, y } = layout;
  const total = set.reduce((sum, v) => sum + weight[v]!, 0);
  const directions = [(v: number) => x[v]!, (v: number) => y[v]!, (v: number) => x[v]! + y[v]!, (v: number) => x[v]! - y[v]!];
  // Neighbouring vertices are numbered close together, which the flow's memory accesses benefit from.
  const placed = orderBy(set, v => curve(x[v]!, y[v]!));
  for (let i = 0; i < placed.length; i++) local[placed[i]!] = i;
  const graph = subgraph(layout, placed, local);
  let best: Attempt | undefined;

  for (const value of directions) {
    const order = orderBy(set, value);
    const terminal = new Uint8Array(set.length);
    let taken = 0;
    for (let i = 0; i < order.length && taken * 100 < total * imbalance; i++) {
      terminal[local[order[i]!]!] = 1;
      taken += weight[order[i]!]!;
    }
    let overlap = false;
    taken = 0;
    for (let i = order.length - 1; i >= 0 && taken * 100 < total * imbalance; i--) {
      const v = local[order[i]!]!;
      if (terminal[v] === 1) overlap = true;
      terminal[v] = 2;
      taken += weight[order[i]!]!;
    }
    if (overlap) continue;

    const flow = new Flow(graph, terminal);
    const cut = flow.maximise();
    for (const side of [flow.fromSource(), flow.notToSink()]) {
      let a = 0;
      for (let i = 0; i < placed.length; i++) if (side[i]) a += weight[placed[i]!]!;
      const smaller = Math.min(a, total - a);
      if (smaller === 0) continue;
      if (!best || cut * best.smaller < best.cut * smaller) best = { cut, smaller, side };
    }
  }
  const a: number[] = [];
  const b: number[] = [];
  if (best) {
    for (const v of set) (best.side[local[v]!] ? a : b).push(v);
  } else if (set.length === 1) {
    a.push(set[0]!);
  } else {
    let taken = 0;
    for (const v of orderBy(set, v => x[v]!)) {
      (taken < Math.floor(total / 2) ? a : b).push(v);
      taken += weight[v]!;
    }
  }
  for (const v of set) local[v] = -1;
  return [a, b];
}

/** A position along a Z-order curve over 1024 by 1024 cells of a degree grid, coordinates in millionths. */
function curve(x: number, y: number): number {
  const spread = (value: number) => {
    let bits = (Math.floor(value / 20000) + 512) & 1023;
    bits = (bits | (bits << 8)) & 0x00ff00ff;
    bits = (bits | (bits << 4)) & 0x0f0f0f0f;
    bits = (bits | (bits << 2)) & 0x33333333;
    return (bits | (bits << 1)) & 0x55555555;
  };
  return spread(x) + 2 * spread(y);
}

/** The edges within a set, between positions in it, each once. */
interface Subgraph {
  vertices: number;
  from: number[];
  to: number[];
  capacity: number[];
}

function subgraph({ first, neighbour, trips }: Layout, set: Int32Array, local: Int32Array): Subgraph {
  const graph: Subgraph = { vertices: set.length, from: [], to: [], capacity: [] };
  for (let i = 0; i < set.length; i++) {
    const v = set[i]!;
    for (let e = first[v]!; e < first[v + 1]!; e++) {
      const j = local[neighbour[e]!]!;
      if (j > i) {
        graph.from.push(i);
        graph.to.push(j);
        graph.capacity.push(trips[e]!);
      }
    }
  }
  return graph;
}

/**
 * Dinic's algorithm on the set, with its source and sink vertices joined to two extra nodes. The arcs out of node `v`
 * are `first[v]` to `first[v + 1]`, and `mate[a]` is the arc that reverses arc `a`.
 */
class Flow {
  private readonly source: number;
  private readonly sink: number;
  private readonly first: Int32Array;
  private readonly target: Int32Array;
  private readonly mate: Int32Array;
  private readonly capacity: Float64Array;
  private readonly level: Int32Array;
  private readonly arc: Int32Array;
  private readonly queue: Int32Array;
  private readonly path: Int32Array;

  constructor({ vertices, from, to, capacity }: Subgraph, terminal: Uint8Array) {
    this.source = vertices;
    this.sink = vertices + 1;
    const tails = from.slice();
    const heads = to.slice();
    const forward = capacity.slice();
    const backward = capacity.slice();
    for (let i = 0; i < vertices; i++) {
      if (terminal[i] === 0) continue;
      tails.push(terminal[i] === 1 ? this.source : i);
      heads.push(terminal[i] === 1 ? i : this.sink);
      forward.push(Infinity);
      backward.push(0);
    }

    const nodes = vertices + 2;
    this.first = new Int32Array(nodes + 1);
    for (let e = 0; e < tails.length; e++) {
      this.first[tails[e]! + 1]!++;
      this.first[heads[e]! + 1]!++;
    }
    for (let v = 0; v < nodes; v++) this.first[v + 1]! += this.first[v]!;
    this.target = new Int32Array(2 * tails.length);
    this.mate = new Int32Array(2 * tails.length);
    this.capacity = new Float64Array(2 * tails.length);
    const fill = this.first.slice(0, nodes);
    for (let e = 0; e < tails.length; e++) {
      const a = fill[tails[e]!]!++;
      const b = fill[heads[e]!]!++;
      this.target[a] = heads[e]!;
      this.target[b] = tails[e]!;
      this.mate[a] = b;
      this.mate[b] = a;
      this.capacity[a] = forward[e]!;
      this.capacity[b] = backward[e]!;
    }
    this.level = new Int32Array(nodes);
    this.arc = new Int32Array(nodes);
    this.queue = new Int32Array(nodes);
    this.path = new Int32Array(nodes);
  }

  maximise(): number {
    let total = 0;
    while (this.layers()) total += this.block();
    return total;
  }

  /**
   * Numbers the nodes by their distance to the sink, as far as the source's: searching from that end leaves the
   * augmentation few dead ends.
   */
  private layers(): boolean {
    const { first, target, mate, capacity, level, queue, source } = this;
    level.fill(-1);
    level[this.sink] = 0;
    queue[0] = this.sink;
    for (let read = 0, size = 1; read < size; read++) {
      const node = queue[read]!;
      for (let a = first[node]!, end = first[node + 1]!; a < end; a++) {
        const tail = target[a]!;
        if (level[tail]! < 0 && capacity[mate[a]!]! > 0) {
          level[tail] = level[node]! + 1;
          if (tail === source) return true;
          queue[size++] = tail;
        }
      }
    }
    return false;
  }

  /** Saturates the layered graph, depth first without recursion since paths can be long. */
  private block(): number {
    const { first, target, mate, capacity, level, arc, path, source, sink } = this;
    arc.set(first.subarray(0, arc.length));
    let total = 0;
    let length = 0;
    let node = source;
    for (;;) {
      if (node === sink) {
        let pushed = Infinity;
        for (let i = 0; i < length; i++) pushed = Math.min(pushed, capacity[path[i]!]!);
        let kept = length;
        for (let i = length - 1; i >= 0; i--) {
          const a = path[i]!;
          capacity[a]! -= pushed;
          capacity[mate[a]!]! += pushed;
          if (capacity[a]! <= 0) kept = i;
        }
        total += pushed;
        length = kept;
        node = length === 0 ? source : target[path[length - 1]!]!;
      }
      let a = arc[node]!;
      const end = first[node + 1]!;
      const below = level[node]! - 1;
      while (a < end && (level[target[a]!] !== below || capacity[a]! <= 0)) a++;
      arc[node] = a;
      if (a < end) {
        path[length++] = a;
        node = target[a]!;
      } else {
        if (length === 0) return total;
        level[node] = -1;
        node = target[mate[path[--length]!]!]!;
        arc[node]!++;
      }
    }
  }

  /** The vertices reachable from the source in the residual graph. */
  fromSource(): Uint8Array {
    return this.reach(this.source, false).subarray(0, this.source);
  }

  /** The vertices that cannot reach the sink in the residual graph. */
  notToSink(): Uint8Array {
    return this.reach(this.sink, true).subarray(0, this.source).map(reaches => 1 - reaches);
  }

  private reach(start: number, backwards: boolean): Uint8Array {
    const { first, target, mate, capacity, queue } = this;
    const seen = new Uint8Array(first.length - 1);
    seen[start] = 1;
    queue[0] = start;
    for (let read = 0, size = 1; read < size; read++) {
      const node = queue[read]!;
      for (let a = first[node]!, end = first[node + 1]!; a < end; a++) {
        const to = target[a]!;
        if (!seen[to] && capacity[backwards ? mate[a]! : a]! > 0) {
          seen[to] = 1;
          queue[size++] = to;
        }
      }
    }
    return seen;
  }
}
