// SPDX-License-Identifier: GPL-3.0-or-later
//! Counts of the values of one field, with a limit on the memory that they take.

use crate::UNSET_VALUE;
use std::collections::{BTreeMap, HashMap, HashSet};

/// The limits of one field: a field with an id in each row would else fill the memory.
const MAX_VALUES: usize = 5_000;
const MAX_BYTES: usize = 4 * 1024 * 1024;

/// Stands for the values past the limits.
pub(crate) const OTHER_VALUES: &[u8] = b"[other]";

/// A value of a field, as [`FieldValues`] knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ValueId {
    /// `None` for a value past the limits.
    index: Option<usize>,
    pub is_selected: bool,
}

#[derive(Debug)]
struct Counted {
    value: Vec<u8>,
    is_selected: bool,
    count: u64,
    /// The count of each time slot, once there is any.
    slots: Vec<u64>,
}

#[derive(Debug)]
pub(crate) struct FieldValues {
    /// The values that a filter selects, when the field has one.
    selected: Option<HashSet<Vec<u8>>>,
    ids: HashMap<Vec<u8>, usize>,
    values: Vec<Counted>,
    bytes: usize,
    /// Most rows have the value of the row before them.
    last: Option<usize>,
    others: Others,
}

/// The rows with a value past the limits.
#[derive(Debug, Default)]
struct Others {
    count: u64,
    slots: Vec<u64>,
}

impl FieldValues {
    pub fn new(selected: Option<HashSet<Vec<u8>>>) -> Self {
        Self {
            selected,
            ids: HashMap::new(),
            values: Vec::new(),
            bytes: 0,
            last: None,
            others: Others::default(),
        }
    }

    pub fn has_filter(&self) -> bool {
        self.selected.is_some()
    }

    pub fn is_selected(&self, value: &[u8]) -> bool {
        self.selected
            .as_ref()
            .is_none_or(|selected| selected.contains(value))
    }

    /// Lists the values of the filter, which a user must see to take one back.
    pub fn add_selected(&mut self) {
        for value in self.selected.iter().flatten().cloned().collect::<Vec<_>>() {
            self.find(&value);
        }
    }

    /// Finds a value, and lists it when it is new.
    pub fn find(&mut self, value: &[u8]) -> ValueId {
        let last = self.last.filter(|index| {
            self.values
                .get(*index)
                .is_some_and(|last| last.value == value)
        });
        let index = last.or_else(|| self.ids.get(value).copied());
        let index = index.or_else(|| self.insert(value));
        self.last = index.or(self.last);
        ValueId {
            index,
            is_selected: match index.and_then(|index| self.values.get(index)) {
                Some(counted) => counted.is_selected,
                None => self.is_selected(value),
            },
        }
    }

    fn insert(&mut self, value: &[u8]) -> Option<usize> {
        let bytes = self.bytes + value.len();
        if value != UNSET_VALUE && (self.values.len() >= MAX_VALUES || bytes > MAX_BYTES) {
            return None;
        }
        let index = self.values.len();
        self.bytes = bytes;
        self.ids.insert(value.to_vec(), index);
        self.values.push(Counted {
            value: value.to_vec(),
            is_selected: self.is_selected(value),
            count: 0,
            slots: Vec::new(),
        });
        Some(index)
    }

    pub fn count(&mut self, id: ValueId) {
        let (count, _) = self.counters(id);
        *count += 1;
    }

    pub fn count_in_slot(&mut self, id: ValueId, slot: usize, slots: usize) {
        let (_, counts) = self.counters(id);
        if counts.is_empty() {
            counts.resize(slots, 0);
        }
        if let Some(count) = counts.get_mut(slot) {
            *count += 1;
        }
    }

    fn counters(&mut self, id: ValueId) -> (&mut u64, &mut Vec<u64>) {
        match id.index.and_then(|index| self.values.get_mut(index)) {
            Some(counted) => (&mut counted.count, &mut counted.slots),
            None => (&mut self.others.count, &mut self.others.slots),
        }
    }

    /// The values that were counted in any row.
    pub fn counted(&self) -> Vec<&[u8]> {
        self.values
            .iter()
            .filter(|counted| counted.count != 0 && counted.value != UNSET_VALUE)
            .map(|counted| counted.value.as_slice())
            .collect()
    }

    /// The rows that no listed value counts.
    pub fn rows_of_others(&self) -> u64 {
        self.others.count
    }

    /// Takes the slots of the values that have any.
    pub fn take_slots(&mut self) -> HashMap<Vec<u8>, Vec<u64>> {
        let mut slots: HashMap<_, _> = self
            .values
            .iter_mut()
            .filter(|counted| !counted.slots.is_empty())
            .map(|counted| (counted.value.clone(), std::mem::take(&mut counted.slots)))
            .collect();
        if !self.others.slots.is_empty() {
            slots.insert(
                OTHER_VALUES.to_vec(),
                std::mem::take(&mut self.others.slots),
            );
        }
        slots
    }

    pub fn into_counts(self) -> BTreeMap<Vec<u8>, u64> {
        self.values
            .into_iter()
            .map(|counted| (counted.value, counted.count))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_past_the_limit_are_counted_together() {
        let mut values = FieldValues::new(None);
        for index in 0..MAX_VALUES + 3 {
            let id = values.find(index.to_string().as_bytes());
            values.count(id);
            values.count_in_slot(id, 1, 2);
        }
        let known = values.find(b"7");
        values.count(known);
        // Rows without the field are never among the others.
        let unset = values.find(UNSET_VALUE);
        values.count(unset);
        assert_eq!(values.rows_of_others(), 3);
        assert_eq!(values.take_slots()[OTHER_VALUES], [0, 3]);
        let counts = values.into_counts();
        assert_eq!(counts.len(), MAX_VALUES + 1);
        assert_eq!(counts[b"7".as_slice()], 2);
        assert_eq!(counts[UNSET_VALUE], 1);
    }

    #[test]
    fn long_values_have_a_limit_too() {
        let mut values = FieldValues::new(None);
        for index in 0..600 {
            let id = values.find(format!("{index:08192}").as_bytes());
            values.count(id);
        }
        assert_eq!(values.rows_of_others(), 600 - 512);
    }

    #[test]
    fn selected_values_are_listed_without_rows() {
        let mut values = FieldValues::new(Some(HashSet::from([b"a".to_vec()])));
        values.add_selected();
        assert!(values.find(b"a").is_selected);
        assert!(!values.find(b"b").is_selected);
        assert_eq!(values.into_counts()[b"a".as_slice()], 0);
    }
}
