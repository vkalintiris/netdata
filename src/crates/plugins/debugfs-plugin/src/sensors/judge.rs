// SPDX-License-Identifier: GPL-3.0-or-later
//! What is read of a sensor, and the state that follows from it.
//!
//! First the alarms that the driver raises count, then the fault of a sensor that stopped giving values, then the limits that
//! the driver gives, compared here. The first that is found wins.
//!
//! An attribute that cannot be read is given up for good, so that dead attributes are not asked again and again. The reading
//! itself is given up only while it was never shown: once it has a chart, a failure is a fault of the sensor. During the trial
//! passes of the start a reading is given up only if it failed in all of them.
//!
//! While the driver reports a fault of the sensor, its reading is not to be trusted: it is neither read nor sent.

use hwmon::Role;

use super::Tracked;

/// The `msg_id` of changes of state, which users search the journal for.
const TRANSITION: &str = "8ddaf5ba33a74078b609250db1e951f3";

/// In the order of the dimensions of the alarm chart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Clear,
    Warning,
    Cap,
    Alarm,
    Critical,
    Emergency,
    Fault,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Clear => "clear",
            Self::Warning => "warning",
            Self::Cap => "cap",
            Self::Alarm => "alarm",
            Self::Critical => "critical",
            Self::Emergency => "emergency",
            Self::Fault => "fault",
        }
    }
}

/// What one reading of a sensor found.
#[derive(Clone, Debug, Default)]
pub struct Sample {
    pub input: Option<f64>,
    pub average: Option<f64>,
    pub state: State,
    /// The states that the sensor can be in, as bits.
    states: u8,
    /// Why the state is not clear.
    pub reason: String,
}

impl Sample {
    pub fn can_be(&self, state: State) -> bool {
        self.states & (1 << state as u8) != 0
    }
    fn allow(&mut self, state: State) {
        self.states |= 1 << state as u8;
    }
    /// The state becomes `state`, unless something already raised one.
    fn raise(&mut self, state: State, reason: impl FnOnce() -> String) {
        if self.state == State::Clear {
            self.state = state;
            self.reason = reason();
        }
    }
}

/// Alarms of the driver: raised when greater than zero.
const ALARMS: [(Role, State, &str); 8] = [
    (Role::Fault, State::Fault, "fault"),
    (Role::EmergencyAlarm, State::Emergency, "emergency alarm"),
    (
        Role::CriticalMaxAlarm,
        State::Critical,
        "critical alarm high",
    ),
    (
        Role::CriticalMinAlarm,
        State::Critical,
        "critical alarm low",
    ),
    (Role::MaxAlarm, State::Alarm, "alarm high"),
    (Role::MinAlarm, State::Alarm, "alarm low"),
    (Role::Alarm, State::Alarm, "alarm"),
    (Role::CapAlarm, State::Cap, "cap alarm"),
];

/// Limits of the driver, and how a reading passes them.
type Limit = (
    Role,
    State,
    fn(f64, f64) -> bool,
    &'static str,
    &'static str,
);
const LIMITS: [Limit; 6] = [
    (
        Role::Emergency,
        State::Emergency,
        |v, l| v >= l,
        ">=",
        "emergency",
    ),
    (
        Role::CriticalMax,
        State::Critical,
        |v, l| v >= l,
        ">=",
        "critical high",
    ),
    (
        Role::CriticalMin,
        State::Critical,
        |v, l| v <= l,
        "<=",
        "critical low",
    ),
    (Role::Cap, State::Cap, |v, l| v > l, ">", "cap"),
    (Role::Max, State::Warning, |v, l| v > l, ">", "maximum"),
    (Role::Min, State::Warning, |v, l| v < l, "<", "minimum"),
];

/// What one attribute of a sensor gives now.
#[derive(Clone, Copy, Debug)]
pub enum Attribute {
    /// The sensor does not have it.
    Absent,
    Unreadable,
    Is(f64),
}

/// What is remembered of a sensor between readings.
#[derive(Debug, Default)]
pub struct Judge {
    given_up: Vec<Role>,
    shown_input: bool,
    shown_average: bool,
    /// The state that was last logged.
    logged: State,
    /// `Some` while the trial passes run.
    trial: Option<Trial>,
}

/// The readings that failed or answered in the trial passes so far.
#[derive(Debug, Default)]
struct Trial {
    failed: Vec<Role>,
    answered: Vec<Role>,
}

impl Judge {
    /// A judge before the trial passes.
    pub fn on_trial() -> Self {
        Self {
            trial: Some(Trial::default()),
            ..Self::default()
        }
    }

    /// The trial passes are over.
    pub fn end_trial(&mut self) {
        if let Some(mut trial) = self.trial.take() {
            trial.failed.retain(|role| !trial.answered.contains(role));
            self.given_up.append(&mut trial.failed);
        }
    }

    pub fn evaluate(&mut self, mut read: impl FnMut(Role) -> Attribute) -> Sample {
        let fault = self.reading(Role::Fault, false, &mut read);
        let mut sample = Sample::default();
        if !fault.is_some_and(|value| value > 0.0) {
            sample.input = self.reading(Role::Input, self.shown_input, &mut read);
            sample.average = self.reading(Role::Average, self.shown_average, &mut read);
        }
        sample.allow(State::Clear);

        for (role, state, name) in ALARMS {
            let value = match role {
                Role::Fault => fault,
                _ => self.reading(role, false, &mut read),
            };
            if let Some(value) = value {
                sample.allow(state);
                if value > 0.0 {
                    sample.raise(state, || {
                        format!("{name} == {value} (raised by the driver)")
                    });
                }
            }
        }

        sample.allow(State::Fault);
        let shown = self.shown_input || self.shown_average;
        if shown && sample.input.is_none() && sample.average.is_none() {
            sample.raise(State::Fault, || "it cannot be read any more".into());
        }

        for (role, state, passes, sign, name) in LIMITS {
            if let Some(limit) = self.reading(role, false, &mut read) {
                sample.allow(state);
                let readings = [("input", sample.input), ("average", sample.average)];
                let passed = readings.into_iter().find_map(|(what, value)| {
                    value
                        .filter(|value| passes(*value, limit))
                        .map(|value| (what, value))
                });
                if let Some((what, value)) = passed {
                    sample.raise(state, || {
                        format!("{what} {value} {sign} {name} {limit} (compared with the limit of the driver)")
                    });
                }
            }
        }
        sample
    }

    fn reading(
        &mut self,
        role: Role,
        shown: bool,
        read: &mut impl FnMut(Role) -> Attribute,
    ) -> Option<f64> {
        if self.given_up.contains(&role) {
            return None;
        }
        let tried = matches!(role, Role::Input | Role::Average);
        match read(role) {
            Attribute::Is(value) => {
                if let Some(trial) = &mut self.trial {
                    trial.answered.push(role);
                }
                Some(value)
            }
            Attribute::Absent => None,
            Attribute::Unreadable => {
                match &mut self.trial {
                    Some(trial) if tried => trial.failed.push(role),
                    _ if !shown => self.given_up.push(role),
                    _ => {}
                }
                None
            }
        }
    }

    /// The chip came back: what was given up while it was gone, or before, is asked for again.
    pub fn ask_again(&mut self) {
        self.given_up.clear();
    }

    /// Remembers which readings have a chart now.
    pub fn shown(&mut self, sample: &Sample) {
        self.shown_input |= sample.input.is_some();
        self.shown_average |= sample.average.is_some();
    }

    pub fn has_input(&self) -> bool {
        self.shown_input
    }
    pub fn has_average(&self) -> bool {
        self.shown_average
    }

    /// The state before and the reason, when the state is not the one that was last logged.
    pub fn transition(&mut self, sample: &Sample) -> Option<(State, String)> {
        let from = std::mem::replace(&mut self.logged, sample.state);
        (from != sample.state).then(|| (from, sample.reason.clone()))
    }
}

pub(super) fn log(sensor: &Tracked, from: State, to: State, reason: &str) {
    let colon = if reason.is_empty() { "" } else { ": " };
    let message = format!(
        "{} sensor '{}' transitioned from state '{}' to '{}' [device '{}', driver '{}', subsystem '{}', path '{}']{colon}{reason}",
        sensor.sensor.kind.name(),
        sensor.id,
        from.name(),
        to.name(),
        sensor.device,
        sensor.driver,
        sensor.subsystem,
        sensor.path,
    );
    match to {
        State::Clear => tracing::info!(msg_id = TRANSITION, priority = "notice", "{message}"),
        State::Warning | State::Cap => tracing::warn!(msg_id = TRANSITION, "{message}"),
        State::Alarm | State::Fault => tracing::error!(msg_id = TRANSITION, "{message}"),
        State::Critical => tracing::error!(msg_id = TRANSITION, priority = "critical", "{message}"),
        State::Emergency => tracing::error!(msg_id = TRANSITION, priority = "alert", "{message}"),
    }
}

#[cfg(test)]
mod tests;
