// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    hash::{BuildHasher, Hasher},
    ops::Deref,
    sync::Arc,
};

use hashbrown::HashTable;
use nd_model::Text;
use parking_lot::Mutex;
use rustc_hash::FxBuildHasher;

/// Shorter lists are searched one by one: most charts have few dimensions, and an index would cost more than they do.
const INDEXED_FROM: usize = 16;

pub(crate) trait Named {
    fn id(&self) -> &Text;
}

/// Shared objects with unique ids, in the order they came: it is visible in answers.
///
/// Readers take a [`Snapshot`], which costs one reference and holds up nobody. A change copies the list only while a
/// snapshot of it is alive.
pub(crate) struct List<T>(Mutex<Arc<Entries<T>>>);

pub(crate) struct Entries<T> {
    items: Vec<Arc<T>>,
    /// Positions by id, for long lists.
    index: Option<Box<HashTable<u32>>>,
}

/// The list as it was at one moment.
pub(crate) struct Snapshot<T>(Arc<Entries<T>>);

impl<T> Clone for Entries<T> {
    fn clone(&self) -> Self {
        Self {
            items: self.items.clone(),
            index: self.index.clone(),
        }
    }
}

impl<T> Default for List<T> {
    fn default() -> Self {
        Self(Mutex::new(Arc::new(Entries {
            items: Vec::new(),
            index: None,
        })))
    }
}

impl<T> Deref for Snapshot<T> {
    type Target = [Arc<T>];
    fn deref(&self) -> &[Arc<T>] {
        &self.0.items
    }
}

fn hash(id: &str) -> u64 {
    let mut hasher = FxBuildHasher.build_hasher();
    hasher.write(id.as_bytes());
    hasher.finish()
}

impl<T: Named> Entries<T> {
    fn new(items: Vec<Arc<T>>) -> Self {
        let mut entries = Self { items, index: None };
        entries.rebuild_index();
        entries
    }
    fn rebuild_index(&mut self) {
        self.index = None;
        if self.items.len() < INDEXED_FROM {
            return;
        }
        let mut index = HashTable::with_capacity(self.items.len());
        let items = &self.items;
        for (at, item) in items.iter().enumerate() {
            index.insert_unique(hash(item.id()), position(at), |at| hash_at(items, *at));
        }
        self.index = Some(Box::new(index));
    }
    fn position(&self, id: &str) -> Option<usize> {
        match &self.index {
            None => self.items.iter().position(|item| **item.id() == *id),
            Some(index) => index
                .find(hash(id), |at| {
                    self.items
                        .get(*at as usize)
                        .is_some_and(|item| **item.id() == *id)
                })
                .map(|at| *at as usize),
        }
    }
    fn push(&mut self, item: Arc<T>) {
        let at = self.items.len();
        let hash = hash(item.id());
        self.items.push(item);
        match &mut self.index {
            None => {
                if self.items.len() >= INDEXED_FROM {
                    self.rebuild_index();
                }
            }
            Some(index) => {
                let items = &self.items;
                index.insert_unique(hash, position(at), |at| hash_at(items, *at));
            }
        }
    }
}

fn position(at: usize) -> u32 {
    u32::try_from(at).expect("a list of 2^32 shared objects does not fit in memory")
}

fn hash_at<T: Named>(items: &[Arc<T>], at: u32) -> u64 {
    items.get(at as usize).map_or(0, |item| hash(item.id()))
}

impl<T: Named> List<T> {
    pub fn snapshot(&self) -> Snapshot<T> {
        Snapshot(self.0.lock().clone())
    }
    pub fn len(&self) -> usize {
        self.0.lock().items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn get(&self, id: &str) -> Option<Arc<T>> {
        let entries = self.0.lock();
        entries.items.get(entries.position(id)?).cloned()
    }
    pub fn get_or_insert(&self, id: &str, make: impl FnOnce() -> Arc<T>) -> (Arc<T>, bool) {
        let mut entries = self.0.lock();
        if let Some(known) = entries.position(id).and_then(|at| entries.items.get(at)) {
            return (known.clone(), false);
        }
        let made = make();
        Arc::make_mut(&mut entries).push(made.clone());
        (made, true)
    }
    /// Takes the place of the item with the same id, or goes to the end. Returns the item it replaced.
    pub fn put(&self, item: Arc<T>) -> Option<Arc<T>> {
        let mut entries = self.0.lock();
        let at = entries.position(item.id());
        let entries = Arc::make_mut(&mut entries);
        match at.and_then(|at| entries.items.get_mut(at)) {
            Some(place) => Some(std::mem::replace(place, item)),
            None => {
                entries.push(item);
                None
            }
        }
    }
    /// When it is not going to grow soon.
    pub fn shrink(&self) {
        let mut entries = self.0.lock();
        if entries.items.capacity() > entries.items.len() {
            Arc::make_mut(&mut entries).items.shrink_to_fit();
        }
    }
    pub fn replace_all(&self, items: Vec<Arc<T>>) {
        let entries = Arc::new(Entries::new(items));
        // The old ones may be the last references to very many objects: they are freed after the lock.
        let old = std::mem::replace(&mut *self.0.lock(), entries);
        drop(old);
    }
    /// Returns the removed ones.
    pub fn remove_if(&self, mut remove: impl FnMut(&Arc<T>) -> bool) -> Vec<Arc<T>> {
        let mut entries = self.0.lock();
        let gone: Vec<_> = entries
            .items
            .iter()
            .filter(|i| remove(i))
            .cloned()
            .collect();
        if gone.is_empty() {
            return gone;
        }
        let entries = Arc::make_mut(&mut entries);
        let mut next = gone.iter().peekable();
        entries
            .items
            .retain(|item| next.next_if(|gone| Arc::ptr_eq(gone, item)).is_none());
        entries.items.shrink_to(entries.items.len() * 2);
        entries.rebuild_index();
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Item(Text);
    impl Named for Item {
        fn id(&self) -> &Text {
            &self.0
        }
    }
    fn item(n: usize) -> Arc<Item> {
        Arc::new(Item(Text::new(&format!("list-item-{n}"))))
    }
    fn order(list: &List<Item>) -> Vec<String> {
        list.snapshot().iter().map(|i| i.0.to_string()).collect()
    }

    #[test]
    fn order_and_index_survive_changes() {
        let list = List::default();
        let mut expected = Vec::new();
        for n in 0..100 {
            assert!(list.put(item(n)).is_none());
            expected.push(format!("list-item-{n}"));
            assert_eq!(list.len(), n + 1);
        }
        let before = list.snapshot();
        let gone = list.remove_if(|i| i.0.ends_with('3') || i.0.ends_with('7'));
        assert_eq!(gone.len(), 20);
        expected.retain(|id| !id.ends_with('3') && !id.ends_with('7'));
        assert_eq!(order(&list), expected);
        assert_eq!(before.len(), 100);
        for n in 0..100 {
            let id = format!("list-item-{n}");
            assert_eq!(list.get(&id).is_some(), expected.contains(&id), "{id}");
        }
        // A replacement keeps the place.
        let new = item(50);
        assert!(!Arc::ptr_eq(&list.put(new.clone()).unwrap(), &new));
        assert!(Arc::ptr_eq(&list.get("list-item-50").unwrap(), &new));
        assert_eq!(order(&list), expected);
        assert!(!list.get_or_insert("list-item-50", || item(50)).1);
        assert!(list.get_or_insert("list-item-3", || item(3)).1);
        assert_eq!(order(&list).last().unwrap(), "list-item-3");
        // Down to a list without an index, and up again.
        list.remove_if(|i| i.0.len() > "list-item-3".len());
        assert_eq!(list.len(), 9);
        assert!(list.get("list-item-3").is_some());
        list.replace_all((0..30).map(item).collect());
        assert!(list.get("list-item-29").is_some());
    }
}
