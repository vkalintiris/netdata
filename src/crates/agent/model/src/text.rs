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

/// With more references than this, a text cannot be dropped by its last two holders at once.
const SURELY_SHARED: usize = 4096;

/// An interned, immutable string.
#[derive(Clone, Eq, PartialOrd, Ord)]
pub struct Text(
    /// None only while it is dropped.
    Option<Arc<str>>,
);

impl Text {
    pub fn new(text: &str) -> Self {
        let mut shard = Self::shard(text).lock();
        if let Some(known) = shard.get(text) {
            return Self(Some(known.clone()));
        }
        let text: Arc<str> = text.into();
        shard.insert(text.clone());
        Self(Some(text))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_deref().unwrap_or_default()
    }

    fn shard(text: &str) -> &'static Shard {
        // The set uses the highest and the lowest bits.
        &INTERNED[(FxBuildHasher.hash_one(text) >> 40) as usize % SHARDS]
    }
}

impl Drop for Text {
    fn drop(&mut self) {
        let Some(text) = self.0.take() else { return };
        if Arc::strong_count(&text) > SURELY_SHARED {
            return;
        }
        // Dropped under the lock, so that of two last holders one sees that only the cache is left.
        let mut shard = Self::shard(&text).lock();
        if Arc::strong_count(&text) == 2 {
            shard.remove(&*text);
        }
        drop(text);
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.as_str(), other.as_str()) || self.as_str() == other.as_str()
    }
}
impl std::hash::Hash for Text {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}
impl Default for Text {
    fn default() -> Self {
        static EMPTY: LazyLock<Text> = LazyLock::new(|| Text::new(""));
        EMPTY.clone()
    }
}
impl Deref for Text {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}
impl Borrow<str> for Text {
    fn borrow(&self) -> &str {
        self.as_str()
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
        assert!(std::ptr::eq(first.as_str(), second.as_str()));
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
        assert!(!Text::shard(name).lock().contains(name));
    }
}
