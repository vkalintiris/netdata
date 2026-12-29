// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    borrow::Borrow,
    fmt,
    ops::Deref,
    sync::{Arc, LazyLock},
};

use parking_lot::Mutex;
use rustc_hash::{FxBuildHasher, FxHashSet};
use std::hash::BuildHasher;

const SHARDS: usize = 64;
type Shard = Mutex<FxHashSet<Arc<str>>>;

/// The one global of the daemon: a cache without meaning of its own. The same few names repeat over millions of
/// dimensions, so equal texts share one allocation.
static INTERNED: LazyLock<[Shard; SHARDS]> =
    LazyLock::new(|| std::array::from_fn(|_| Shard::default()));

/// An interned, immutable string.
#[derive(Clone, Eq, PartialOrd, Ord)]
pub struct Text(Arc<str>);

impl Text {
    pub fn new(text: &str) -> Self {
        let mut shard = Self::shard(text).lock();
        if let Some(known) = shard.get(text) {
            return Self(known.clone());
        }
        let text: Arc<str> = text.into();
        shard.insert(text.clone());
        Self(text)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn shard(text: &str) -> &'static Shard {
        &INTERNED[(FxBuildHasher.hash_one(text) >> 57) as usize % SHARDS]
    }
}

impl Drop for Text {
    fn drop(&mut self) {
        // Two references are this one and that of the cache. New ones are only made under the lock of the shard or
        // from a living `Text`, so the count is checked again there.
        if Arc::strong_count(&self.0) == 2 {
            let mut shard = Self::shard(&self.0).lock();
            if Arc::strong_count(&self.0) == 2 {
                shard.remove(&*self.0);
            }
        }
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0 == other.0
    }
}
impl std::hash::Hash for Text {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}
impl Default for Text {
    fn default() -> Self {
        Self::new("")
    }
}
impl Deref for Text {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}
impl Borrow<str> for Text {
    fn borrow(&self) -> &str {
        &self.0
    }
}
impl From<&str> for Text {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}
impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}
impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_texts_share_memory_and_the_last_one_frees_it() {
        let name = "a name that only this test uses";
        let first = Text::new(name);
        let second = Text::new(name);
        assert!(Arc::ptr_eq(&first.0, &second.0));
        drop(first);
        assert!(Text::shard(name).lock().contains(name));
        drop(second);
        assert!(!Text::shard(name).lock().contains(name));
    }

    #[test]
    fn threads_that_race_on_one_text_leave_nothing_behind() {
        let name = "a name that threads race on";
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| (0..20_000).for_each(|_| assert_eq!(&*Text::new(name), name)));
            }
        });
        // Two last holders can both see a count of three and leave the entry; the next drop collects it.
        drop(Text::new(name));
        assert!(!Text::shard(name).lock().contains(name));
    }
}
