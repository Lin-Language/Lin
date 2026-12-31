//! SPEC section 7: the two query sets.

use crate::timetable::Timetable;

#[derive(Clone, Copy, Debug)]
pub struct Query {
    pub source: u32,
    pub target: u32,
    pub time: i32,
}

pub const NAMES: [&str; 2] = ["random", "busy"];

struct Generator(u64);

impl Generator {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self.0 * 48_271 % 2_147_483_647;
        (self.0 % n as u64) as usize
    }
}

pub fn generate(t: &Timetable, busy: bool, count: usize) -> Vec<Query> {
    let mut random = Generator(20_261_230);
    let station = |random: &mut Generator| {
        if busy {
            t.event_station[random.next(t.event_count())]
        } else {
            random.next(t.station_count()) as u32
        }
    };
    (0..count)
        .map(|_| {
            let source = station(&mut random);
            let mut target = station(&mut random);
            while target == source {
                target = station(&mut random);
            }
            Query {
                source,
                target,
                time: random.next(86_400) as i32,
            }
        })
        .collect()
}
