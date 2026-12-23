//! Compiled forms of pattern texts (`std/regex`, `std/jq`), kept per thread so that a literal
//! pattern in a loop is compiled once.

use std::cell::RefCell;
use std::collections::HashMap;

const CAPACITY: usize = 32;
const LONGEST_SOURCE: usize = 4096;

pub(crate) struct Cache<T>(RefCell<Option<HashMap<String, T>>>);

impl<T: Clone> Cache<T> {
    pub(crate) const fn new() -> Self {
        Cache(RefCell::new(None))
    }

    /// The compiled form of `source`. A failure is not kept.
    pub(crate) fn get<E>(&self, source: &str, compile: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        if let Some(found) = self.0.borrow().as_ref().and_then(|m| m.get(source)) {
            return Ok(found.clone());
        }
        let built = compile()?;
        if source.len() <= LONGEST_SOURCE {
            let mut slot = self.0.borrow_mut();
            let map = slot.get_or_insert_with(HashMap::new);
            if map.len() >= CAPACITY {
                map.clear();
            }
            map.insert(source.to_owned(), built.clone());
        }
        Ok(built)
    }
}
