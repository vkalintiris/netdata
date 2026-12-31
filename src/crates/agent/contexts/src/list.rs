// SPDX-License-Identifier: GPL-3.0-or-later
//! The list that holds contexts, instances and metrics: ids are unique, the order of arrival is kept, and readers take a
//! snapshot that does not block collectors.

use std::{
    hash::{BuildHasher, Hasher},
    sync::Arc,
};

use hashbrown::HashTable;
use nd_model::Text;
use parking_lot::Mutex;
use rustc_hash::FxBuildHasher;

/// Shorter lists are searched one by one: most charts have few dimensions, and an index would cost more than they do.
const INDEXED_FROM: usize = 16;
/// A list that became shorter than this gives its index back.
const INDEXED_UNTIL: usize = 8;
/// The most items that one change copies.
const CHUNK: usize = 256;
/// Removals of many items let others in between.
const REMOVED_AT_ONCE: usize = 64;

pub(crate) trait Named {
    fn id(&self) -> &Text;
}

/// Shared objects with unique ids, in the order they came: it is visible in answers.
///
/// Readers take a [`Snapshot`], which costs one reference and holds up nobody. A change copies what it touches while a
/// snapshot of it is alive: never more than a chunk of a long list, because collectors wait for it.
pub(crate) struct List<T>(Mutex<Items<T>>);

enum Items<T> {
    Few(Arc<Vec<Arc<T>>>),
    Many(Box<Many<T>>),
}

struct Many<T> {
    /// Never empty ones.
    chunks: Arc<Vec<Chunk<T>>>,
    index: HashTable<Entry<T>>,
    next_number: u64,
}

/// Neighbours in the list.
pub(crate) struct Chunk<T> {
    /// Its items have numbers from here to the first one of the next chunk.
    first_number: u64,
    items: Arc<Vec<Arc<T>>>,
}

struct Entry<T> {
    /// Kept, so that a growing index does not have to look at all ids.
    hash: u64,
    /// Items are numbered in their order. It leads to the chunk, and removals of others do not change it.
    number: u64,
    item: Arc<T>,
}

/// The list as it was at one moment.
pub(crate) enum Snapshot<T> {
    Few(Arc<Vec<Arc<T>>>),
    Many(Arc<Vec<Chunk<T>>>),
}

impl<T> Clone for Chunk<T> {
    fn clone(&self) -> Self {
        Self {
            first_number: self.first_number,
            items: self.items.clone(),
        }
    }
}

impl<T> Default for List<T> {
    fn default() -> Self {
        Self(Mutex::new(Items::Few(Arc::default())))
    }
}

impl<T> Snapshot<T> {
    fn chunk(&self, at: usize) -> Option<&[Arc<T>]> {
        match self {
            Self::Few(items) => (at == 0).then_some(items),
            Self::Many(chunks) => chunks.get(at).map(|chunk| &**chunk.items),
        }
    }
    pub fn iter(&self) -> impl Iterator<Item = &Arc<T>> {
        (0..).map_while(|at| self.chunk(at)).flatten()
    }
    pub fn is_empty(&self) -> bool {
        self.iter().next().is_none()
    }
    /// Those that pass, without borrowing from the snapshot.
    pub fn into_filtered(self, passes: impl Fn(&T) -> bool) -> impl Iterator<Item = Arc<T>> {
        let (mut chunk, mut at) = (0, 0);
        std::iter::from_fn(move || {
            loop {
                let Some(item) = self.chunk(chunk)?.get(at) else {
                    (chunk, at) = (chunk + 1, 0);
                    continue;
                };
                at += 1;
                if passes(item) {
                    return Some(item.clone());
                }
            }
        })
    }
}

fn hash(id: &str) -> u64 {
    let mut hasher = FxBuildHasher.build_hasher();
    hasher.write(id.as_bytes());
    hasher.finish()
}

impl<T: Named> Many<T> {
    fn new(items: &[Arc<T>]) -> Self {
        let mut many = Self {
            chunks: Arc::default(),
            index: HashTable::with_capacity(items.len()),
            next_number: 0,
        };
        items.iter().for_each(|item| many.push(item.clone()));
        many
    }
    fn find(&self, id: &str) -> Option<&Entry<T>> {
        self.index.find(hash(id), |entry| **entry.item.id() == *id)
    }
    fn push(&mut self, item: Arc<T>) {
        let number = self.next_number;
        self.next_number += 1;
        let hash = hash(item.id());
        let entry = Entry {
            hash,
            number,
            item: item.clone(),
        };
        self.index.insert_unique(hash, entry, |entry| entry.hash);
        let chunks = Arc::make_mut(&mut self.chunks);
        match chunks.last_mut() {
            Some(chunk) if chunk.items.len() < CHUNK => Arc::make_mut(&mut chunk.items).push(item),
            _ => chunks.push(Chunk {
                first_number: number,
                items: Arc::new(vec![item]),
            }),
        }
    }
    /// Its chunk, and the place in it.
    fn locate(&self, number: u64, item: &Arc<T>) -> Option<(usize, usize)> {
        let after = self
            .chunks
            .partition_point(|chunk| chunk.first_number <= number);
        let chunk = after.checked_sub(1)?;
        let items = &self.chunks.get(chunk)?.items;
        let at = items.iter().position(|known| Arc::ptr_eq(known, item))?;
        Some((chunk, at))
    }
    /// Takes the place of the item with the same id, if there is one.
    fn replace(&mut self, item: &Arc<T>) -> Option<Arc<T>> {
        let Entry {
            number,
            item: before,
            ..
        } = self.find(item.id())?;
        let (chunk, at) = self.locate(*number, before)?;
        let hash = hash(item.id());
        let entry = self
            .index
            .find_mut(hash, |entry| entry.item.id() == item.id())?;
        let before = std::mem::replace(&mut entry.item, item.clone());
        let chunk = Arc::make_mut(&mut self.chunks).get_mut(chunk)?;
        if let Some(place) = Arc::make_mut(&mut chunk.items).get_mut(at) {
            *place = item.clone();
        }
        Some(before)
    }
    fn remove(&mut self, item: &Arc<T>) -> bool {
        let found = self
            .index
            .find_entry(hash(item.id()), |entry| Arc::ptr_eq(&entry.item, item));
        let Ok(found) = found else { return false };
        let (Entry { number, .. }, _) = found.remove();
        let Some((at, place)) = self.locate(number, item) else {
            return false;
        };
        let chunks = Arc::make_mut(&mut self.chunks);
        let Some(chunk) = chunks.get_mut(at) else {
            return false;
        };
        let items = Arc::make_mut(&mut chunk.items);
        items.remove(place);
        let left = items.len();
        // Together with the one before when there is much room: a long list does not become a list of short chunks.
        let before = at.checked_sub(1).and_then(|before| chunks.get(before));
        if left == 0 {
            chunks.remove(at);
        } else if let Some(before) = before
            && before.items.len() + left <= CHUNK / 2
        {
            let gone = chunks.remove(at);
            if let Some(before) = chunks.get_mut(at - 1) {
                Arc::make_mut(&mut before.items).extend(gone.items.iter().cloned());
            }
        }
        true
    }
}

impl<T: Named> Items<T> {
    fn new(items: Vec<Arc<T>>) -> Self {
        if items.len() < INDEXED_FROM {
            Self::Few(Arc::new(items))
        } else {
            Self::Many(Box::new(Many::new(&items)))
        }
    }
    fn len(&self) -> usize {
        match self {
            Self::Few(items) => items.len(),
            Self::Many(many) => many.index.len(),
        }
    }
    fn snapshot(&self) -> Snapshot<T> {
        match self {
            Self::Few(items) => Snapshot::Few(items.clone()),
            Self::Many(many) => Snapshot::Many(many.chunks.clone()),
        }
    }
    fn get(&self, id: &str) -> Option<&Arc<T>> {
        match self {
            Self::Few(items) => items.iter().find(|item| **item.id() == *id),
            Self::Many(many) => many.find(id).map(|entry| &entry.item),
        }
    }
    fn push(&mut self, item: Arc<T>) {
        match self {
            Self::Few(items) => {
                Arc::make_mut(items).push(item);
                if items.len() >= INDEXED_FROM {
                    *self = Self::Many(Box::new(Many::new(items)));
                }
            }
            Self::Many(many) => many.push(item),
        }
    }
    fn replace(&mut self, item: &Arc<T>) -> Option<Arc<T>> {
        match self {
            Self::Few(items) => {
                let at = items.iter().position(|known| known.id() == item.id())?;
                let place = Arc::make_mut(items).get_mut(at)?;
                Some(std::mem::replace(place, item.clone()))
            }
            Self::Many(many) => many.replace(item),
        }
    }
    fn remove(&mut self, item: &Arc<T>) -> bool {
        match self {
            Self::Few(items) => {
                let at = items.iter().position(|known| Arc::ptr_eq(known, item));
                if let Some(at) = at {
                    Arc::make_mut(items).remove(at);
                }
                at.is_some()
            }
            Self::Many(many) => {
                let removed = many.remove(item);
                if many.index.len() < INDEXED_UNTIL {
                    let left = self.snapshot().iter().cloned().collect();
                    *self = Self::Few(Arc::new(left));
                }
                removed
            }
        }
    }
}

impl<T: Named> List<T> {
    pub fn snapshot(&self) -> Snapshot<T> {
        self.0.lock().snapshot()
    }
    pub fn len(&self) -> usize {
        self.0.lock().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn get(&self, id: &str) -> Option<Arc<T>> {
        self.0.lock().get(id).cloned()
    }
    pub fn get_or_insert(&self, id: &str, make: impl FnOnce() -> Arc<T>) -> (Arc<T>, bool) {
        let mut items = self.0.lock();
        if let Some(known) = items.get(id) {
            return (known.clone(), false);
        }
        let made = make();
        items.push(made.clone());
        (made, true)
    }
    /// Takes the place of the item with the same id, or goes to the end. Returns the item it replaced.
    pub fn put(&self, item: Arc<T>) -> Option<Arc<T>> {
        let mut items = self.0.lock();
        let before = items.replace(&item);
        if before.is_none() {
            items.push(item);
        }
        before
    }
    /// When it is not going to grow soon.
    pub fn shrink(&self) {
        if let Items::Few(items) = &mut *self.0.lock()
            && items.capacity() > items.len()
        {
            Arc::make_mut(items).shrink_to_fit();
        }
    }
    pub fn replace_all(&self, items: Vec<Arc<T>>) {
        let items = Items::new(items);
        // The old ones may be the last references to very many objects: they are freed after the lock.
        let old = std::mem::replace(&mut *self.0.lock(), items);
        drop(old);
    }
    /// Those that are still in it. Another item with the same id stays. False when none of them was there.
    pub fn remove(&self, gone: &[Arc<T>]) -> bool {
        let mut any = false;
        for some in gone.chunks(REMOVED_AT_ONCE) {
            let mut items = self.0.lock();
            some.iter().for_each(|item| any |= items.remove(item));
        }
        any
    }
    /// Returns the removed ones. It looks at all of them in one go, so it is not for lists that can be long and that
    /// collectors need.
    pub fn remove_if(&self, remove: impl Fn(&T) -> bool) -> Vec<Arc<T>> {
        let mut items = self.0.lock();
        let gone: Vec<_> = items.snapshot().into_filtered(remove).collect();
        for item in &gone {
            items.remove(item);
        }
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
        assert_eq!(before.iter().count(), 100);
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

        // By identity: another one with the same id stays.
        let ours: Vec<_> = [25, 3]
            .map(|n| list.get(&format!("list-item-{n}")).unwrap())
            .into();
        list.put(item(3));
        list.remove(&ours);
        assert_eq!(list.len(), 29);
        assert!(list.get("list-item-3").is_some() && list.get("list-item-25").is_none());
        assert_eq!(&*list.get("list-item-29").unwrap().0, "list-item-29");
        list.put(item(26));
        assert_eq!(list.len(), 29);
    }

    /// Against a plain list, with chunks that fill, shrink, join and go.
    #[test]
    fn long_lists_are_what_a_plain_list_is() {
        let list = List::default();
        let mut plain: Vec<Arc<Item>> = Vec::new();
        let is_same = |list: &List<Item>, plain: &[Arc<Item>]| {
            let snapshot = list.snapshot();
            snapshot.iter().count() == plain.len()
                && snapshot.iter().zip(plain).all(|(a, b)| Arc::ptr_eq(a, b))
                && list.len() == plain.len()
        };
        let mut seed = 1u64;
        let mut random = |below: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as usize % below
        };
        // It grows, and then goes down to nothing.
        for (round, share) in [(0..4000, 80), (4000..10_000, 45), (10_000..16_000, 5)] {
            for n in round {
                let kept = (n % 7 == 0).then(|| (list.snapshot(), plain.clone()));
                if random(100) < share || plain.is_empty() {
                    let new = item(n);
                    list.put(new.clone());
                    plain.push(new);
                } else if random(4) == 0 {
                    let at = random(plain.len());
                    let new = Arc::new(Item(plain[at].0.clone()));
                    assert!(Arc::ptr_eq(&list.put(new.clone()).unwrap(), &plain[at]));
                    plain[at] = new;
                } else {
                    // Neighbours, as they often go together.
                    let from = random(plain.len());
                    let to = plain.len().min(from + 1 + random(40));
                    let gone: Vec<_> = plain.drain(from..to).collect();
                    list.remove(&gone);
                    assert!(list.get(&gone[0].0).is_none());
                }
                if let Some((snapshot, then)) = kept {
                    assert!(snapshot.iter().zip(&then).all(|(a, b)| Arc::ptr_eq(a, b)));
                    assert!(is_same(&list, &plain));
                }
                if let Some(some) = plain.get(random(plain.len().max(1))) {
                    assert!(Arc::ptr_eq(&list.get(&some.0).unwrap(), some));
                }
                if let Items::Many(many) = &*list.0.lock() {
                    let lengths: Vec<_> = many.chunks.iter().map(|c| c.items.len()).collect();
                    assert!(lengths.iter().all(|len| (1..=CHUNK).contains(len)));
                }
            }
        }
        assert!(is_same(&list, &plain));
    }

    /// A collector adds while somebody reads: it must not copy the whole list.
    #[test]
    fn a_change_copies_one_chunk() {
        let list = List::default();
        list.replace_all((0..10 * CHUNK).map(item).collect());
        let before = list.snapshot();
        let first = list.get("list-item-0").unwrap();
        // Held by the list and the index, which share their chunk with the snapshot, and by us.
        assert_eq!(Arc::strong_count(&first), 3);
        list.put(item(10 * CHUNK));
        list.remove(&[list.get(&format!("list-item-{}", 5 * CHUNK)).unwrap()]);
        assert_eq!(Arc::strong_count(&first), 3);
        assert_eq!(before.iter().count(), 10 * CHUNK);
        assert_eq!(list.len(), 10 * CHUNK);
    }
}
