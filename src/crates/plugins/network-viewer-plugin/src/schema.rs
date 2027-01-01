// SPDX-License-Identifier: GPL-3.0-or-later
//! Checks answers in tests against the schemas of the Functions, which are in `src/plugins.d`.
//!
//! It knows the words that these two schemas use, and fails on others rather than overlook a rule.

use regex::Regex;
use serde_json::{Map, Value};

pub struct Schema(Value);

/// Of the Functions that answer with a table, of all errors, and of the descriptions of all Functions.
pub fn table() -> Schema {
    // in the program of the test, which may run on a machine without the sources
    Schema::read(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../plugins.d/FUNCTION_UI_SCHEMA.json"
    )))
}

pub fn topology() -> Schema {
    Schema::read(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../plugins.d/FUNCTION_TOPOLOGY_SCHEMA.json"
    )))
}

type Checked = Result<(), String>;

impl Schema {
    fn read(text: &str) -> Self {
        Self(serde_json::from_str(text).unwrap())
    }

    /// Panics where the value breaks the schema.
    pub fn check(&self, value: &Value) {
        if let Err(error) = self.value(&self.0, value, "") {
            panic!("the answer breaks the schema at {error}: {}", start(value));
        }
    }

    fn follow(&self, reference: &str) -> &Value {
        let pointer = reference.strip_prefix('#').unwrap();
        self.0.pointer(pointer).unwrap()
    }

    fn value(&self, schema: &Value, value: &Value, at: &str) -> Checked {
        let rules = match schema {
            Value::Bool(true) => return Ok(()),
            Value::Bool(false) => return Err(format!("{at}: must not be there")),
            schema => schema.as_object().unwrap(),
        };
        for (word, rule) in rules {
            self.rule(rules, word, rule, value, at)?;
        }
        Ok(())
    }

    fn rule(
        &self,
        rules: &Map<String, Value>,
        word: &str,
        rule: &Value,
        value: &Value,
        at: &str,
    ) -> Checked {
        let holds = |schema: &Value| self.value(schema, value, at).is_ok();
        let number = || rule.as_f64().unwrap();
        let is_right = match word {
            "$schema" | "$id" | "$comment" | "title" | "description" | "default" | "examples"
            | "definitions" | "$defs" => true,
            "$ref" => return self.value(self.follow(rule.as_str().unwrap()), value, at),
            "allOf" => {
                for schema in rule.as_array().unwrap() {
                    self.value(schema, value, at)?;
                }
                true
            }
            "anyOf" => rule.as_array().unwrap().iter().any(holds),
            "oneOf" => {
                rule.as_array()
                    .unwrap()
                    .iter()
                    .filter(|one| holds(one))
                    .count()
                    == 1
            }
            "not" => !holds(rule),
            "if" => {
                let branch = if holds(rule) { "then" } else { "else" };
                if let Some(schema) = rules.get(branch) {
                    self.value(schema, value, at)?;
                }
                true
            }
            "then" | "else" => rules.contains_key("if"),
            "enum" => rule.as_array().unwrap().contains(value),
            "const" => rule == value,
            "type" => match rule {
                Value::Array(types) => types.iter().any(|one| has_type(one, value)),
                one => has_type(one, value),
            },
            "properties"
            | "additionalProperties"
            | "propertyNames"
            | "required"
            | "minProperties" => match value {
                Value::Object(members) => return self.members(rules, word, rule, members, at),
                _ => true,
            },
            "items" | "minItems" | "maxItems" | "uniqueItems" => match value {
                Value::Array(items) => return self.items(word, rule, items, at),
                _ => true,
            },
            "minimum" => value.as_f64().is_none_or(|value| value >= number()),
            "maximum" => value.as_f64().is_none_or(|value| value <= number()),
            "minLength" => value
                .as_str()
                .is_none_or(|text| text.chars().count() as f64 >= number()),
            "maxLength" => value
                .as_str()
                .is_none_or(|text| text.chars().count() as f64 <= number()),
            "pattern" => {
                let pattern = Regex::new(rule.as_str().unwrap()).unwrap();
                value.as_str().is_none_or(|text| pattern.is_match(text))
            }
            "format" => {
                assert_eq!(rule, "date-time", "{at}: unknown format");
                let time = Regex::new(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)$");
                value
                    .as_str()
                    .is_none_or(|text| time.unwrap().is_match(text))
            }
            other => {
                panic!("{at}: the schema has the word {other}, which this check does not know")
            }
        };
        match is_right {
            true => Ok(()),
            false => Err(format!("{at}: {word} of {}", start(rule))),
        }
    }

    fn members(
        &self,
        rules: &Map<String, Value>,
        word: &str,
        rule: &Value,
        members: &Map<String, Value>,
        at: &str,
    ) -> Checked {
        match word {
            "properties" => {
                for (key, schema) in rule.as_object().unwrap() {
                    if let Some(value) = members.get(key) {
                        self.value(schema, value, &format!("{at}/{key}"))?;
                    }
                }
            }
            "additionalProperties" => {
                let named = rules.get("properties").and_then(Value::as_object);
                for (key, value) in members {
                    if !named.is_some_and(|named| named.contains_key(key)) {
                        self.value(rule, value, &format!("{at}/{key}"))?;
                    }
                }
            }
            "propertyNames" => {
                for key in members.keys() {
                    self.value(rule, &Value::from(key.as_str()), &format!("{at}/{key}"))?;
                }
            }
            "required" => {
                for key in rule.as_array().unwrap() {
                    if !members.contains_key(key.as_str().unwrap()) {
                        return Err(format!("{at}: {key} is missing"));
                    }
                }
            }
            _ => {
                if (members.len() as u64) < rule.as_u64().unwrap() {
                    return Err(format!("{at}: too few members"));
                }
            }
        }
        Ok(())
    }

    fn items(&self, word: &str, rule: &Value, items: &[Value], at: &str) -> Checked {
        let count = items.len() as u64;
        let is_right = match word {
            "minItems" => count >= rule.as_u64().unwrap(),
            "maxItems" => count <= rule.as_u64().unwrap(),
            "uniqueItems" => {
                let mut texts: Vec<_> = items.iter().map(Value::to_string).collect();
                texts.sort();
                texts.windows(2).all(|two| two[0] != two[1]) || rule == false
            }
            _ => {
                assert!(!rule.is_array(), "{at}: one schema for each item");
                for (index, item) in items.iter().enumerate() {
                    self.value(rule, item, &format!("{at}/{index}"))?;
                }
                true
            }
        };
        match is_right {
            true => Ok(()),
            false => Err(format!("{at}: {word}")),
        }
    }
}

/// Enough of a value to know it.
fn start(value: &Value) -> String {
    value.to_string().chars().take(300).collect()
}

fn has_type(name: &Value, value: &Value) -> bool {
    match name.as_str().unwrap() {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "number" => value.is_number(),
        "integer" => value.as_f64().is_some_and(|number| number.fract() == 0.0),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        other => panic!("unknown type {other}"),
    }
}

#[test]
fn broken_answers_are_found() {
    let schema = topology();
    let empty = serde_json::json!({"status": 200, "type": "topology"});
    assert!(schema.value(&schema.0, &empty, "").is_err());
    let schema = table();
    assert!(schema.value(&schema.0, &empty, "").is_err());
}
