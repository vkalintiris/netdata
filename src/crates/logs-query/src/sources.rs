// SPDX-License-Identifier: GPL-3.0-or-later
//! The sources of rows that a user can select, one by one or in groups.

use crate::request::string_array;
use crate::text::{human_binary_size, human_duration_seconds};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The member of a request with the selected sources.
pub(crate) const SOURCES_PARAM: &str = "__logs_sources";

/// The bit of the group that has every source.
pub const ALL_SOURCES: u64 = 1;

/// The sources of a request.
#[derive(Debug, Clone, Default)]
pub struct SourceSelection {
    /// The bits of the selected groups.
    pub groups: u64,
    /// Names, which may have `*` in place of any text.
    pub names: Vec<String>,
}

impl SourceSelection {
    pub(crate) fn parse(selections: Option<&Value>, groups: &[(&str, u64)]) -> Self {
        let values = selections
            .and_then(Value::as_object)
            .and_then(|selections| string_array(selections.get(SOURCES_PARAM)));
        let Some(values) = values else {
            return Self {
                groups: ALL_SOURCES,
                names: Vec::new(),
            };
        };
        let mut selection = Self::default();
        for value in values {
            match groups.iter().find(|(name, _)| *name == value) {
                Some((_, bits)) => selection.groups |= bits,
                None => selection.names.push(value),
            }
        }
        selection
    }

    /// `names` are all the names that the source can be selected by, besides its groups.
    pub fn includes<'a>(&self, groups: u64, names: impl IntoIterator<Item = &'a str>) -> bool {
        let nothing_is_selected = self.groups == 0 && self.names.is_empty();
        nothing_is_selected
            || self.groups & (ALL_SOURCES | groups) != 0
            || names.into_iter().any(|name| {
                self.names
                    .iter()
                    .any(|pattern| wildcard_matches(pattern, name))
            })
    }
}

/// What is known about a source without reading it.
#[derive(Debug, Clone, Copy, Default)]
pub struct SourceFacts {
    pub size: u64,
    pub entries: u64,
    pub first_usec: Option<u64>,
    pub last_usec: Option<u64>,
}

/// The facts of all the sources behind one choice.
#[derive(Debug, Default)]
pub struct SourceSummary {
    count: u64,
    facts: SourceFacts,
}

impl SourceSummary {
    pub fn add(&mut self, facts: &SourceFacts) {
        let total = &mut self.facts;
        self.count = self.count.saturating_add(1);
        total.size = total.size.saturating_add(facts.size);
        total.entries = total.entries.saturating_add(facts.entries);
        total.first_usec = match (total.first_usec, facts.first_usec) {
            (Some(total), Some(first)) => Some(total.min(first)),
            (total, first) => total.or(first),
        };
        total.last_usec = total.last_usec.max(facts.last_usec);
    }

    /// `noun` is the word for one and for more sources.
    pub fn info(&self, noun: (&str, &str)) -> String {
        let facts = &self.facts;
        let coverage = match (facts.first_usec, facts.last_usec) {
            (Some(first), Some(last)) if last >= first.saturating_add(1_000_000) => {
                human_duration_seconds((last - first) / 1_000_000)
            }
            _ => "off".to_string(),
        };
        let entries = match facts.entries {
            0 => String::new(),
            entries => format!(", having {entries} entries"),
        };
        let last_entry = facts
            .last_usec
            .and_then(|usec| DateTime::<Utc>::from_timestamp((usec / 1_000_000) as i64, 0))
            .map(|datetime| datetime.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            .unwrap_or_else(|| "unknown".to_string());
        format!(
            "{} {}, total size {}, covering {coverage}{entries}, last entry at {last_entry}",
            self.count,
            if self.count == 1 { noun.0 } else { noun.1 },
            human_binary_size(facts.size),
        )
    }

    fn option(&self, id: &str, noun: (&str, &str)) -> Value {
        json!({
            "id": id,
            "name": id,
            "info": self.info(noun),
            "pill": human_binary_size(self.facts.size),
        })
    }
}

/// The choices of the selector of sources: the groups that have any, then the names.
#[derive(Debug)]
pub struct SourceChoices {
    groups: Vec<(&'static str, u64, SourceSummary)>,
    names: BTreeMap<String, SourceSummary>,
}

impl SourceChoices {
    pub fn new(groups: &[(&'static str, u64)]) -> Self {
        Self {
            groups: groups
                .iter()
                .map(|(name, bits)| (*name, *bits, SourceSummary::default()))
                .collect(),
            names: BTreeMap::new(),
        }
    }

    pub fn add<'a>(
        &mut self,
        groups: u64,
        names: impl IntoIterator<Item = &'a str>,
        facts: &SourceFacts,
    ) {
        for (_, bits, summary) in &mut self.groups {
            if (groups | ALL_SOURCES) & *bits != 0 {
                summary.add(facts);
            }
        }
        for name in names {
            if let Some(summary) = self.names.get_mut(name) {
                summary.add(facts);
            } else {
                self.names.entry(name.to_string()).or_default().add(facts);
            }
        }
    }

    pub fn options(&self, noun: (&str, &str)) -> Vec<Value> {
        let groups = self
            .groups
            .iter()
            .filter(|(_, _, summary)| summary.count != 0)
            .map(|(name, _, summary)| summary.option(name, noun));
        let names = self
            .names
            .iter()
            .map(|(name, summary)| summary.option(name, noun));
        groups.chain(names).collect()
    }
}

/// Matches a source name that may have `*` in place of any text, such as `remote-*`.
fn wildcard_matches(pattern: &str, text: &str) -> bool {
    let Some((prefix, rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let Some(mut text) = text.strip_prefix(prefix) else {
        return false;
    };
    let mut parts: Vec<&str> = rest.split('*').collect();
    let suffix = parts.pop().unwrap_or_default();
    for part in parts {
        let Some(position) = text.find(part) else {
            return false;
        };
        text = text.get(position + part.len()..).unwrap_or_default();
    }
    text.ends_with(suffix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_may_have_wildcards() {
        for (pattern, name, matches) in [
            ("a-b", "a-b", true),
            ("a-b", "a-bc", false),
            ("a-*", "a-bc", true),
            ("*c", "a-bc", true),
            ("a*b*c", "a-bxbc", true),
            ("a*b*c", "a-c", false),
            ("*", "", true),
        ] {
            assert_eq!(wildcard_matches(pattern, name), matches, "{pattern} {name}");
        }
    }

    #[test]
    fn a_source_is_selected_by_group_or_name() {
        let groups = [("all", ALL_SOURCES), ("remote", 2)];
        let selection =
            SourceSelection::parse(Some(&json!({SOURCES_PARAM: ["remote", "sys*"]})), &groups);
        assert!(selection.includes(2, []));
        assert!(selection.includes(4, ["system"]));
        assert!(selection.includes(4, ["other", "system"]));
        assert!(!selection.includes(4, ["other"]));
        assert!(SourceSelection::parse(None, &groups).includes(4, []));
    }

    #[test]
    fn choices_sum_up_their_sources() {
        let mut choices = SourceChoices::new(&[("all", ALL_SOURCES), ("two", 2), ("none", 4)]);
        for (groups, name, seconds) in [(2, "b", 100), (8, "a", 160)] {
            choices.add(
                groups,
                [name],
                &SourceFacts {
                    size: 1024,
                    entries: 5,
                    first_usec: Some(seconds * 1_000_000),
                    last_usec: Some((seconds + 60) * 1_000_000),
                },
            );
        }
        let options = choices.options(("channel", "channels"));
        let ids: Vec<_> = options.iter().map(|option| &option["id"]).collect();
        assert_eq!(ids, ["all", "two", "a", "b"]);
        let info = options[0]["info"].as_str().unwrap();
        assert!(info.starts_with("2 channels, total size "), "{info}");
        assert!(info.contains(", having 10 entries, last entry at 1970-01-01T00:03:40Z"));
        assert!(
            options[1]["info"]
                .as_str()
                .unwrap()
                .starts_with("1 channel,")
        );
    }

    #[test]
    fn a_source_covers_no_time_below_one_second() {
        let info = |usec: u64| {
            let mut summary = SourceSummary::default();
            summary.add(&SourceFacts {
                first_usec: Some(1_700_000_000_000_000),
                last_usec: Some(1_700_000_000_000_000 + usec),
                ..SourceFacts::default()
            });
            summary.info(("file", "files"))
        };
        assert!(info(999_999).contains("covering off"));
        assert!(info(1_000_000).contains("covering 1s"));
    }
}
