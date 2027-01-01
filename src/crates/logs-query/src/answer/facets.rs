// SPDX-License-Identifier: GPL-3.0-or-later
//! The facets of a table: fields with their values and how many rows have each.

use super::columns::{display_order, reorder_key, string_fields};
use crate::presentation::{OptionOrder, Presentation};
use crate::{MAX_VALUE_LENGTH, UNSET_VALUE, cut_value};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::BTreeMap;

/// The number of rows of each value of each field.
pub type Facets = BTreeMap<Vec<u8>, BTreeMap<Vec<u8>, u64>>;

/// The id that clients know for the empty value, and the text shown for it.
const EMPTY_VALUE_ID: &str = "CzGfAU2z3TC";
const EMPTY_VALUE_NAME: &str = "[unavailable field]";

/// True when a row has the field.
pub fn has_values(values: &BTreeMap<Vec<u8>, u64>) -> bool {
    values
        .keys()
        .any(|value| !value.is_empty() && value != UNSET_VALUE)
}

pub fn add_facet_count(target: &mut BTreeMap<Vec<u8>, u64>, value: &[u8], count: u64) {
    // A row with an empty value counts as a row without the field.
    let value = if value.is_empty() && count != 0 {
        UNSET_VALUE
    } else {
        value
    };
    *target
        .entry(cut_value(value, MAX_VALUE_LENGTH).to_vec())
        .or_default() += count;
}

pub(super) fn facets_json(
    reported: &[Vec<u8>],
    facets: &Facets,
    presentation: &dyn Presentation,
) -> Value {
    let orders = display_order(&string_fields(reported));
    reported
        .iter()
        .map(|field| {
            let name = String::from_utf8_lossy(field).into_owned();
            let options = facets
                .get(field)
                .map(|values| options_json(&name, values, presentation))
                .unwrap_or_default();
            json!({
                "id": name,
                "name": name,
                "order": orders.get(&name).copied().unwrap_or(0),
                "options": options,
            })
        })
        .collect()
}

fn options_json(
    field: &str,
    values: &BTreeMap<Vec<u8>, u64>,
    presentation: &dyn Presentation,
) -> Vec<Value> {
    let is_listed = |value: &[u8], count: u64| match value {
        b"" => count == 0,
        UNSET_VALUE => count != 0 && presentation.lists_unset(),
        _ => true,
    };
    let mut options: Vec<Value> = values
        .iter()
        .filter(|(value, count)| is_listed(value, **count))
        .map(|(value, count)| {
            if value.is_empty() {
                return json!({
                    "id": EMPTY_VALUE_ID,
                    "name": EMPTY_VALUE_NAME,
                    "count": count,
                });
            }
            json!({
                "id": String::from_utf8_lossy(value),
                "name": presentation.option_name(field, value),
                "count": count,
            })
        })
        .collect();
    sort_options(presentation.option_order(field), &mut options);
    for (index, option) in options.iter_mut().enumerate() {
        option["order"] = Value::from(index + 1);
    }
    options
}

fn sort_options(order: OptionOrder, options: &mut [Value]) {
    let by = if order == OptionOrder::Value {
        "id"
    } else {
        "name"
    };
    let text = |option: &Value| option[by].as_str().unwrap_or_default().to_string();
    let is_number = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if options.iter().all(|option| is_number(&text(option))) {
        options.sort_by_cached_key(|option| {
            let digits = text(option).trim_start_matches('0').to_string();
            (digits.len(), digits)
        });
    } else {
        options.sort_by_cached_key(|option| {
            let text = text(option);
            (reorder_key(&text), text)
        });
    }
    if order == OptionOrder::Count {
        options.sort_by_key(|option| Reverse(option["count"].as_u64()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::ColumnStyle;

    struct Plain(OptionOrder);

    impl Presentation for Plain {
        fn column(&self, _field: &str) -> ColumnStyle {
            ColumnStyle::default()
        }

        fn option_order(&self, _field: &str) -> OptionOrder {
            self.0
        }

        fn lists_unset(&self) -> bool {
            self.0 == OptionOrder::Count
        }
    }

    fn ids(order: OptionOrder, values: &[(&str, u64)]) -> Vec<String> {
        let mut counts = BTreeMap::new();
        for (value, count) in values {
            add_facet_count(&mut counts, value.as_bytes(), *count);
        }
        options_json("F", &counts, &Plain(order))
            .iter()
            .map(|option| option["id"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn options_are_in_the_order_that_was_asked_for() {
        let numbers = [("10", 1), ("9", 1), ("-", 4)];
        assert_eq!(ids(OptionOrder::Value, &numbers), ["9", "10"]);
        let words = [("b", 1), ("_a", 1), ("-", 4), ("c", 9)];
        assert_eq!(ids(OptionOrder::Value, &words), ["_a", "b", "c"]);
        assert_eq!(ids(OptionOrder::Count, &words), ["c", "-", "_a", "b"]);
    }

    #[test]
    fn an_empty_value_is_listed_only_when_no_row_was_counted_for_it() {
        assert_eq!(ids(OptionOrder::Value, &[("", 0)]), [EMPTY_VALUE_ID]);
        assert!(ids(OptionOrder::Value, &[("", 3)]).is_empty());
    }

    #[test]
    fn facet_values_are_truncated_and_collapsed() {
        let prefix = vec![b'a'; MAX_VALUE_LENGTH];
        let mut first = prefix.clone();
        first.extend_from_slice(b"-first");
        let mut second = prefix.clone();
        second.extend_from_slice(b"-second");

        let mut values = BTreeMap::new();
        add_facet_count(&mut values, &first, 2);
        add_facet_count(&mut values, &second, 3);

        assert_eq!(values.len(), 1);
        assert_eq!(values.get(&prefix), Some(&5));
    }

    #[test]
    fn text_is_ordered_without_case_and_leading_punctuation() {
        let options = |order, options: &[(&str, &str)]| -> Vec<String> {
            let mut options: Vec<Value> = options
                .iter()
                .map(|(id, name)| json!({"id": id, "name": name}))
                .collect();
            sort_options(order, &mut options);
            options
                .iter()
                .map(|option| option["id"].as_str().unwrap().to_string())
                .collect()
        };
        // Numbers as numbers, whatever the shown name is.
        assert_eq!(
            options(
                OptionOrder::Value,
                &[("1000", "alice"), ("0", "root"), ("33", "www")]
            ),
            ["0", "33", "1000"]
        );
        assert_eq!(
            options(
                OptionOrder::Value,
                &[("/usr/b", ""), ("Zed", ""), ("10", ""), ("/bin/a", "")]
            ),
            ["10", "/bin/a", "/usr/b", "Zed"]
        );
        assert_eq!(
            options(OptionOrder::Name, &[("aa", "Unit started"), ("bb", "Boot")]),
            ["bb", "aa"]
        );
    }
}
