// SPDX-License-Identifier: GPL-3.0-or-later
//! What the engine asks from the node it runs for, and what it tells it.

use crate::expression;
use crate::pattern::Label;
use crate::rule::Rule;

/// The number of a chart, given by the node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChartId(pub u64);

#[derive(Debug, Clone, Copy)]
pub struct Chart<'a> {
    pub id: &'a [u8],
    pub name: &'a [u8],
    pub context: &'a [u8],
    pub family: &'a [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// The chart gets the alerts that it does not have.
    New,
    /// The labels of the chart or of the node, or the name of the chart: its alerts are made again.
    Labels,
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
    /// Another number when the labels of the chart are others: they can change without a [`Change`].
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

/// What the log knows of an alert, also from before a restart.
#[derive(Debug, Clone, Copy)]
pub struct Known {
    /// The number of the alert, a new one if it is not known.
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
    pub fn name(self) -> &'static str {
        match self {
            Self::Removed => "REMOVED",
            Self::Undefined => "UNDEFINED",
            Self::Uninitialized => "UNINITIALIZED",
            Self::Clear => "CLEAR",
            Self::Warning => "WARNING",
            Self::Critical => "CRITICAL",
        }
    }

    pub fn is_raised(self) -> bool {
        self >= Self::Warning
    }
}

/// A change of the status of an alert, or one more notification of a raised alert.
#[derive(Debug, Clone, Copy)]
pub struct Event<'a> {
    pub alert: u32,
    /// Counts the events of the alert.
    pub number: u32,
    pub rule: &'a Rule,
    pub hash: [u8; 16],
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

pub trait Node {
    fn clock(&mut self) -> i64;

    /// All charts, in the order of the node.
    fn charts(&mut self) -> Vec<ChartId>;

    /// The charts that changed since the last call, in the same order.
    fn changed_charts(&mut self) -> Vec<(ChartId, Change)>;

    fn chart(&self, chart: ChartId) -> Chart<'_>;

    fn labels(&self, chart: ChartId) -> Vec<Label>;

    /// How many labels, with their values, both charts have.
    fn common_labels(&self, a: ChartId, b: ChartId) -> usize;

    fn collection(&self, chart: ChartId) -> Collection;

    /// The times of the first and the last sample in the database.
    fn stored(&self, chart: ChartId) -> (i64, i64);

    /// The first dimension with this id or name.
    fn dimension(&self, chart: ChartId, name: &[u8], reading: Reading) -> Option<f64>;

    fn chart_variable(&self, chart: ChartId, name: &[u8]) -> Option<f64>;

    fn node_variable(&self, name: &[u8]) -> Option<f64>;

    /// The chart with this id, then the charts of the context with this name, in the order in which they joined it: the first
    /// of several that fit equally gives the value.
    fn charts_of(&self, name: &[u8]) -> Vec<ChartId>;

    /// Runs the `lookup` of the rule.
    fn query(&mut self, alert: u32, chart: ChartId, rule: &Rule) -> Answer;

    fn known(&mut self, name: &[u8], chart: ChartId, hash: &[u8; 16]) -> Known;

    /// The status in the last message that was sent for the alert, before this entry.
    fn last_sent(&mut self, alert: u32, entry: u32) -> Option<Status>;

    /// Writes the event to the log and gives the number of the entry.
    fn record(&mut self, event: &Event<'_>) -> u32;

    fn not_sent(&mut self, entry: u32, why: Unsent);

    fn send(&mut self, message: &Message<'_>);

    fn resolved(&mut self, _alert: u32, _name: &[u8], _value: Option<Resolved>) {}

    fn evaluated(
        &mut self,
        _alert: u32,
        _part: Part,
        _result: Result<f64, expression::Error>,
        _log: &[u8],
    ) {
    }
}
