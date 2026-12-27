// SPDX-License-Identifier: GPL-3.0-or-later
//! What the engine asks from the node it runs for, and what it tells it.

use std::sync::Arc;

use super::{Alert, Shared};
use crate::configuration::Identified;
use crate::expression;
use crate::pattern::Label;
use crate::rule::Rule;

/// The number of a chart, given by the node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChartId(pub u64);

/// The texts of a chart at one moment: the node may change them at any time.
#[derive(Debug, Clone, Default)]
pub struct Chart {
    pub id: Box<[u8]>,
    pub name: Box<[u8]>,
    pub context: Box<[u8]>,
    pub family: Box<[u8]>,
}

/// Times are in seconds since 1970, 0 for never.
#[derive(Debug, Clone, Copy)]
pub struct Collection {
    pub every: i32,
    /// The time of the last sample.
    pub last: i64,
    pub samples: u64,
    /// The chart is not collected any more.
    pub obsolete: bool,
    /// Another number when the labels of the chart are others.
    pub labels_version: u32,
}

/// Which number of a dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    Stored,
    Collected,
    CollectedAt,
}

/// The answer to the `lookup` of a rule.
#[derive(Debug, Clone, Copy)]
pub struct Answer {
    /// `None` if the query failed.
    pub value: Option<f64>,
    /// There is no sample in the time asked for.
    pub empty: bool,
    pub after: i64,
    pub before: i64,
}

/// An alert that the node has made. The log may know it from before a restart.
#[derive(Debug)]
pub struct Made<S> {
    /// See [`Node::Shown`].
    pub shown: S,
    /// The number of the alert, a new one if the log does not know it.
    pub alert: u32,
    pub next_event: u32,
}

/// The numbers are those of the C engine: a rule can compare them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(i8)]
pub enum Status {
    Removed = -2,
    Undefined = -1,
    Uninitialized = 0,
    Clear = 1,
    Warning = 3,
    Critical = 4,
}

impl Status {
    pub fn is_raised(self) -> bool {
        self >= Self::Warning
    }

    pub fn name(self) -> &'static str {
        Self::name_of(self as i32)
    }

    /// Of a status in the database, which can be any number.
    pub fn name_of(number: i32) -> &'static str {
        match number {
            -2 => "REMOVED",
            -1 => "UNDEFINED",
            0 => "UNINITIALIZED",
            1 => "CLEAR",
            // no alert has it: it stands for the two that follow in a question
            2 => "RAISED",
            3 => "WARNING",
            4 => "CRITICAL",
            _ => "UNKNOWN",
        }
    }
}

/// A change of the status of an alert, or one more notification of a raised alert.
#[derive(Debug)]
pub struct Event<'a, S> {
    pub shown: &'a S,
    pub alert: u32,
    /// Counts the events of the alert.
    pub number: u32,
    pub rule: &'a Rule,
    /// The rule as it was written.
    pub source: &'a Arc<Identified>,
    /// The number that [`Rules::add`](super::Rules::add) got for it.
    pub rule_number: usize,
    pub chart: ChartId,
    pub summary: &'a [u8],
    pub info: &'a [u8],
    pub time: i64,
    pub old_status: Status,
    pub status: Status,
    pub old_value: f64,
    pub value: f64,
    /// Seconds that the notification waits.
    pub delay: i32,
    /// Seconds with the old status.
    pub duration: i64,
    /// Seconds since the alert was raised, whatever its level.
    pub raised_for: i64,
    pub silenced: bool,
    /// The rule wants no message when the alert is clear again.
    pub no_clear: bool,
    /// The alert has a `repeat`.
    pub repeating: bool,
    /// The status did not change: this is a repetition, and replaces no other event.
    pub repetition: bool,
}

/// The repeated message of an alert that is still raised.
#[derive(Debug)]
pub struct Reminder {
    pub(super) place: usize,
    pub(super) alert: u32,
}

/// Why no message is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsent {
    /// Only CLEAR, WARNING and CRITICAL are for users.
    InternalStatus,
    NoClearNotification,
    SameAsLastSent,
    NothingToClear,
    Silenced,
}

/// What a notification says beside its event.
#[derive(Debug, Clone, Copy)]
pub struct Message<'a> {
    pub entry: u32,
    pub expression: &'a [u8],
    /// The names in the expression with their values, or what is wrong with it.
    pub log: &'a [u8],
    pub raised_for: u32,
    pub warnings: &'a Others,
    pub criticals: &'a Others,
}

/// Other alerts that are raised on the node.
#[derive(Debug, Default)]
pub struct Others {
    pub count: usize,
    /// `name=time,...`, the last raised first, as many as fit in an argument of the script.
    pub list: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Calculation,
    Warning,
    Critical,
}

/// What a name in an expression stands for.
#[derive(Debug, Clone, Copy)]
pub struct Resolved {
    pub value: f64,
    /// In words, for users.
    pub source: &'static str,
    pub chart: ChartId,
}

/// What the engine asks while it is locked: nothing here may walk all charts or wait for a script.
pub trait Node {
    /// What others see of an alert. The engine keeps it with the alert, and gives it back with each question about that.
    type Shown;

    fn clock(&mut self) -> i64;

    /// `false` once the pass has to end: the Agent stops, or the node is not collected any more.
    fn goes_on(&self) -> bool;

    fn chart(&self, chart: ChartId) -> Chart;

    fn labels(&self, chart: ChartId) -> Vec<Label>;

    /// The name of the node.
    fn host(&self) -> Vec<u8>;

    fn host_labels(&self) -> Vec<Label>;

    /// How many labels, with their values, both charts have.
    fn common_labels(&self, a: ChartId, b: ChartId) -> usize;

    fn collection(&self, chart: ChartId) -> Collection;

    /// The times of the first and the last sample in the database.
    fn stored(&self, chart: ChartId) -> (i64, i64);

    /// The first dimension with this id or name.
    fn dimension(&self, chart: ChartId, name: &[u8], reading: Reading) -> Option<f64>;

    fn chart_variable(&self, chart: ChartId, name: &[u8]) -> Option<f64>;

    fn node_variable(&self, name: &[u8]) -> Option<f64>;

    /// Visits the chart with this id, then the charts of the context with this name, in the order in which they joined it: the
    /// first of several that fit equally gives the value. A chart is there only during its visit.
    fn charts_of(&self, name: &[u8], visit: &mut dyn FnMut(ChartId));

    /// Runs the `lookup` of the rule.
    fn query(&mut self, alert: &Self::Shown, chart: ChartId) -> Answer;

    /// Makes what others will see of a new alert, but does not show it yet. `None` if the chart gets none.
    fn make(&mut self, chart: ChartId, rule: &Shared) -> Option<Made<Self::Shown>>;

    /// The summary and the info of the alert with labels in them, when it is made and when labels have changed them. `None`
    /// stands for the text of the rule.
    fn texts(
        &mut self,
        _alert: &Self::Shown,
        _summary: Option<&Arc<[u8]>>,
        _info: Option<&Arc<[u8]>>,
    ) {
    }

    /// Shows a new alert to others. It is complete now.
    fn appear(&mut self, alert: &Alert<Self::Shown>) {
        self.publish(alert);
    }

    /// Shows the alert to others as it is now.
    fn publish(&mut self, _alert: &Alert<Self::Shown>) {}

    /// Nobody sees the alert any more.
    fn unmake(&mut self, _alert: &Self::Shown) {}

    /// Writes the event to the log and gives the number of the entry.
    fn record(&mut self, event: &Event<'_, Self::Shown>) -> u32;

    fn resolved(&mut self, _alert: &Self::Shown, _name: &[u8], _value: Option<Resolved>) {}

    fn evaluated(
        &mut self,
        _alert: &Self::Shown,
        _part: Part,
        _result: Result<f64, expression::Error>,
        _log: &[u8],
    ) {
    }
}

/// Where the notifications of a pass go, once the engine is not locked any more.
pub trait Outbox {
    /// `false` once nothing may be sent any more, as [`Node::goes_on`].
    fn goes_on(&self) -> bool;

    /// `false` for an alert that was deleted while the messages before this one were sent. See [`super::Engine::has_reminded`].
    fn has(&self, reminder: &Reminder) -> bool;

    /// The status in the last message that was sent for the alert, before this entry.
    fn last_sent(&mut self, alert: u32, entry: u32) -> Option<Status>;

    fn not_sent(&mut self, entry: u32, why: Unsent);

    fn send(&mut self, message: &Message<'_>);
}
