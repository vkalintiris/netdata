// SPDX-License-Identifier: GPL-3.0-or-later
//! Any other pattern is PCRE2, and its named groups are the fields. A group that took no part in the match is a
//! field with an empty value, so rewrite rules still see it.

use super::{MAX_KEY, journal_byte};
use crate::fields::{FieldId, Fields};
use crate::pattern::Pattern;
use std::collections::BTreeMap;

pub struct Groups {
    pattern: Pattern,
    /// For each name of the pattern: its field, and the groups that have the name.
    groups: Vec<(FieldId, Vec<usize>)>,
}

impl Groups {
    pub fn new(pattern: &str, prefix: &[u8], fields: &mut Fields) -> Result<Self, String> {
        let pattern = Pattern::new(pattern)?;

        // sorted by name: when two names give one key, the later one wins
        let mut names: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (group, name) in pattern.group_names().iter().enumerate() {
            if let Some(name) = name {
                names.entry(name).or_default().push(group);
            }
        }
        let groups = names
            .into_iter()
            .map(|(name, groups)| {
                let mut key = prefix.to_vec();
                key.extend(name.bytes().map(journal_byte));
                key.truncate(MAX_KEY);
                (fields.id(&key), groups)
            })
            .collect();

        Ok(Self { pattern, groups })
    }

    pub fn extract(&mut self, line: &[u8], fields: &mut Fields) -> Result<(), String> {
        self.pattern.try_match(line)?;
        for (id, groups) in &self.groups {
            let value = groups
                .iter()
                .find_map(|&group| self.pattern.group(line, group))
                .unwrap_or_default();
            fields.set_from_line(fields.renamed(*id), value);
        }
        Ok(())
    }
}
