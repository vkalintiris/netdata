// SPDX-License-Identifier: GPL-3.0-or-later
//! The values that earlier calls found in the fields that users filter by.
//!
//! When the store applies a filter, the rows that it leaves out are never seen. Their values are still listed, so that the
//! user can add one to the filter.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Mutex, MutexGuard, PoisonError},
};

/// The limits of each field.
const MOST_VALUES: usize = 4096;
const MOST_BYTES: usize = 1024 * 1024;

#[derive(Default)]
pub struct KnownValues(Mutex<BTreeMap<String, Values>>);

#[derive(Default)]
struct Values {
    all: BTreeSet<Vec<u8>>,
    bytes: usize,
}

impl KnownValues {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Values>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn add(&self, field: &str, values: &[&[u8]]) {
        let mut fields = self.lock();
        let known = fields.entry(field.to_owned()).or_default();
        for value in values {
            let bytes = known.bytes + value.len();
            if known.all.len() < MOST_VALUES && bytes <= MOST_BYTES && !known.all.contains(*value) {
                known.all.insert(value.to_vec());
                known.bytes = bytes;
            }
        }
    }

    pub fn of(&self, field: &str) -> Vec<Vec<u8>> {
        let fields = self.lock();
        let known = fields.get(field);
        known.map_or_else(Vec::new, |known| known.all.iter().cloned().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_kept_once_and_within_limits() {
        let known = KnownValues::default();
        known.add("PROCESS", &[b"b", b"a"]);
        known.add("PROCESS", &[b"a"]);
        assert_eq!(known.of("PROCESS"), [b"a", b"b"]);
        assert!(known.of("SENDER").is_empty());

        for number in 0..MOST_VALUES + 10 {
            known.add("CATEGORY", &[number.to_string().as_bytes()]);
        }
        assert_eq!(known.of("CATEGORY").len(), MOST_VALUES);
        for number in 0..200 {
            known.add("SENDER", &[format!("{number:08192}").as_bytes()]);
        }
        assert_eq!(known.of("SENDER").len(), MOST_BYTES / 8192);
    }
}
