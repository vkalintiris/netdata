// SPDX-License-Identifier: GPL-3.0-or-later
//! Function requests that come as words after the name of the Function, not as a JSON payload:
//! `systemd-journal after:-3600 PRIORITY:3,4`.

use serde_json::{Map, Value, json};

#[derive(Debug, PartialEq)]
pub enum Words {
    Help,
    /// The same request as a JSON payload.
    Request(Value),
}

pub fn parse_words(args: &[String]) -> Words {
    let mut request = Map::new();
    let mut selections = Map::new();
    for arg in args {
        let Some((name, value)) = arg.split_once(':') else {
            match arg.as_str() {
                "help" => return Words::Help,
                "info" => {
                    request.insert("info".to_string(), Value::Bool(true));
                }
                _ => {}
            }
            continue;
        };
        let value = match name {
            "delta" | "tail" | "data_only" | "slice" => {
                json!(!matches!(value, "false" | "no" | "0"))
            }
            "after" | "before" => json!(leading_number::<i64>(value)),
            "sampling" | "if_modified_since" | "anchor" | "last" => {
                json!(leading_number::<u64>(value))
            }
            "direction" | "query" | "histogram" => json!(value),
            "facets" => match value {
                "" => json!([]),
                _ => list(value),
            },
            _ => {
                selections.insert(name.to_string(), list(value));
                continue;
            }
        };
        request.insert(name.to_string(), value);
    }
    if !selections.is_empty() {
        request.insert("selections".to_string(), Value::Object(selections));
    }
    Words::Request(Value::Object(request))
}

fn list(value: &str) -> Value {
    value.split(',').collect()
}

/// The number that a text starts with, or zero.
fn leading_number<T: std::str::FromStr + Default>(text: &str) -> T {
    let sign = usize::from(text.starts_with('-'));
    let digits = text
        .bytes()
        .skip(sign)
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    text.get(..sign + digits)
        .and_then(|number| number.parse().ok())
        .unwrap_or_default()
}

/// What the word `help` answers. `slice` is what a slice does, for a Function that has them.
pub fn help_text(plugin: &str, function: &str, description: &str, slice: Option<&str>) -> String {
    let slice = slice
        .map(|text| format!("   slice:true or slice:false\n{text}      The default is: true\n\n"))
        .unwrap_or_default();
    format!(
        "{plugin} / {function}\n\n{description}\n\n{HELP_BEFORE_SLICE}{slice}{HELP_AFTER_SLICE}"
    )
}

const HELP_BEFORE_SLICE: &str = "\
The following parameters are supported:

   help
      Shows this help message.

   info
      Request initial configuration information about the plugin.
      The key entity returned is the required_params array, which includes
      all the available log sources.
      When `info` is requested, all other parameters are ignored.

   data_only:true or data_only:false
      Quickly respond with data requested, without generating a
      `histogram`, `facets` counters and `items`.

   delta:true or delta:false
      When doing data only queries, include deltas for histogram, facets and items.

   tail:true or tail:false
      When doing data only queries, respond with the newest messages,
      and up to the anchor, but calculate deltas (if requested) for
      the duration [anchor - before].

";

const HELP_AFTER_SLICE: &str = "   __logs_sources:SOURCE
      Query only the specified log sources.
      Do an `info` query to find the sources.

   before:TIMESTAMP_IN_SECONDS
      Absolute or relative (to now) timestamp in seconds, to start the query.
      The query is always executed from the most recent to the oldest log entry.
      If not given the default is: now.

   after:TIMESTAMP_IN_SECONDS
      Absolute or relative (to `before`) timestamp in seconds, to end the query.
      If not given, the default is -3600.

   last:ITEMS
      The number of items to return.
      The default is 200.

   sampling:ITEMS
      The number of log entries to sample to estimate facets counters and histogram.
      The default is 1000000.

   anchor:TIMESTAMP_IN_MICROSECONDS
      Return items relative to this timestamp.
      The exact items to be returned depend on the query `direction`.

   direction:forward or direction:backward
      When set to `backward` (default) the items returned are the newest before the
      `anchor`, (or `before` if `anchor` is not set)
      When set to `forward` the items returned are the oldest after the
      `anchor`, (or `after` if `anchor` is not set)
      The default is: backward

   query:SIMPLE_PATTERN
      Do a full text search to find the log entries matching the pattern given.
      The plugin is searching for matches on all fields of the database.

   if_modified_since:TIMESTAMP_IN_MICROSECONDS
      Each successful response, includes a `last_modified` field.
      By providing the timestamp to the `if_modified_since` parameter,
      the plugin will return 200 with a successful response, or 304 if the source has not
      been modified since that timestamp.

   histogram:FIELD
      Use the given field for the histogram.
      This parameter is ignored in `data_only` mode.

   facets:FIELD1,FIELD2,FIELD3,...
      Add the given fields to the list of fields for which analysis is required.
      The plugin will offer both a histogram and facet value counters for its values.
      This parameter is ignored in `data_only` mode.

   FIELD:VALUE1,VALUE2,VALUE3,...
      Apply filters to the query, based on the values of a field.
      Each field can be given once, but multiple fields can be given.

";

#[cfg(test)]
mod tests {
    use super::*;

    fn request(line: &str) -> Value {
        let args: Vec<String> = line.split(' ').map(String::from).collect();
        match parse_words(&args) {
            Words::Request(request) => request,
            Words::Help => panic!("unexpected help"),
        }
    }

    #[test]
    fn arguments_become_the_request_that_a_payload_would_have() {
        assert_eq!(
            request(
                "after:-600 before:0 last:20x anchor:-1 sampling:x data_only:yes slice:no delta:0 \
                 direction:forward query:a:b histogram:PRIORITY facets:A,B \
                 __logs_sources:all,remote-x PRIORITY:3,4 unknown"
            ),
            json!({
                "after": -600, "before": 0, "last": 20, "anchor": 0, "sampling": 0,
                "data_only": true, "slice": false, "delta": false,
                "direction": "forward", "query": "a:b", "histogram": "PRIORITY",
                "facets": ["A", "B"],
                "selections": {"__logs_sources": ["all", "remote-x"], "PRIORITY": ["3", "4"]},
            })
        );
        assert_eq!(request("info after:5"), json!({"info": true, "after": 5}));
        assert_eq!(request("facets:"), json!({"facets": []}));
        assert_eq!(request(""), json!({}));
    }

    #[test]
    fn help_wins_over_everything_else() {
        let args = ["info", "help"].map(String::from);
        assert_eq!(parse_words(&args), Words::Help);
    }
}
