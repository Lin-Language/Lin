//! SPEC section 5: the lowest level at which each transfer is not needed to cross its cell.

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::thread;

use crate::check::Check;
use crate::partition::Partition;
use crate::timetable::Timetable;
use crate::transfers::Transfers;

pub struct Ranks {
    pub rank: Vec<u8>,
    pub searches: u64,
}

impl Ranks {
    /// The number of transfers of each rank from 0 to `levels`.
    pub fn histogram(&self, levels: u32) -> Vec<u64> {
        let mut histogram = vec![0; levels as usize + 1];
        for &r in &self.rank {
            histogram[r as usize] += 1;
        }
        histogram
    }

    pub fn check(&self) -> u64 {
        let mut check = Check::default();
        for &rank in &self.rank {
            check.add(rank.into());
        }
        check.value()
    }
}

/// The transfers still followed on a level above 0: those of rank at least that level.
struct Followed {
    first: Vec<u32>,
    /// (boarding event, transfer number)
    transfers: Vec<(u32, u32)>,
}

impl Followed {
    /// Those of `previous` with a rank of at least `level`; level 0 has every transfer.
    fn keep(
        all: &Transfers,
        previous: Option<&Followed>,
        rank: &[AtomicU8],
        level: u8,
    ) -> Followed {
        let mut first = vec![0; all.first.len()];
        let mut list = Vec::new();
        for event in 0..all.first.len() - 1 {
            let mut add = |boarding: u32, id: u32| {
                if rank[id as usize].load(Ordering::Relaxed) >= level {
                    list.push((boarding, id));
                }
            };
            match previous {
                None => (all.first[event]..all.first[event + 1])
                    .for_each(|id| add(all.boarding[id as usize], id)),
                Some(f) => f.transfers[f.first[event] as usize..f.first[event + 1] as usize]
                    .iter()
                    .for_each(|&(boarding, id)| add(boarding, id)),
            }
            first[event + 1] = list.len() as u32;
        }
        Followed {
            first,
            transfers: list,
        }
    }
}

#[derive(Clone, Copy)]
struct Segment {
    from: u32,
    end: u32,
    parent: u32,
    transfer: u32,
}

const NONE: u32 = u32::MAX;

struct Search<'a> {
    t: &'a Timetable,
    cell: &'a [u32],
    /// Per trip: the search that set it and the first event already scanned.
    reached: Vec<(u32, u32)>,
    search: u32,
    queue: Vec<Segment>,
    marked: Vec<bool>,
}

impl Search<'_> {
    fn reached(&self, trip: usize) -> u32 {
        let (search, event) = self.reached[trip];
        if search == self.search {
            event - self.t.trip_first[trip]
        } else {
            self.t.trip_first[trip + 1] - self.t.trip_first[trip]
        }
    }

    /// Queues the part of the trip from `event` on that has not been scanned.
    fn enqueue(&mut self, event: u32, parent: u32, transfer: u32) {
        let trip = self.t.event_trip[event as usize] as usize;
        let start = self.t.trip_first[trip];
        let position = event - start;
        let reached = self.reached(trip);
        if position >= reached {
            return;
        }
        self.queue.push(Segment {
            from: event,
            end: start + reached,
            parent,
            transfer,
        });
        let line = self.t.trip_line[trip] as usize;
        for later in trip..self.t.line_first_trip[line + 1] as usize {
            if self.reached(later) <= position {
                break;
            }
            self.reached[later] = (self.search, self.t.trip_first[later] + position);
        }
    }

    /// Searches the cell `inside` on `level` from the trip segment starting at `from`.
    fn run(
        &mut self,
        from: u32,
        level: u32,
        inside: u32,
        all: &Transfers,
        followed: Option<&Followed>,
        rank: &[AtomicU8],
    ) {
        self.search += 1;
        self.queue.clear();
        self.marked.clear();
        self.enqueue(from, NONE, NONE);
        let mut next = 0;
        while next < self.queue.len() {
            let segment = self.queue[next];
            self.marked.push(false);
            let mut end = segment.from;
            while end < segment.end
                && self.cell[self.t.event_station[end as usize] as usize] >> level == inside
            {
                end += 1;
            }
            if end < segment.end {
                self.mark(next, level as u8 + 1, rank);
            }
            let (from, end) = (segment.from as usize, end as usize);
            match followed {
                None => {
                    for id in all.first[from]..all.first[end] {
                        self.enqueue(all.boarding[id as usize] + 1, next as u32, id);
                    }
                }
                Some(f) => {
                    for &(boarding, id) in
                        &f.transfers[f.first[from] as usize..f.first[end] as usize]
                    {
                        self.enqueue(boarding + 1, next as u32, id);
                    }
                }
            }
            next += 1;
        }
    }

    fn mark(&mut self, mut segment: usize, value: u8, rank: &[AtomicU8]) {
        while !self.marked[segment] {
            self.marked[segment] = true;
            let s = self.queue[segment];
            if s.parent == NONE {
                break;
            }
            rank[s.transfer as usize].store(value, Ordering::Relaxed);
            segment = s.parent as usize;
        }
    }
}

pub fn compute(
    t: &Timetable,
    transfers: &Transfers,
    partition: &Partition,
    threads: usize,
) -> Ranks {
    const CHUNK: usize = 32;
    let rank: Vec<AtomicU8> = (0..transfers.len()).map(|_| AtomicU8::new(0)).collect();
    let cell = &partition.cell;
    let mut followed: Option<Followed> = None;
    let mut searches = 0;
    let mut workers: Vec<Search> = (0..threads.max(1))
        .map(|_| Search {
            t,
            cell,
            reached: vec![(0, 0); t.trip_count()],
            search: 0,
            queue: Vec::new(),
            marked: Vec::new(),
        })
        .collect();
    for level in 0..partition.levels {
        if level > 0 {
            followed = Some(Followed::keep(
                transfers,
                followed.as_ref(),
                &rank,
                level as u8,
            ));
        }
        // The first event of each segment that enters another cell.
        let entries: Vec<u32> = (0..t.event_count() as u32 - 1)
            .filter(|&e| {
                let e = e as usize;
                t.event_trip[e] == t.event_trip[e + 1]
                    && cell[t.event_station[e] as usize] >> level
                        != cell[t.event_station[e + 1] as usize] >> level
            })
            .map(|e| e + 1)
            .collect();
        searches += entries.len() as u64;
        let next = AtomicUsize::new(0);
        thread::scope(|scope| {
            for worker in &mut workers {
                let (entries, followed, rank, next) = (&entries, followed.as_ref(), &rank, &next);
                scope.spawn(move || loop {
                    let start = next.fetch_add(CHUNK, Ordering::Relaxed);
                    if start >= entries.len() {
                        break;
                    }
                    for &from in &entries[start..(start + CHUNK).min(entries.len())] {
                        let inside = cell[t.event_station[from as usize] as usize] >> level;
                        worker.run(from, level, inside, transfers, followed, rank);
                    }
                });
            }
        });
    }
    let rank = rank.into_iter().map(AtomicU8::into_inner).collect();
    Ranks { rank, searches }
}
