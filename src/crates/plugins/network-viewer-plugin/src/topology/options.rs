// SPDX-License-Identifier: GPL-3.0-or-later
//! What the caller wants to see, from the words of the call and from its payload.

use nd_text::{PrefixMode, SimplePattern, pattern::Separators};
use serde_json::{Map, Value};

/// What makes sockets belong to the same actor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grouping {
    /// The name of the process.
    Name,
    /// The process itself.
    Pid,
    /// The container, service or user that the process belongs to.
    Container,
}

impl Grouping {
    pub fn id(self) -> &'static str {
        match self {
            Self::Name => "process_name",
            Self::Pid => "pid",
            Self::Container => "container",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Connections between the same actors are one.
    Aggregated,
    /// All connections are there, as evidence.
    Detailed,
}

impl Mode {
    pub fn id(self) -> &'static str {
        match self {
            Self::Aggregated => "aggregated",
            Self::Detailed => "detailed",
        }
    }
}

/// Which sockets, by direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Directions {
    pub listening: bool,
    pub inbound: bool,
    pub outbound: bool,
}

/// Which sockets, by protocol.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Protocols {
    pub ipv4_tcp: bool,
    pub ipv6_tcp: bool,
    pub ipv4_udp: bool,
    pub ipv6_udp: bool,
}

pub struct Options {
    /// Only the description of the Function is asked for.
    pub is_info: bool,
    pub grouping: Grouping,
    pub mode: Mode,
    pub directions: Directions,
    pub protocols: Protocols,
    /// Which labels of containers are shown. None: no label.
    pub labels: Option<SimplePattern>,
}

impl Directions {
    const ALL: Self = Self {
        listening: true,
        inbound: true,
        outbound: true,
    };
}

impl Protocols {
    const ALL: Self = Self {
        ipv4_tcp: true,
        ipv6_tcp: true,
        ipv4_udp: true,
        ipv6_udp: true,
    };
}

/// What was selected so far. The first list replaces the defaults, more lists add to it.
#[derive(Default)]
struct Selected {
    directions: Option<Directions>,
    protocols: Option<Protocols>,
}

impl Options {
    /// The words come first, and what the payload says wins. The error is for the caller.
    pub fn parse(words: &[String], payload: Option<&[u8]>) -> Result<Self, String> {
        let mut options = Self {
            is_info: false,
            grouping: Grouping::Name,
            mode: Mode::Aggregated,
            directions: Directions::ALL,
            protocols: Protocols::ALL,
            labels: None,
        };
        let mut selected = Selected::default();
        for word in words {
            options.apply(&mut selected, word);
        }
        options.select(&selected);
        if let Some(payload) = payload.filter(|payload| !payload.is_empty()) {
            let payload: Value = serde_json::from_slice(payload)
                .map_err(|error| format!("invalid json payload: {error}"))?;
            let Value::Object(members) = payload else {
                return Err("payload is not a json object".into());
            };
            let mut selected = Selected::default();
            options.apply_members(&mut selected, &members)?;
            options.select(&selected);
        }
        Ok(options)
    }

    /// A list without any known word selects everything, for an empty graph helps nobody.
    fn select(&mut self, selected: &Selected) {
        if let Some(directions) = selected.directions {
            self.directions = match directions == Directions::default() {
                true => Directions::ALL,
                false => directions,
            };
        }
        if let Some(protocols) = selected.protocols {
            self.protocols = match protocols == Protocols::default() {
                true => Protocols::ALL,
                false => protocols,
            };
        }
    }

    /// One word. `sockets:inbound,outbound` is one. Unknown words are ignored: dashboards of other versions may send them.
    fn apply(&mut self, selected: &mut Selected, word: &str) {
        match word {
            "info" => self.is_info = true,
            "aggregated" => self.mode = Mode::Aggregated,
            "detailed" => self.mode = Mode::Detailed,
            _ => {}
        }
        let Some((key, value)) = word.split_once([':', '=']) else {
            return;
        };
        let has_colon = word
            .get(key.len()..)
            .is_some_and(|rest| rest.starts_with(':'));
        match (key, value) {
            ("mode" | "view", "aggregated") if has_colon => self.mode = Mode::Aggregated,
            ("mode" | "view", "detailed") if has_colon => self.mode = Mode::Detailed,
            ("__topology_mode", "aggregated") => self.mode = Mode::Aggregated,
            ("__topology_mode", "detailed") => self.mode = Mode::Detailed,
            ("processes", "by_name" | "by-name") if has_colon => self.grouping = Grouping::Name,
            ("processes", "by_pid" | "by-pid") if has_colon => self.grouping = Grouping::Pid,
            ("group_by" | "group-by", "process_name" | "process-name") => {
                self.grouping = Grouping::Name;
            }
            ("group_by" | "group-by", "pid") => self.grouping = Grouping::Pid,
            ("group_by" | "group-by", "container" | "container_name" | "container-name") => {
                self.grouping = Grouping::Container;
            }
            ("labels", list) if has_colon => {
                self.labels = (!list.is_empty()).then(|| {
                    SimplePattern::new(list, Separators::Set("|"), PrefixMode::Exact, true)
                });
            }
            ("sockets", list) if has_colon => {
                let directions = selected.directions.get_or_insert_default();
                for item in items(list) {
                    match item {
                        "listening" => directions.listening = true,
                        "inbound" => directions.inbound = true,
                        "outbound" => directions.outbound = true,
                        _ => {}
                    }
                }
            }
            ("protocols", list) if has_colon => {
                let protocols = selected.protocols.get_or_insert_default();
                for item in items(list) {
                    match item {
                        "ipv4_tcp" | "ipv4-tcp" => protocols.ipv4_tcp = true,
                        "ipv6_tcp" | "ipv6-tcp" => protocols.ipv6_tcp = true,
                        "ipv4_udp" | "ipv4-udp" => protocols.ipv4_udp = true,
                        "ipv6_udp" | "ipv6-udp" => protocols.ipv6_udp = true,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// The members of the payload, and those of its `selections`, are options too.
    fn apply_members(
        &mut self,
        selected: &mut Selected,
        members: &Map<String, Value>,
    ) -> Result<(), String> {
        for (key, value) in members {
            match value {
                Value::Object(inner) if key == "selections" => {
                    self.apply_members(selected, inner)?;
                }
                _ if key == "selections" => {
                    return Err("member 'selections' is not an object".into());
                }
                Value::Array(values) => {
                    for (index, value) in values.iter().enumerate() {
                        let value = scalar(value).ok_or_else(|| {
                            format!("selection '{key}' array item {index} is not a scalar")
                        })?;
                        self.apply_member(selected, key, &value);
                    }
                }
                value => {
                    if let Some(value) = scalar(value) {
                        self.apply_member(selected, key, &value);
                    }
                }
            }
        }
        Ok(())
    }

    fn apply_member(&mut self, selected: &mut Selected, key: &str, value: &str) {
        if key.is_empty() || value.is_empty() {
            return;
        }
        let key = match key {
            "info" => {
                let yes = ["1", "true", "yes", "on"];
                self.is_info |= yes.iter().any(|yes| value.eq_ignore_ascii_case(yes));
                return;
            }
            "group_by" | "group-by" | "group_by[0]" | "group-by[0]" => "group_by",
            "__topology_mode" | "mode" => "__topology_mode",
            "sockets" | "protocols" | "endpoints" | "labels" => key,
            _ => return self.apply(selected, value),
        };
        self.apply(selected, &format!("{key}:{value}"));
    }
}

fn items(list: &str) -> impl Iterator<Item = &str> {
    list.split(',').map(str::trim)
}

/// The text of a value that is neither a list nor an object.
fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(_) | Value::Number(_) => Some(value.to_string()),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(words: &[&str], payload: &str) -> Result<Options, String> {
        let words: Vec<_> = words.iter().map(|word| (*word).to_owned()).collect();
        Options::parse(&words, Some(payload.as_bytes()))
    }

    #[test]
    fn without_words_everything_is_aggregated_by_name() {
        let options = of(&[], "").unwrap();
        assert_eq!(options.grouping, Grouping::Name);
        assert_eq!(options.mode, Mode::Aggregated);
        assert_eq!(options.directions, Directions::ALL);
        assert_eq!(options.protocols, Protocols::ALL);
        assert!(options.labels.is_none() && !options.is_info);
    }

    #[test]
    fn groupings_and_modes_have_several_spellings() {
        for word in ["processes:by-pid", "group_by:pid", "group-by=pid"] {
            assert_eq!(of(&[word], "").unwrap().grouping, Grouping::Pid, "{word}");
        }
        for word in ["group_by=container_name", "group-by:container-name"] {
            let grouping = of(&[word], "").unwrap().grouping;
            assert_eq!(grouping, Grouping::Container, "{word}");
        }
        for word in [
            "detailed",
            "mode:detailed",
            "view:detailed",
            "__topology_mode=detailed",
        ] {
            assert_eq!(of(&[word], "").unwrap().mode, Mode::Detailed, "{word}");
        }
        assert_eq!(of(&["mode=detailed"], "").unwrap().mode, Mode::Aggregated);
    }

    #[test]
    fn lists_add_up_and_nothing_means_all() {
        let options = of(&["sockets:inbound", "sockets: outbound,x"], "").unwrap();
        let expected = Directions {
            listening: false,
            ..Directions::ALL
        };
        assert_eq!(options.directions, expected);
        assert_eq!(
            of(&["sockets:none"], "").unwrap().directions,
            Directions::ALL
        );
        let options = of(&["protocols:ipv4-tcp,,ipv6_udp"], "").unwrap();
        assert!(options.protocols.ipv4_tcp && options.protocols.ipv6_udp);
        assert!(!options.protocols.ipv4_udp && !options.protocols.ipv6_tcp);
    }

    #[test]
    fn the_payload_wins() {
        let payload = r#"{"timeout": 5, "selections": {"group_by": ["container"], "mode": "detailed",
            "sockets": ["listening"], "labels": "app|team*", "info": "Yes"}}"#;
        let options = of(&["group_by:pid", "sockets:inbound"], payload).unwrap();
        assert_eq!(options.grouping, Grouping::Container);
        assert_eq!(options.mode, Mode::Detailed);
        assert!(options.directions.listening && !options.directions.inbound);
        assert!(options.is_info);
        let labels = options.labels.unwrap();
        assert!(labels.matches("app") && labels.matches("teams") && !labels.matches("apple"));
    }

    #[test]
    fn mistakes_in_the_payload_are_told() {
        for (payload, expected) in [
            ("[]", "payload is not a json object"),
            ("{", "invalid json payload: "),
            (
                r#"{"selections": 1}"#,
                "member 'selections' is not an object",
            ),
            (
                r#"{"selections": {"sockets": ["inbound", {}]}}"#,
                "selection 'sockets' array item 1 is not a scalar",
            ),
        ] {
            let Err(error) = of(&[], payload) else {
                panic!("{payload} was taken");
            };
            assert!(error.starts_with(expected), "{payload}: {error}");
        }
    }
}
