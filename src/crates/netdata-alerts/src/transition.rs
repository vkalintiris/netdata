// SPDX-License-Identifier: GPL-3.0-or-later
//! What is known of an alert besides its state in the engine, and of each change of its level.
use crate::place::Place;
use netdata_alert_rules::{
    engine::{Message, value_as_text},
    settings::Level,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Where the rule of an alert is.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Origin {
    /// Below `alerts.d`.
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) line: usize,
    pub(crate) expr: String,
}

/// How an alert is shown, and its last change.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Shown {
    pub(crate) place: Place,
    /// That of its rule at the last transition.
    pub(crate) origin: Origin,
    /// The number of its last transition.
    pub(crate) transition: Option<i64>,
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
    pub(crate) fn new(place: Place) -> Self {
        Self {
            place,
            origin: Origin::default(),
            transition: None,
            transitions: 0,
            changed_ms: None,
            raised_ms: None,
            value: None,
        }
    }

    /// Without an `origin`, the rule is gone.
    pub(crate) fn change(
        &mut self,
        id: i64,
        message: Message,
        origin: Option<Origin>,
    ) -> Transition {
        if let Some(origin) = origin {
            self.origin = origin;
        }
        let time_ms = message.time_ms;
        let since = |before: Option<i64>| before.map_or(0, |before| (time_ms - before).max(0));
        if message.from == Level::Clear {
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
        self.changed_ms = Some(time_ms);
        self.value = transition.message.value;
        transition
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
            reason: netdata_alert_rules::engine::Reason::Value,
            notify: None,
            is_sent: true,
        };
        let place = Place {
            node: String::new(),
            context: String::new(),
            chart: String::new(),
            chart_name: String::new(),
        };
        Shown::new(place).change(1, message, None)
    }
}
