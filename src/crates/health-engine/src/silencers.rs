// SPDX-License-Identifier: GPL-3.0-or-later
//! What users silenced or disabled with the API.

use crate::json::{Json, Value, c_text};
use crate::pattern::Pattern;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Silence {
    #[default]
    None,
    /// Alerts are evaluated, and nothing is sent.
    Notifications,
    /// Alerts are not evaluated.
    Alerts,
}

/// `kind` is for all of them: the last command decides what every selector does.
#[derive(Debug, Clone, Default)]
pub struct Silencers {
    pub all: bool,
    pub kind: Silence,
    /// The newest first.
    pub selectors: Vec<Selector>,
}

/// A selector without any pattern is for all alerts.
#[derive(Debug, Clone, Default)]
pub struct Selector {
    pub alerts: Option<Choice>,
    pub charts: Option<Choice>,
    pub contexts: Option<Choice>,
    pub hosts: Option<Choice>,
}

/// A pattern, as the user wrote it.
#[derive(Debug, Clone)]
pub struct Choice {
    text: Vec<u8>,
    pattern: Pattern,
}

/// The names of an alert that a selector looks at.
#[derive(Debug, Clone, Copy)]
pub struct Subject<'a> {
    pub alert: &'a [u8],
    pub chart: &'a [u8],
    pub context: &'a [u8],
    pub host: &'a [u8],
}

/// The answer to a command.
#[derive(Debug, Default)]
pub struct Answer {
    pub text: Vec<u8>,
    pub is_json: bool,
    /// The file has to be written.
    pub is_change: bool,
}

impl Choice {
    pub fn new(text: &[u8]) -> Self {
        Self {
            text: text.into(),
            pattern: Pattern::new(text),
        }
    }
}

impl Selector {
    /// Sets the pattern with this name. `false` if a selector has none with it.
    fn select(&mut self, name: &[u8], text: &[u8]) -> bool {
        let choice = match &name.to_ascii_lowercase()[..] {
            b"alarm" => &mut self.alerts,
            b"chart" => &mut self.charts,
            b"context" => &mut self.contexts,
            b"hosts" => &mut self.hosts,
            // old: makes a selector without a pattern
            b"template" => return true,
            _ => return false,
        };
        *choice = Some(Choice::new(text));
        true
    }

    fn accepts(&self, subject: Subject<'_>) -> bool {
        let choices = [
            (&self.alerts, subject.alert),
            (&self.contexts, subject.context),
            (&self.hosts, subject.host),
            (&self.charts, subject.chart),
        ];
        choices.into_iter().all(|(choice, name)| {
            choice
                .as_ref()
                .is_none_or(|choice| choice.pattern.accepts(name))
        })
    }
}

impl Silencers {
    pub fn silence(&self, subject: Subject<'_>) -> Silence {
        if self.all || self.selectors.iter().any(|one| one.accepts(subject)) {
            self.kind
        } else {
            Silence::None
        }
    }

    /// Whether there is anything to ask [`Silencers::silence`] for.
    pub(crate) fn are_set(&self) -> bool {
        self.kind != Silence::None && (self.all || !self.selectors.is_empty())
    }

    pub fn disable_all(&self) -> bool {
        self.all && self.kind == Silence::Alerts
    }

    /// Reads what [`Silencers::to_json`] wrote. `None` if the text is no JSON.
    pub fn from_json(text: &[u8]) -> Option<Self> {
        // with the end that a text has in C: a comment, or a number, ends there
        let value = Value::parse(&[text, b"\0"].concat()).ok()?;
        if value == Value::Null {
            return None;
        }
        let mut silencers = Self::default();
        silencers.read_object(&value);
        // each one that is read comes before those that are there
        silencers.selectors.reverse();
        Some(silencers)
    }

    fn read_object(&mut self, object: &Value) {
        for (name, value) in object.members() {
            match value {
                Value::Text(text) if name == b"type" => self.read_kind(text),
                Value::Boolean(all) => self.all = *all,
                Value::List(list) => self.read_list(list),
                _ => {}
            }
        }
    }

    /// Any object in any list is a selector.
    fn read_list(&mut self, list: &[Value]) {
        for value in list {
            match value {
                Value::List(inner) => self.read_list(inner),
                Value::Object(_) => self.read_selector(value),
                _ => {}
            }
        }
    }

    fn read_selector(&mut self, object: &Value) {
        let at = self.selectors.len();
        self.selectors.push(Selector::default());
        for (name, value) in object.members() {
            match value {
                Value::Text(text) if name == b"type" => self.read_kind(text),
                Value::Text(text) => {
                    self.selectors[at].select(name, c_text(text));
                }
                Value::Boolean(all) => self.all = *all,
                Value::List(list) => self.read_list(list),
                Value::Object(_) => self.read_object(value),
                _ => {}
            }
        }
    }

    fn read_kind(&mut self, text: &[u8]) {
        match c_text(text) {
            b"SILENCE" => self.kind = Silence::Notifications,
            b"DISABLE" => self.kind = Silence::Alerts,
            _ => {}
        }
    }

    /// The file, and the answer to `LIST`.
    pub fn to_json(&self) -> Vec<u8> {
        let mut json = Json::with_lines();
        json.begin(b'{');
        json.boolean("all", self.all);
        json.text(
            "type",
            match self.kind {
                Silence::None => "None",
                Silence::Notifications => "SILENCE",
                Silence::Alerts => "DISABLE",
            },
        );
        json.open("silencers", b'[');
        for selector in &self.selectors {
            json.item(b'{');
            let choices = [
                ("alarm", &selector.alerts),
                ("chart", &selector.charts),
                ("context", &selector.contexts),
                ("hosts", &selector.hosts),
            ];
            for (name, choice) in choices {
                // also an empty one: it is what the user asked for
                if let Some(choice) = choice {
                    json.text(name, &choice.text);
                }
            }
            json.close(b'}');
        }
        json.close(b']');
        json.close(b'}');
        json.into_text()
    }

    /// Does what the query of a call of `/api/v1/manage/health` asks for: commands, and at most one new selector.
    pub fn run(&mut self, query: &[u8]) -> Answer {
        let mut answer = Answer {
            is_change: true,
            ..Answer::default()
        };
        let mut selector = Selector::default();
        let mut is_selector = false;
        for item in query.split(|c| *c == b'&') {
            let item = &item[item.iter().take_while(|c| **c == b'=').count()..];
            let Some(end) = item.iter().position(|c| *c == b'=') else {
                continue;
            };
            let (name, value) = (&item[..end], &item[end + 1..]);
            if value.is_empty() {
                continue;
            }
            if name == b"cmd" {
                self.command(value, &mut answer);
            } else {
                is_selector |= selector.select(name, value);
            }
        }

        if is_selector {
            self.selectors.insert(0, selector);
            answer.say("Alarm selector added\n");
            if self.kind == Silence::None {
                answer.say("WARNING: Added alarm selector to silence/disable alarms without a SILENCE or DISABLE command.\n");
            }
        }
        if self.kind != Silence::None && !self.all && self.selectors.is_empty() {
            answer.say("WARNING: SILENCE or DISABLE command is ineffective without defining any alarm selectors.\n");
        }
        answer
    }

    fn command(&mut self, command: &[u8], answer: &mut Answer) {
        answer.say(match command {
            b"SILENCE ALL" => {
                (self.all, self.kind) = (true, Silence::Notifications);
                "All alarm notifications are silenced\n"
            }
            b"DISABLE ALL" => {
                (self.all, self.kind) = (true, Silence::Alerts);
                "All health checks are disabled\n"
            }
            b"SILENCE" => {
                self.kind = Silence::Notifications;
                "Alarm notifications silenced for alarms matching the selectors\n"
            }
            b"DISABLE" => {
                self.kind = Silence::Alerts;
                "Health checks disabled for alarms matching the selectors\n"
            }
            b"RESET" => {
                *self = Self::default();
                "All health checks and notifications are enabled\n"
            }
            b"LIST" => {
                answer.text.extend(self.to_json());
                answer.is_json = true;
                answer.is_change = false;
                return;
            }
            _ => return,
        });
    }
}

impl Answer {
    fn say(&mut self, text: &str) {
        self.text.extend_from_slice(text.as_bytes());
    }
}
