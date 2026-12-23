//! Compiled forms of pattern texts (`std/regex`, `std/jq`), kept per thread so that a literal
//! pattern in a loop is compiled once.

use std::cell::RefCell;
use std::collections::HashMap;

const CAPACITY: usize = 32;
const LONGEST_SOURCE: usize = 4096;
/// The most a thread's cache holds, as the sum of what its entries are charged.
const BUDGET: usize = 48 << 20;

pub(crate) struct Cache<T>(RefCell<Option<Entries<T>>>);

struct Entries<T> {
    map: HashMap<String, T>,
    charged: usize,
}

impl<T: Clone> Cache<T> {
    pub(crate) const fn new() -> Self {
        Cache(RefCell::new(None))
    }

    /// The compiled form of `source`. `compile` also gives a bound on the bytes the form may come
    /// to hold. A failure is not kept.
    pub(crate) fn get<E>(&self, source: &str, compile: impl FnOnce() -> Result<(T, usize), E>) -> Result<T, E> {
        if let Some(found) = self.0.borrow().as_ref().and_then(|e| e.map.get(source)) {
            return Ok(found.clone());
        }
        let (built, charge) = compile()?;
        if source.len() <= LONGEST_SOURCE && charge <= BUDGET {
            let mut slot = self.0.borrow_mut();
            let entries = slot.get_or_insert_with(|| Entries { map: HashMap::new(), charged: 0 });
            if entries.map.len() >= CAPACITY || entries.charged + charge > BUDGET {
                entries.map.clear();
                entries.charged = 0;
            }
            entries.charged += charge;
            entries.map.insert(source.to_owned(), built.clone());
        }
        Ok(built)
    }
}

#[cfg(test)]
mod tests {
    use super::{Cache, BUDGET};

    fn compiled(cache: &Cache<u8>, source: &str, charge: usize) -> bool {
        let mut built = false;
        cache.get(source, || {
            built = true;
            Ok::<_, ()>((0, charge))
        })
        .unwrap();
        built
    }

    #[test]
    fn the_charges_held_never_exceed_the_budget() {
        let cache = Cache::new();
        assert!(compiled(&cache, "a", BUDGET / 2));
        assert!(compiled(&cache, "b", BUDGET / 2));
        assert!(!compiled(&cache, "a", BUDGET / 2));
        assert!(compiled(&cache, "c", 1));
        assert!(compiled(&cache, "a", BUDGET / 2));
        assert!(compiled(&cache, "huge", BUDGET + 1));
        assert!(compiled(&cache, "huge", BUDGET + 1));
        assert!(!compiled(&cache, "a", BUDGET / 2));
    }
}
