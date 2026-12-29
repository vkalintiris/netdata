// SPDX-License-Identifier: GPL-3.0-or-later
//! The labels of hosts and charts.
//!
//! [`Labels`] is a plain value: its owner copies the current set, changes the copy and swaps it in. Readers compare
//! versions to see whether something changed.

mod filter;
mod pair;
mod summary;
#[cfg(test)]
mod tests;

pub use filter::LabelFilter;
use nd_text::{pattern::PatternMatch, pattern::SimplePattern, sanitize};
pub use summary::LabelSummary;

use crate::Text;

/// The sizes of the C buffers: a name has at most 199 bytes, a value 799.
const NAME_SIZE: usize = 200;
const VALUE_SIZE: usize = 800;

/// C uses these bits for its own marks and never keeps them.
const C_MARKS: u32 = 3 << 30;

bitflags::bitflags! {
    /// Where a label came from. The numbers are stored in the metadata database.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct LabelSource: u32 {
        const AUTO = 1;
        const CONFIG = 1 << 1;
        const K8S = 1 << 2;
        const ACLK = 1 << 3;
        /// Kept when the owner replaces its labels.
        const DONT_DELETE = 1 << 29;
    }
}

impl LabelSource {
    /// Marks of this daemon do not count: parents and the database never see them.
    fn is_same_origin(self, other: Self) -> bool {
        (self ^ other).difference(Self::DONT_DELETE).is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    pub name: Text,
    pub value: Text,
    pub source: LabelSource,
}

/// Labels with one value per name, sorted by name.
///
/// The version grows when the content changes, and only then. Change a copy of the current labels, never start a new set
/// for the same object: readers compare versions to see whether something changed.
/// Two sets are equal when their labels are, whatever their versions.
#[derive(Clone, Debug, Default)]
pub struct Labels {
    pub(crate) entries: Vec<Label>,
    pub(crate) version: u64,
}

impl PartialEq for Labels {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl Eq for Labels {}

impl Labels {
    pub fn version(&self) -> u64 {
        self.version
    }
    pub fn iter(&self) -> std::slice::Iter<'_, Label> {
        self.entries.iter()
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn get(&self, name: &str) -> Option<&Text> {
        let at = self.position(name).ok()?;
        self.entries.get(at).map(|label| &label.value)
    }
    fn position(&self, name: &str) -> Result<usize, usize> {
        self.entries
            .binary_search_by(|label| (*label.name).cmp(name))
    }

    /// Takes names and values as they are: callers sanitize first.
    pub fn set(&mut self, name: &str, value: &str, source: LabelSource) {
        self.put(name, value, source);
    }

    /// Sanitizes and sets one label, as everything that arrives from outside must be. An empty value becomes `[none]`.
    /// A name of which nothing is left is logged and refused. True when the set changed.
    pub fn add(
        &mut self,
        name: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
        source: LabelSource,
    ) -> bool {
        let (name, value) = (name.as_ref(), value.as_ref());
        let clean_name = sanitize::label_name(name, NAME_SIZE);
        if clean_name.is_empty() {
            tracing::error!(
                "cannot add name '{}' (value '{}') which is sanitized as empty string",
                String::from_utf8_lossy(name),
                String::from_utf8_lossy(value)
            );
            return false;
        }
        let clean_value = sanitize::label_value(value, VALUE_SIZE);
        // Lossy only for sequences that look like UTF-8 and are not, which C keeps.
        self.put(
            &String::from_utf8_lossy(&clean_name),
            &String::from_utf8_lossy(&clean_value),
            source,
        )
    }

    /// [`add`](Self::add) for a `name=value` or `name:value` text. Either side may be quoted with `'` or `"`, and
    /// inside quotes a backslash takes the next character as it is.
    pub fn add_pair(&mut self, text: impl AsRef<[u8]>, source: LabelSource) -> bool {
        let (name, value) = pair::split(text.as_ref());
        self.add(name, value, source)
    }

    fn put(&mut self, name: &str, value: &str, source: LabelSource) -> bool {
        let source = source.difference(LabelSource::from_bits_retain(C_MARKS));
        let changed = match self.position(name) {
            Ok(at) => match self.entries.get_mut(at) {
                Some(label) => {
                    let new_value = *label.value != *value;
                    let changed = new_value || !label.source.is_same_origin(source);
                    if new_value {
                        label.value = value.into();
                    }
                    label.source = source;
                    changed
                }
                None => false,
            },
            Err(at) => {
                // Millions of sets live long and seldom grow: no spare room.
                self.entries.reserve_exact(1);
                self.entries.insert(
                    at,
                    Label {
                        name: name.into(),
                        value: value.into(),
                        source,
                    },
                );
                true
            }
        };
        self.changed(changed)
    }

    fn changed(&mut self, changed: bool) -> bool {
        self.version += u64::from(changed);
        changed
    }

    /// True when there was such a label. [`LabelSource::DONT_DELETE`] does not protect from this.
    pub fn remove(&mut self, name: &str) -> bool {
        let found = self.position(name).ok();
        if let Some(at) = found {
            self.entries.remove(at);
            self.entries.shrink_to_fit();
        }
        self.changed(found.is_some())
    }

    /// Removes every label. True when there was one.
    pub fn clear(&mut self) -> bool {
        let had = !self.entries.is_empty();
        self.entries = Vec::new();
        self.changed(had)
    }

    /// Sets every label of `other` and keeps the rest. True when the set changed.
    pub fn merge(&mut self, other: &Labels) -> bool {
        let mut changed = false;
        for label in &other.entries {
            changed |= self.put(&label.name, &label.value, label.source);
        }
        changed
    }

    /// Makes the names and values those of `new`. Labels with [`LabelSource::DONT_DELETE`] stay when `new` does not have
    /// their name. A label that keeps its value keeps its source too. True when the set changed.
    pub fn replace_all(&mut self, new: &Labels) -> bool {
        self.replace(new, |_, _| true, true)
    }

    /// Replaces the part of the set that `owns` selects with the part of `new` that it selects, sources included, and
    /// leaves the other labels alone. Selected labels with [`LabelSource::DONT_DELETE`] stay when `new` does not have
    /// their name. True when the set changed.
    pub fn replace_subset(
        &mut self,
        new: &Labels,
        owns: impl Fn(&str, LabelSource) -> bool,
    ) -> bool {
        self.replace(new, owns, false)
    }

    /// Ends one cycle of streamed labels (`CLABEL` lines and `CLABEL_COMMIT`): `streamed` is a set that started empty
    /// and got all labels of the cycle. It replaces this one, except for labels with [`LabelSource::DONT_DELETE`] that
    /// the cycle did not name. True when the set changed.
    pub fn commit(&mut self, streamed: &Labels) -> bool {
        self.replace(streamed, |_, _| true, false)
    }

    fn replace(
        &mut self,
        new: &Labels,
        owns: impl Fn(&str, LabelSource) -> bool,
        keep_sources: bool,
    ) -> bool {
        let mut changed = false;
        let mut result = Vec::with_capacity(new.len().max(self.len()));
        let mut old = std::mem::take(&mut self.entries).into_iter().peekable();
        let stays = |label: &Label| {
            label.source.contains(LabelSource::DONT_DELETE) || !owns(&label.name, label.source)
        };

        for label in new.iter().filter(|label| owns(&label.name, label.source)) {
            while let Some(before) = old.next_if(|before| before.name < label.name) {
                if stays(&before) {
                    result.push(before);
                } else {
                    changed = true;
                }
            }
            let mut label = label.clone();
            match old.next_if(|before| before.name == label.name) {
                Some(before) if before.value == label.value => {
                    if keep_sources {
                        label.source = before.source;
                    } else {
                        changed |= !before.source.is_same_origin(label.source);
                        label.source |= before.source & LabelSource::DONT_DELETE;
                    }
                }
                Some(before) => {
                    changed = true;
                    if !keep_sources {
                        label.source |= before.source & LabelSource::DONT_DELETE;
                    }
                }
                None => changed = true,
            }
            result.push(label);
        }
        for before in old {
            if stays(&before) {
                result.push(before);
            } else {
                changed = true;
            }
        }

        result.shrink_to_fit();
        self.entries = result;
        self.changed(changed)
    }

    /// How many labels have the same name and value in both sets.
    pub fn common_count(&self, other: &Labels) -> usize {
        self.iter()
            .filter(|label| other.get(&label.name) == Some(&label.value))
            .count()
    }

    /// Matches the names only. A negative word does not decide: the answer is never `Negative`.
    pub fn match_names(&self, pattern: &SimplePattern) -> PatternMatch {
        if self.iter().any(|label| pattern.matches(&*label.name)) {
            PatternMatch::Positive
        } else {
            PatternMatch::NotMatched
        }
    }

    /// Matches `name`, `separator`, `value`, and then the name alone, label by label in the order of names. The first
    /// label that a word matches decides; a negative word counts only against the whole pair.
    pub fn match_pairs(&self, pattern: &SimplePattern, separator: char) -> PatternMatch {
        let mut pair = String::new();
        for label in self.iter() {
            pair.clear();
            pair.push_str(&label.name);
            pair.push(separator);
            pair.push_str(&label.value);
            match pattern.check(&pair) {
                PatternMatch::NotMatched if pattern.matches(&*label.name) => {
                    return PatternMatch::Positive;
                }
                PatternMatch::NotMatched => {}
                decided => return decided,
            }
        }
        PatternMatch::NotMatched
    }

    /// Full text search: adds to `found` the labels whose name or value matches, and returns the number of matches.
    pub fn search(&self, pattern: &SimplePattern, found: &mut LabelSummary) -> usize {
        let mut matches = 0;
        for label in self.iter() {
            let hits = usize::from(pattern.matches(&*label.name))
                + usize::from(pattern.matches(&*label.value));
            if hits > 0 {
                found.insert(&label.name, &label.value);
            }
            matches += hits;
        }
        matches
    }

    /// One JSON member per label, into the object that is open.
    pub fn write_json(&self, json: &mut nd_text::json::JsonWriter) {
        for label in self.iter() {
            json.member_add_string(&*label.name, &*label.value);
        }
    }
}
