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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    pub name: Text,
    pub value: Text,
    pub source: LabelSource,
}

/// Labels with one value per name, sorted by name. The version changes only when the content does.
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
                if *label.value != *value || label.source != source {
                    label.value = value.into();
                    label.source = source;
                    self.version += 1;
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
