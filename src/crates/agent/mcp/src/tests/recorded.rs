// SPDX-License-Identifier: GPL-3.0-or-later
//! Messages of `/mcp` against what the C daemon answered to them (`tests/fixtures/`), and how our answers are compared.

use nd_model_test::{Cases, close, differences};
use serde_json::{Value, json};

use super::known_differences::{as_result, comparable, differs_on_purpose, masked, mend_examples};
use super::world::World;
use crate::Hooks;

pub fn cases(text: &str) -> Vec<Value> {
    serde_json::from_str(text).unwrap()
}

/// The message of a case, as it was sent.
pub fn request(case: &Value) -> String {
    match &case["request"] {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// C lists labels in the order they were set, the model by name. A text that is an object in JSON is compared as one.
fn put_right(value: &mut Value) {
    if let Value::String(text) = value
        && let Ok(parsed @ Value::Object(_)) = serde_json::from_str(text)
    {
        // marked, so that a text never equals an object that is no text
        *value = json!({ "text": parsed });
    }
    match value {
        Value::Object(members) => {
            for (key, value) in members {
                if let (true, Some(list)) = (key == "labels", value.as_array_mut()) {
                    list.sort_by_key(|label| label["id"].as_str().map(str::to_string));
                }
                put_right(value);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(put_right),
        _ => {}
    }
}

/// Where our answer does not mean what that of C does.
pub fn wrong(c: &Value, ours: &Value) -> Vec<String> {
    let (mut c, mut ours) = (c.clone(), ours.clone());
    put_right(&mut c);
    put_right(&mut ours);
    differences(&c, &ours, |path, c, ours| {
        masked(path)
            || matches!((c.as_f64(), ours.as_f64()), (Some(c), Some(ours)) if close(c, ours, 2e-5, 2e-5))
    })
}

#[test]
fn answers_are_those_of_c() {
    let world = World::new();
    let client = world.anonymous();
    let mut compared = Cases::default();
    for case in cases(include_str!("../../tests/fixtures/http.json")) {
        let label = case["label"].as_str().unwrap();
        let ours = world
            .server
            .message(&client, request(&case).as_bytes(), &Hooks::default());
        let c = case["body"].as_str().unwrap();
        let mut ours = ours.map_or(Value::Null, |t| serde_json::from_str(&t).unwrap());
        let mut c = if c.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(c).unwrap()
        };
        as_result(&mut c, &request(&case));
        mend_examples(&mut c);
        comparable(label, &mut ours);
        comparable(label, &mut c);
        if differs_on_purpose(label) {
            continue;
        }
        compared.add(label, wrong(&c, &ours));
    }
    compared.end();
}
