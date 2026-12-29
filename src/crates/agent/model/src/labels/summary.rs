// SPDX-License-Identifier: GPL-3.0-or-later
//! The distinct values of each label name over many sets (`rrdlabels-aggregated.c`).

use std::collections::{BTreeMap, BTreeSet};

use nd_text::json::JsonWriter;

use super::Labels;
use crate::Text;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LabelSummary {
    values: BTreeMap<Text, BTreeSet<Text>>,
}

impl LabelSummary {
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn add(&mut self, labels: &Labels) {
        for label in labels.iter() {
            self.insert(&label.name, &label.value);
        }
    }

    pub(super) fn insert(&mut self, name: &Text, value: &Text) {
        self.values
            .entry(name.clone())
            .or_default()
            .insert(value.clone());
    }

    pub fn merge(&mut self, other: &LabelSummary) {
        for (name, values) in &other.values {
            self.values
                .entry(name.clone())
                .or_default()
                .extend(values.iter().cloned());
        }
    }

    /// `"key": {"name": ["value", ...], ...}`. A name with more values than the `limit` shows `limit - 1` of them and
    /// then how many are left out; a limit of zero is none.
    pub fn write_json(&self, json: &mut JsonWriter, key: &str, limit: usize) {
        json.member_add_object(key);
        for (name, values) in &self.values {
            json.member_add_array(&**name);
            let is_cut = limit > 0 && values.len() > limit;
            let shown = if is_cut { limit - 1 } else { values.len() };
            for value in values.iter().take(shown) {
                json.add_array_item_string(&**value);
            }
            if is_cut {
                json.add_array_item_string(format!("... {} values more", values.len() - shown));
            }
            json.array_close();
        }
        json.object_close();
    }
}
