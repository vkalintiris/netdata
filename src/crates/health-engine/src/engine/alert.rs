// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use super::node::{ChartId, Made, Node, Part, Status};
use super::rules::Shared;
use crate::pattern::Label;
use crate::rule::Rule;

/// A rule on a chart. Times are in seconds since 1970, 0 for never.
#[derive(Debug)]
pub struct Alert<S> {
    /// See [`Node::Shown`].
    pub shown: S,
    pub id: u32,
    pub chart: ChartId,
    pub(super) shared: Arc<Shared>,
    pub(super) next_event: u32,
    /// The texts of the rule with the labels of the chart in them, if it asks for some.
    summary: Option<Arc<[u8]>>,
    info: Option<Arc<[u8]>>,
    /// Of the labels that are in the texts.
    pub(super) labels_version: u32,

    pub status: Status,
    pub old_status: Status,
    pub value: f64,
    pub old_value: f64,
    pub flags: Flags,
    /// When the status changed, and the value at that time.
    pub changed: i64,
    pub changed_value: f64,
    pub updated: i64,
    pub next: i64,
    /// The time that the last query was about.
    pub after: i64,
    pub before: i64,

    pub delay_until: i64,
    pub delay_up: i32,
    pub delay_down: i32,
    pub last_delay: i32,
    pub last_repeat: i64,
    pub repeats: u32,

    /// How long it had been raised at its last event, if it was raised before and after it.
    pub(super) raised_before: i64,
    pub(super) warning_log: Box<[u8]>,
    pub(super) critical_log: Box<[u8]>,
}

/// With the bits that the API of the Agent has names for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flags(pub u32);

impl Flags {
    pub(super) const QUERY_FAILED: Self = Self(1 << 0);
    pub(super) const QUERY_EMPTY: Self = Self(1 << 1);
    pub(super) const CALCULATION_ERROR: Self = Self(1 << 3);
    pub(super) const WARNING_ERROR: Self = Self(1 << 4);
    pub(super) const CRITICAL_ERROR: Self = Self(1 << 5);
    pub(super) const RUNNABLE: Self = Self(1 << 6);
    pub const DISABLED: Self = Self(1 << 7);
    pub const SILENCED: Self = Self(1 << 8);
    /// The last event was a repetition, or a change to CLEAR. Nothing depends on it.
    pub(super) const REPEATED: Self = Self(1 << 9);

    pub(crate) fn has(self, flag: Self) -> bool {
        self.0 & flag.0 != 0
    }

    pub(super) fn set(&mut self, flag: Self, on: bool) {
        if on {
            self.0 |= flag.0;
        } else {
            self.0 &= !flag.0;
        }
    }
}

impl<S> Alert<S> {
    pub(super) fn new(shared: Arc<Shared>, chart: ChartId, made: Made<S>, now: i64) -> Self {
        Self {
            shown: made.shown,
            id: made.alert,
            chart,
            next_event: made.next_event,
            summary: None,
            info: None,
            labels_version: 0,
            shared,
            status: Status::Uninitialized,
            old_status: Status::Uninitialized,
            value: f64::NAN,
            old_value: f64::NAN,
            flags: Flags::default(),
            changed: now,
            changed_value: f64::NAN,
            updated: 0,
            next: 0,
            after: 0,
            before: 0,
            delay_until: 0,
            delay_up: 0,
            delay_down: 0,
            last_delay: 0,
            last_repeat: 0,
            repeats: 0,
            raised_before: 0,
            warning_log: Box::default(),
            critical_log: Box::default(),
        }
    }

    /// Puts the labels of the chart into the texts.
    pub(super) fn fill_texts(&mut self, labels_version: u32, node: &mut impl Node<Shown = S>) {
        let chart = node.chart(self.chart);
        let filled = |text: &[u8]| -> Option<Arc<[u8]>> {
            if !text.windows(2).any(|pair| pair == b"${") {
                return None;
            }
            // as in C, nothing at all is not a text: then the one of the rule is shown
            let filled = fill_in(text, &chart.family, &node.labels(self.chart));
            (!filled.is_empty()).then(|| filled.into())
        };
        self.summary = filled(&self.shared.rule.summary);
        self.info = filled(&self.shared.rule.info);
        self.labels_version = labels_version;
        node.texts(&self.shown, self.summary.as_ref(), self.info.as_ref());
    }

    pub fn rule(&self) -> &Rule {
        &self.shared.rule
    }

    pub fn summary(&self) -> &[u8] {
        self.summary.as_deref().unwrap_or(&self.rule().summary)
    }

    pub fn info(&self) -> &[u8] {
        self.info.as_deref().unwrap_or(&self.rule().info)
    }

    pub(super) fn is_repeating(&self) -> bool {
        let repeat = self.rule().repeat;
        repeat.warning > 0 || repeat.critical > 0
    }

    pub(super) fn log_mut(&mut self, part: Part) -> Option<&mut Box<[u8]>> {
        match part {
            Part::Calculation => None,
            Part::Warning => Some(&mut self.warning_log),
            Part::Critical => Some(&mut self.critical_log),
        }
    }
}

/// The longest `${...}` that is replaced.
const LONGEST_VARIABLE: usize = 99;

/// Puts the family and the labels of a chart in place of `${family}` and `${label:x}`. As in C, a `$` without `{` ends it: what
/// follows stays as it is.
fn fill_in(text: &[u8], family: &[u8], labels: &[Label]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.iter().position(|c| *c == b'$')
        && rest.get(start + 1) == Some(&b'{')
    {
        out.extend_from_slice(&rest[..start]);
        rest = &rest[start..];

        let room = &rest[..rest.len().min(LONGEST_VARIABLE)];
        let length = room
            .iter()
            .position(|c| *c == b'}')
            .map_or(room.len(), |end| end + 1);
        let variable = &rest[..length];
        let value = if variable == b"${family}" {
            Some(family)
        } else {
            let name = variable
                .strip_prefix(b"${label:")
                .and_then(|name| name.strip_suffix(b"}"));
            let label = labels.iter().find(|(label, _)| Some(&label[..]) == name);
            label.map(|(_, value)| &value[..])
        };
        if let Some(value) = value {
            out.extend_from_slice(value);
            rest = &rest[length..];
        } else {
            out.push(b'$');
            rest = &rest[1..];
        }
    }
    out.extend_from_slice(rest);
    out
}
