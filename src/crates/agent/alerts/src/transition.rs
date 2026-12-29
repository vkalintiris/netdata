// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/transition.rs at 5e09cda807.
//! What is known of an alert besides its state in the engine, and of each change of its level.
use crate::{definition::text_of, files::DASHBOARD, place::Place};
use netdata_alert_rules::{
    engine::{Message, Reason, value_as_text},
    settings::Level,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The rule of an alert.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Origin {
    /// Below `alerts.d`.
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) line: usize,
    pub(crate) expr: String,
    /// See `definition.rs`.
    pub(crate) definition: Uuid,
}

/// How an alert is shown, and its last change.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Shown {
    pub(crate) place: Place,
    /// The last one known, when the rule is gone.
    pub(crate) origin: Origin,
    /// The number of its last transition.
    pub(crate) transition: Option<i64>,
    pub(crate) transition_uuid: Uuid,
    /// How many there were.
    pub(crate) transitions: u32,
    pub(crate) changed_ms: Option<i64>,
    /// When it was last raised from clear.
    pub(crate) raised_ms: Option<i64>,
    #[serde(with = "value_as_text")]
    pub(crate) value: Option<f64>,
}

/// The level of an alert changed. All of it is in the log.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Transition {
    /// Grows, also when the clock goes back: the time in microseconds, if that is not taken.
    pub(crate) id: i64,
    pub(crate) uuid: Uuid,
    /// 1 for the first one of the alert.
    pub(crate) number: u32,
    pub(crate) place: Place,
    pub(crate) origin: Origin,
    pub(crate) message: Message,
    /// The value at the change before.
    #[serde(with = "value_as_text")]
    pub(crate) old_value: Option<f64>,
    /// For how long the alert had the old level.
    pub(crate) duration_ms: i64,
    /// For how long it has been raised, or was.
    pub(crate) raised_for_ms: i64,
}

impl Shown {
    pub(crate) fn new(place: Place, origin: Origin) -> Self {
        Self {
            place,
            origin,
            transition: None,
            transition_uuid: Uuid::nil(),
            transitions: 0,
            changed_ms: None,
            raised_ms: None,
            value: None,
        }
    }

    pub(crate) fn change(&mut self, id: i64, message: Message) -> Transition {
        let time_ms = message.time_ms;
        let since = |before: Option<i64>| before.map_or(0, |before| (time_ms - before).max(0));
        if message.from == Level::Clear && message.to > Level::Clear {
            self.raised_ms = Some(time_ms);
        }
        self.transitions = self.transitions.wrapping_add(1);
        let transition = Transition {
            id,
            uuid: Uuid::new_v4(),
            number: self.transitions,
            place: self.place.clone(),
            origin: self.origin.clone(),
            old_value: self.value,
            duration_ms: since(self.changed_ms),
            raised_for_ms: since(self.raised_ms),
            message,
        };
        self.transition = Some(id);
        self.transition_uuid = transition.uuid;
        self.changed_ms = Some(time_ms);
        self.value = transition.message.value;
        transition
    }
}

impl Origin {
    /// Where the rule is, in the form of the alerts of `health.d`.
    pub(crate) fn source(&self) -> String {
        match self.name == DASHBOARD {
            true => DASHBOARD.into(),
            false => format!("line={},file={}", self.line, self.path),
        }
    }
}

impl Transition {
    /// None for a level that `no_data` raised: the last value would mislead.
    pub(crate) fn shown_value(&self) -> Option<f64> {
        let value = self.message.value;
        value.filter(|_| self.message.reason != Reason::NoData)
    }

    /// Why, if not for its value: goes on with a sentence.
    pub(crate) fn because(&self) -> &'static str {
        match self.message.reason {
            Reason::Value => "",
            Reason::NoData => ", because its data is missing",
            Reason::RuleChanged => ", because its rule was changed",
            Reason::Limit => ", because its rule has more alerts than its limit",
            Reason::Removed => ", because what it watched is gone",
        }
    }

    /// The description as Cloud and the dashboard show it: with the reason, when that is not the value.
    pub(crate) fn info(&self) -> String {
        let info = text_of(&self.message.annotations, "description");
        let what = match self.message.to {
            Level::Clear => "alert ended",
            _ => "status changed",
        };
        match self.because() {
            "" => info.into(),
            because => format!("The {what}{because}. {info}"),
        }
    }

    /// The alert was not there before, and is well. Only the log has it: the dashboard opens an alert by its last transition.
    pub(crate) fn is_beginning(&self) -> bool {
        self.message.from == self.message.to
    }
}

#[cfg(test)]
impl Transition {
    pub(crate) fn example() -> Self {
        let message = Message {
            alert: 1,
            time_ms: 0,
            labels: Vec::new(),
            annotations: Vec::new(),
            unit: String::new(),
            value: Some(1.0),
            from: Level::Clear,
            to: Level::Warning,
            raised_ms: None,
            reason: Reason::Value,
            notify: None,
            is_sent: true,
        };
        let place = Place {
            node: String::new(),
            context: String::new(),
            chart: String::new(),
            chart_name: String::new(),
        };
        Shown::new(place, Origin::default()).change(1, message)
    }
}
