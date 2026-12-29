// SPDX-License-Identifier: GPL-3.0-or-later
//! The label values behind a column. Sets keep it linear: a label can have another value on every instance.

use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
};

/// Items in the order they came, each once.
pub(crate) struct Distinct<T> {
    list: Vec<T>,
    seen: HashSet<T>,
}

impl<T> Default for Distinct<T> {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            seen: HashSet::new(),
        }
    }
}

impl<T: Copy + Eq + Hash> Distinct<T> {
    pub fn insert(&mut self, item: T) {
        if self.seen.insert(item) {
            self.list.push(item);
        }
    }

    pub fn into_vec(self) -> Vec<T> {
        self.list
    }
}

/// Keys and their values, both in the order they came.
pub(crate) struct Labels<T> {
    keys: Vec<(T, Distinct<T>)>,
    index: HashMap<T, usize>,
}

impl<T> Default for Labels<T> {
    fn default() -> Self {
        Self {
            keys: Vec::new(),
            index: HashMap::new(),
        }
    }
}

impl<T: Copy + Eq + Hash> Labels<T> {
    pub fn add(&mut self, key: T, value: T) {
        let i = *self.index.entry(key).or_insert_with(|| {
            self.keys.push((key, Distinct::default()));
            self.keys.len() - 1
        });
        if let Some((_, values)) = self.keys.get_mut(i) {
            values.insert(value);
        }
    }
}

impl Labels<&str> {
    pub fn into_owned(self) -> Vec<(String, Vec<String>)> {
        self.keys
            .into_iter()
            .map(|(key, values)| {
                let values = values.into_vec().into_iter().map(String::from).collect();
                (key.to_string(), values)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, hash::Hasher};

    use super::*;

    /// Counts the comparisons, which are the work of a search.
    #[derive(Clone, Copy)]
    struct Counted<'a>(u32, &'a Cell<usize>);

    impl PartialEq for Counted<'_> {
        fn eq(&self, other: &Self) -> bool {
            self.1.set(self.1.get() + 1);
            self.0 == other.0
        }
    }

    impl Eq for Counted<'_> {}

    impl Hash for Counted<'_> {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.0.hash(state);
        }
    }

    #[test]
    fn many_values_take_linear_work() {
        const COUNT: u32 = 10_000;
        let work = Cell::new(0);
        let mut labels = Labels::default();
        for i in 0..COUNT {
            // another value each time, and one that repeats
            labels.add(Counted(0, &work), Counted(1 + i, &work));
            labels.add(Counted(0, &work), Counted(1, &work));
        }
        assert!(work.get() < 10 * COUNT as usize, "{}", work.get());
        let (_, values) = labels.keys.remove(0);
        assert!(values.into_vec().iter().map(|v| v.0).eq(1..=COUNT));
    }
}
