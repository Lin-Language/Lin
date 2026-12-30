//! SPEC section 4: the layout graph and its nested bisection by inertial flow.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use crate::check::Check;
use crate::timetable::Timetable;

/// The `levels`-bit cell of each station; the cell on level `l` is `cell >> l`.
pub struct Partition {
    pub levels: u32,
    pub cell: Vec<u32>,
    pub cut: u64,
}

impl Partition {
    /// The number of level-0 cells in use.
    pub fn cell_count(&self) -> usize {
        let mut cells = self.cell.clone();
        cells.sort_unstable();
        cells.dedup();
        cells.len()
    }

    pub fn check(&self) -> u64 {
        let mut check = Check::default();
        for &cell in &self.cell {
            check.add(cell.into());
        }
        check.value()
    }
}

struct Layout {
    vertex_of: Vec<usize>,
    weight: Vec<i64>,
    x: Vec<i64>,
    y: Vec<i64>,
    /// Undirected edges as (vertex, vertex, weight).
    edges: Vec<(usize, usize, i64)>,
    adjacent: Vec<Vec<usize>>,
}

fn find(parent: &mut [usize], mut v: usize) -> usize {
    while parent[v] != v {
        parent[v] = parent[parent[v]];
        v = parent[v];
    }
    v
}

fn layout(t: &Timetable) -> Layout {
    let n = t.station_count();
    let mut parent: Vec<usize> = (0..n).collect();
    for walk in &t.walks {
        let a = find(&mut parent, walk.from as usize);
        let b = find(&mut parent, walk.to as usize);
        // The root is the lowest station, so that vertices are numbered by it.
        parent[a.max(b)] = a.min(b);
    }
    let mut vertex_of = vec![0; n];
    let mut weight = Vec::new();
    let mut x = Vec::new();
    let mut y = Vec::new();
    for station in 0..n {
        let root = find(&mut parent, station);
        if root == station {
            vertex_of[station] = weight.len();
            weight.push(0);
            x.push(0);
            y.push(0);
        }
        let v = vertex_of[root];
        vertex_of[station] = v;
        weight[v] += 1;
        let micro = |degrees: f64| (degrees * 1e6 + 0.5).floor() as i64;
        x[v] += (micro(t.stations[station].lon) * 6).div_euclid(10);
        y[v] += micro(t.stations[station].lat);
    }
    for v in 0..weight.len() {
        x[v] = x[v].div_euclid(weight[v]);
        y[v] = y[v].div_euclid(weight[v]);
    }

    let mut weights: HashMap<(usize, usize), i64> = HashMap::new();
    for line in 0..t.line_count() {
        let trips = t.line_trips(line);
        let events = t.trip_events(trips.start);
        for e in events.start..events.end - 1 {
            let a = vertex_of[t.event_station[e] as usize];
            let b = vertex_of[t.event_station[e + 1] as usize];
            if a != b {
                *weights.entry((a.min(b), a.max(b))).or_default() += trips.len() as i64;
            }
        }
    }
    let mut edges: Vec<_> = weights.into_iter().map(|((a, b), w)| (a, b, w)).collect();
    edges.sort_unstable();
    let mut adjacent = vec![Vec::new(); weight.len()];
    for (e, &(a, b, _)) in edges.iter().enumerate() {
        adjacent[a].push(e);
        adjacent[b].push(e);
    }
    Layout {
        vertex_of,
        weight,
        x,
        y,
        edges,
        adjacent,
    }
}

#[derive(Clone, Copy)]
struct Arc {
    to: usize,
    capacity: i64,
}

/// Dinic's maximum flow between sets of source and sink vertices. Arc `a ^ 1` reverses arc `a`.
struct Flow {
    arcs: Vec<Arc>,
    out: Vec<Vec<usize>>,
    level: Vec<u32>,
    next: Vec<usize>,
    sink: Vec<bool>,
}

impl Flow {
    fn new(vertices: usize, edges: &[(usize, usize, i64)], sink: Vec<bool>) -> Flow {
        let mut arcs = Vec::with_capacity(edges.len() * 2);
        let mut out = vec![Vec::new(); vertices];
        for &(a, b, w) in edges {
            out[a].push(arcs.len());
            arcs.push(Arc { to: b, capacity: w });
            out[b].push(arcs.len());
            arcs.push(Arc { to: a, capacity: w });
        }
        Flow {
            arcs,
            out,
            level: vec![0; vertices],
            next: vec![0; vertices],
            sink,
        }
    }

    fn run(&mut self, sources: &[usize]) -> i64 {
        let mut total = 0;
        while self.layer(sources) {
            self.next.iter_mut().for_each(|n| *n = 0);
            for &s in sources {
                loop {
                    let pushed = self.augment(s, i64::MAX);
                    if pushed == 0 {
                        break;
                    }
                    total += pushed;
                }
            }
        }
        total
    }

    /// Levels the residual graph from the sources; false if no sink can be reached.
    fn layer(&mut self, sources: &[usize]) -> bool {
        self.level.iter_mut().for_each(|l| *l = 0);
        let mut queue: VecDeque<usize> = sources.iter().copied().collect();
        for &s in sources {
            self.level[s] = 1;
        }
        let mut reached = false;
        while let Some(v) = queue.pop_front() {
            reached |= self.sink[v];
            for &a in &self.out[v] {
                let arc = self.arcs[a];
                if arc.capacity > 0 && self.level[arc.to] == 0 {
                    self.level[arc.to] = self.level[v] + 1;
                    queue.push_back(arc.to);
                }
            }
        }
        reached
    }

    fn augment(&mut self, v: usize, limit: i64) -> i64 {
        if self.sink[v] {
            return limit;
        }
        while self.next[v] < self.out[v].len() {
            let a = self.out[v][self.next[v]];
            let arc = self.arcs[a];
            if arc.capacity > 0 && self.level[arc.to] == self.level[v] + 1 {
                let pushed = self.augment(arc.to, limit.min(arc.capacity));
                if pushed > 0 {
                    self.arcs[a].capacity -= pushed;
                    self.arcs[a ^ 1].capacity += pushed;
                    return pushed;
                }
            }
            self.next[v] += 1;
        }
        0
    }

    /// The vertices reachable from `starts` along residual arcs, or those that can reach them.
    fn reachable(&self, starts: &[usize], backwards: bool) -> Vec<bool> {
        let mut seen = vec![false; self.out.len()];
        let mut stack = starts.to_vec();
        for &s in starts {
            seen[s] = true;
        }
        while let Some(v) = stack.pop() {
            for &a in &self.out[v] {
                let to = self.arcs[a].to;
                let capacity = self.arcs[a ^ usize::from(backwards)].capacity;
                if capacity > 0 && !seen[to] {
                    seen[to] = true;
                    stack.push(to);
                }
            }
        }
        seen
    }
}

/// The sides a minimum cut gives in one direction.
struct Attempt {
    cut: i64,
    /// The weight of the lighter side.
    smaller: i64,
    side: Vec<bool>,
}

const DIRECTIONS: [fn(i64, i64) -> i64; 4] = [|x, _| x, |_, y| y, |x, y| x + y, |x, y| x - y];

/// The edges within `set` (vertex numbers, ascending), between positions in the set.
fn edges_within(g: &Layout, set: &[usize]) -> Vec<(usize, usize, i64)> {
    let mut local = HashMap::with_capacity(set.len());
    for (i, &v) in set.iter().enumerate() {
        local.insert(v, i);
    }
    let mut edges = Vec::new();
    for (i, &v) in set.iter().enumerate() {
        for &e in &g.adjacent[v] {
            let (a, b, w) = g.edges[e];
            if a == v {
                if let Some(&j) = local.get(&b) {
                    edges.push((i, j, w));
                }
            }
        }
    }
    edges
}

/// The two attempts of one direction, if it has a source and a sink.
fn attempts(g: &Layout, set: &[usize], direction: usize, imbalance: i64) -> Vec<Attempt> {
    let total: i64 = set.iter().map(|&v| g.weight[v]).sum();
    let key = DIRECTIONS[direction];
    let mut order: Vec<usize> = (0..set.len()).collect();
    order.sort_by_key(|&i| (key(g.x[set[i]], g.y[set[i]]), set[i]));
    let take = |indices: &mut dyn Iterator<Item = usize>| {
        let mut taken = Vec::new();
        let mut weight = 0;
        for i in indices {
            if weight * 100 >= total * imbalance {
                break;
            }
            weight += g.weight[set[i]];
            taken.push(i);
        }
        taken
    };
    let sources = take(&mut order.iter().copied());
    let sinks = take(&mut order.iter().rev().copied());
    let mut is_sink = vec![false; set.len()];
    for &i in &sinks {
        is_sink[i] = true;
    }
    if sources.is_empty() || sinks.is_empty() || sources.iter().any(|&i| is_sink[i]) {
        return Vec::new();
    }
    let mut flow = Flow::new(set.len(), &edges_within(g, set), is_sink);
    let cut = flow.run(&sources);
    let near = flow.reachable(&sources, false);
    let far: Vec<bool> = flow.reachable(&sinks, true).iter().map(|&r| !r).collect();
    [near, far]
        .into_iter()
        .map(|side| {
            let a: i64 = (0..set.len())
                .filter(|&i| side[i])
                .map(|i| g.weight[set[i]])
                .sum();
            Attempt {
                cut,
                smaller: a.min(total - a),
                side,
            }
        })
        .collect()
}

/// Splits `set` into sides A and B by the best attempt, the earliest winning a tie.
fn split(g: &Layout, set: &[usize], attempts: Vec<Attempt>) -> (Vec<usize>, Vec<usize>) {
    let total: i64 = set.iter().map(|&v| g.weight[v]).sum();
    let mut best: Option<Attempt> = None;
    for attempt in attempts {
        let better = best
            .as_ref()
            .is_none_or(|b| attempt.cut * b.smaller < b.cut * attempt.smaller);
        if better {
            best = Some(attempt);
        }
    }
    let side = match best {
        Some(attempt) => attempt.side,
        None => {
            let mut order: Vec<usize> = (0..set.len()).collect();
            order.sort_by_key(|&i| (g.x[set[i]], set[i]));
            let mut side = vec![false; set.len()];
            let mut before = 0;
            for i in order {
                side[i] = set.len() == 1 || before < total.div_euclid(2);
                before += g.weight[set[i]];
            }
            side
        }
    };
    let pick = |want: bool| {
        (0..set.len())
            .filter(|&i| side[i] == want)
            .map(|i| set[i])
            .collect()
    };
    (pick(true), pick(false))
}

/// The attempts of every set of a level in every direction, on several threads.
fn level_attempts(g: &Layout, sets: &[Vec<usize>], imbalance: i64) -> Vec<Vec<Attempt>> {
    let jobs = sets.len() * DIRECTIONS.len();
    let next = AtomicUsize::new(0);
    let threads = thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(16)
        .min(jobs);
    let mut done: Vec<(usize, Vec<Attempt>)> = thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                // Augmenting paths recurse once per vertex on them.
                thread::Builder::new()
                    .stack_size(256 << 20)
                    .spawn_scoped(scope, || {
                        let mut done = Vec::new();
                        loop {
                            let job = next.fetch_add(1, Ordering::Relaxed);
                            if job >= jobs {
                                return done;
                            }
                            let (set, direction) = (job / 4, job % 4);
                            done.push((job, attempts(g, &sets[set], direction, imbalance)));
                        }
                    })
                    .expect("a thread for the partition")
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect()
    });
    done.sort_by_key(|d| d.0);
    let mut done = done.into_iter().map(|d| d.1);
    sets.iter()
        .map(|_| done.by_ref().take(DIRECTIONS.len()).flatten().collect())
        .collect()
}

pub fn compute(t: &Timetable, levels: u32, imbalance: i64) -> Partition {
    let g = layout(t);
    let mut vertex_cell = vec![0u32; g.weight.len()];
    let mut sets: Vec<Vec<usize>> = vec![(0..g.weight.len()).collect()];
    for _ in 0..levels {
        let mut next = Vec::with_capacity(sets.len() * 2);
        for (set, attempts) in sets.iter().zip(level_attempts(&g, &sets, imbalance)) {
            let (a, b) = split(&g, set, attempts);
            for &v in &a {
                vertex_cell[v] <<= 1;
            }
            for &v in &b {
                vertex_cell[v] = vertex_cell[v] << 1 | 1;
            }
            next.push(a);
            next.push(b);
        }
        sets = next;
    }
    let cut = g
        .edges
        .iter()
        .filter(|&&(a, b, _)| vertex_cell[a] != vertex_cell[b])
        .map(|&(_, _, w)| w as u64)
        .sum();
    let cell = g.vertex_of.iter().map(|&v| vertex_cell[v]).collect();
    Partition { levels, cell, cut }
}
