// SPDX-License-Identifier: GPL-3.0-or-later
use crate::Text;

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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Labels {
    pub(crate) entries: Vec<Label>,
    pub(crate) version: u64,
}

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
        let at = self
            .entries
            .binary_search_by(|label| (*label.name).cmp(name))
            .ok()?;
        Some(&self.entries[at].value)
    }
    /// Takes names and values as they are: callers sanitize first.
    pub fn set(&mut self, name: &str, value: &str, source: LabelSource) {
        match self
            .entries
            .binary_search_by(|label| (*label.name).cmp(name))
        {
            Ok(at) => {
                let label = &mut self.entries[at];
                if *label.value != *value || !label.source.is_same_origin(source) {
                    label.value = value.into();
                    label.source = source;
                    self.version += 1;
                } else {
                    label.source = source;
                }
            }
            Err(at) => {
                self.entries.insert(
                    at,
                    Label {
                        name: name.into(),
                        value: value.into(),
                        source,
                    },
                );
                self.version += 1;
            }
        }
    }
}
