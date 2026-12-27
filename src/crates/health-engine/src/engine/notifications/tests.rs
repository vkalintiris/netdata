// SPDX-License-Identifier: GPL-3.0-or-later
//! What no trace shows: passes that the node ends early, and alerts that go while messages are sent.
use super::super::{node::*, rules::*, *};
use super::*;
use crate::{
    expression::Expression,
    pattern::{Label, Pattern},
    rule::{Repeat, Rule},
    silencers::{Choice, Selector},
};
use std::cell::Cell;

/// Charts with one value each, which are collected each second.
#[derive(Default)]
struct Fake {
    now: i64,
    /// The time of the oldest sample.
    first: i64,
    values: Vec<f64>,
    /// A chart that has no samples yet since the node came back.
    is_new: Option<ChartId>,
    /// How often it still goes on.
    left: Cell<usize>,
    made: u32,
    entries: u32,
    /// The alerts that were shown, with their statuses.
    shown: Vec<(u32, Status)>,
    /// What each query finds.
    found: Option<Answer>,
}

impl Node for Fake {
    fn clock(&mut self) -> i64 {
        self.now
    }

    fn goes_on(&self) -> bool {
        let left = self.left.get();
        self.left.set(left.saturating_sub(1));
        left > 0
    }

    fn chart(&self, chart: ChartId) -> Chart {
        Chart {
            id: chart.0.to_string().into_bytes().into(),
            ..Chart::default()
        }
    }

    fn labels(&self, _: ChartId) -> Vec<Label> {
        Vec::new()
    }

    fn host(&self) -> Vec<u8> {
        Vec::new()
    }

    fn host_labels(&self) -> Vec<Label> {
        Vec::new()
    }

    fn common_labels(&self, _: ChartId, _: ChartId) -> usize {
        0
    }

    fn collection(&self, chart: ChartId) -> Collection {
        Collection {
            every: 1,
            last: if self.is_new == Some(chart) {
                0
            } else {
                self.now
            },
            samples: 100,
            obsolete: false,
            labels_version: 0,
        }
    }

    fn stored(&self, _: ChartId) -> (i64, i64) {
        (self.first, self.now)
    }

    fn dimension(&self, chart: ChartId, name: &[u8], _: Reading) -> Option<f64> {
        (name == b"value").then(|| self.values[chart.0 as usize])
    }

    fn chart_variable(&self, _: ChartId, _: &[u8]) -> Option<f64> {
        None
    }

    fn node_variable(&self, _: &[u8]) -> Option<f64> {
        None
    }

    fn charts_of(&self, _: &[u8], _: &mut dyn FnMut(ChartId)) {}

    fn query(&mut self, _: Handle, _: ChartId) -> Answer {
        self.found.expect("no rule has a lookup")
    }

    fn make(&mut self, _: ChartId, _: &Shared) -> Option<Made> {
        self.made += 1;
        Some(Made {
            handle: Handle(self.made.into()),
            alert: self.made,
            next_event: 1,
        })
    }

    fn publish(&mut self, alert: &Alert) {
        self.shown.push((alert.id, alert.status));
    }

    fn record(&mut self, _: &Event<'_>) -> u32 {
        self.entries += 1;
        self.entries
    }
}

/// Notes the entries that were sent.
#[derive(Default)]
struct Letters {
    left: Cell<usize>,
    gone: Vec<u32>,
    sent: Vec<u32>,
    last: Option<Status>,
}

impl Outbox for Letters {
    fn goes_on(&self) -> bool {
        let left = self.left.get();
        self.left.set(left.saturating_sub(1));
        left > 0
    }

    fn has(&self, reminder: &Reminder) -> bool {
        !self.gone.contains(&reminder.alert)
    }

    fn last_sent(&mut self, _: u32, _: u32) -> Option<Status> {
        self.last
    }

    fn not_sent(&mut self, _: u32, _: Unsent) {}

    fn send(&mut self, message: &Message<'_>) {
        self.sent.push(message.entry);
    }
}

const ALWAYS: usize = usize::MAX;

/// An alert on each of these charts, evaluated each second, and reminders each `repeat` seconds.
fn engine(charts: u64, repeat: u32) -> (Engine, Fake) {
    let mut rules = Rules::new(Pattern::default());
    for chart in 0..charts {
        let expression = |text: &str| Expression::parse(text.as_bytes()).ok();
        rules.add(
            chart as usize,
            Rule {
                name: format!("alert{chart}").into(),
                enabled: true,
                on: chart.to_string().into(),
                calculation: expression("$value"),
                warning: expression("$this > 5"),
                critical: expression("$this > 90"),
                every: 1,
                repeat: Repeat {
                    warning: repeat,
                    critical: 0,
                },
                ..Rule::default()
            },
        );
    }
    let mut node = Fake {
        now: 1000,
        values: vec![0.0; charts as usize],
        left: ALWAYS.into(),
        ..Fake::default()
    };
    let mut engine = Engine::default();
    for chart in (0..charts).map(ChartId) {
        for shared in rules.matching(None, chart, &node) {
            engine.attach(chart, &shared, &mut node);
        }
    }
    (engine, node)
}

/// One pass, one second later.
fn pass(engine: &mut Engine, node: &mut Fake) -> Option<Pass> {
    node.now += 1;
    engine.run(node.now, node)
}

fn statuses(engine: &Engine) -> Vec<Status> {
    engine.alerts().map(|alert| alert.status).collect()
}

use Status::{Clear, Critical, Warning};

#[test]
fn a_pass_that_ends_early_loses_nothing() {
    let (mut engine, mut node) = engine(3, 0);
    pass(&mut engine, &mut node).expect("a pass");
    node.values = vec![9.0; 3];
    // Three values and three statuses: it can end before each.
    for left in 0..6 {
        node.left = left.into();
        assert!(pass(&mut engine, &mut node).is_none(), "after {left}");
    }
    assert_eq!(statuses(&engine), [Warning, Warning, Clear]);
    node.left = ALWAYS.into();
    let last = pass(&mut engine, &mut node).expect("a pass");
    assert_eq!(statuses(&engine), [Warning; 3]);
    let mut outbox = Letters {
        left: ALWAYS.into(),
        ..Letters::default()
    };
    assert!(last.notify(&mut outbox));
    assert_eq!(outbox.sent.len(), 3);
}

#[test]
fn a_query_that_fails_is_shown_with_the_alert() {
    let (_, mut node) = engine(1, 0);
    let mut rules = Rules::new(Pattern::default());
    rules.add(
        0,
        Rule {
            name: "average".into(),
            enabled: true,
            on: "0".into(),
            warning: Expression::parse(b"$this > 5").ok(),
            after: -10,
            every: 1,
            ..Rule::default()
        },
    );
    let mut engine = Engine::default();
    for shared in rules.matching(None, ChartId(0), &node) {
        engine.attach(ChartId(0), &shared, &mut node);
    }
    for (value, empty, flags) in [
        (Some(9.0), false, Flags::RUNNABLE.0),
        (None, false, Flags::RUNNABLE.0 | Flags::QUERY_FAILED.0),
        (Some(9.0), true, Flags::RUNNABLE.0 | Flags::QUERY_EMPTY.0),
    ] {
        node.found = Some(Answer {
            value,
            empty,
            after: 990,
            before: 1000,
        });
        pass(&mut engine, &mut node).expect("a pass");
        let alert = engine.alerts().next().expect("an alert");
        assert_eq!(
            (alert.flags.0, alert.value.is_nan()),
            (flags, flags != Flags::RUNNABLE.0)
        );
    }
}

#[test]
fn a_message_has_no_expression_while_the_chart_is_new() {
    for (is_new, has_expression) in [(None, true), (Some(ChartId(0)), false)] {
        let (mut engine, mut node) = engine(1, 0);
        pass(&mut engine, &mut node).expect("a pass");
        node.values = vec![9.0];
        let stopped = pass(&mut engine, &mut node).expect("a pass");
        engine.keep(&stopped);
        node.is_new = is_new;
        let next = pass(&mut engine, &mut node).expect("a pass");
        assert_eq!(next.due.len(), 1);
        assert_eq!(!next.due[0].expression.is_empty(), has_expression);
    }
}

#[test]
fn messages_that_were_not_decided_are_kept() {
    let (mut engine, mut node) = engine(3, 0);
    pass(&mut engine, &mut node).expect("a pass");
    node.values = vec![9.0, 9.0, 0.0];
    let stopped = pass(&mut engine, &mut node).expect("a pass");
    let mut outbox = Letters::default();
    assert!(!stopped.notify(&mut outbox) && outbox.sent.is_empty());
    // One of them has news before they are kept: these stay.
    node.values = vec![99.0, 9.0, 0.0];
    engine.waiting.clear();
    let entry = node.entries + 1;
    engine.run(node.now + 1, &mut node).expect("a pass");
    engine.wait(1, Waiting::removed(entry, 0));
    engine.keep(&stopped);
    let waiting = |alert: u32| format!("{:?}", engine.waiting[&alert]);
    assert!(waiting(1).contains(&format!("entry: {entry},")));
    assert!(waiting(2).contains("status: Warning"));
    // Once the first is decided, the others are too, whatever the node says.
    node.now += 1;
    let next = pass(&mut engine, &mut node).expect("a pass");
    let mut outbox = Letters {
        left: 1.into(),
        ..Letters::default()
    };
    assert!(next.notify(&mut outbox));
    assert_eq!(outbox.sent.len(), 1);
    assert_eq!(outbox.left.get(), 0);
}

/// A pass with reminders of the first two alerts and the event of the third.
fn reminders() -> (Engine, Fake, Pass) {
    let (mut engine, mut node) = engine(6, 10);
    pass(&mut engine, &mut node).expect("a pass");
    node.values = vec![9.0, 9.0, 0.0, 0.0, 0.0, 0.0];
    pass(&mut engine, &mut node).expect("a pass");
    for _ in 0..9 {
        let quiet = pass(&mut engine, &mut node).expect("a pass");
        assert!(quiet.due.is_empty());
    }
    node.values[2] = 9.0;
    let last = pass(&mut engine, &mut node).expect("a pass");
    (engine, node, last)
}

#[test]
fn reminders_stop_one_by_one() {
    let (_, _, last) = reminders();
    let is_reminder: Vec<bool> = last.due.iter().map(|due| due.reminder.is_some()).collect();
    assert_eq!(is_reminder, [true, true, false]);
    // They are not in the log.
    assert_eq!(
        last.entries().collect::<Vec<_>>(),
        [last.due[2].event.entry]
    );

    for (left, is_complete, sent) in [(0, false, 0), (1, false, 1), (2, false, 2), (3, true, 3)] {
        let mut outbox = Letters {
            left: left.into(),
            ..Letters::default()
        };
        assert_eq!(last.notify(&mut outbox), is_complete);
        assert_eq!(outbox.sent.len(), sent);
    }
}

#[test]
fn an_alert_that_is_gone_has_events_but_no_reminders() {
    let (_, _, last) = reminders();
    for (gone, sent) in [(1, 2), (2, 2), (3, 3)] {
        let mut outbox = Letters {
            left: ALWAYS.into(),
            gone: vec![gone],
            ..Letters::default()
        };
        assert!(last.notify(&mut outbox));
        assert_eq!(outbox.sent.len(), sent);
    }
}

#[test]
fn the_engine_knows_which_alerts_are_gone() {
    let (mut engine, mut node, last) = reminders();
    let has = |engine: &Engine| -> Vec<bool> {
        let reminders = last.due.iter().filter_map(|due| due.reminder.as_ref());
        reminders.map(|one| engine.has_reminded(one)).collect()
    };
    assert_eq!(has(&engine), [true, true]);
    engine.detach_chart(ChartId(0), &mut node);
    assert_eq!(has(&engine), [false, true]);
    // Now most places are empty, and the two that are left get other places.
    for chart in 2..5 {
        engine.detach_chart(ChartId(chart), &mut node);
    }
    assert_eq!(engine.alerts.len(), 2);
    assert_eq!(has(&engine), [false, true]);
}

#[test]
fn a_disabled_alert_is_shown_as_such_at_once() {
    let (mut engine, mut node) = engine(2, 0);
    pass(&mut engine, &mut node).expect("a pass");
    let selector = Selector {
        alerts: Some(Choice::new(b"alert1")),
        ..Selector::default()
    };
    engine.silencers = Arc::new(Silencers {
        all: false,
        kind: Silence::Alerts,
        selectors: vec![selector],
    });
    node.shown.clear();
    pass(&mut engine, &mut node).expect("a pass");
    let shown: Vec<u32> = node.shown.iter().map(|(alert, _)| *alert).collect();
    assert!(shown.contains(&2), "{shown:?}");
    node.shown.clear();
    pass(&mut engine, &mut node).expect("a pass");
    // It did not change again.
    assert!(node.shown.iter().all(|(alert, _)| *alert == 1));
    node.values = vec![99.0; 2];
    pass(&mut engine, &mut node).expect("a pass");
    assert_eq!(statuses(&engine), [Critical, Clear]);
}

/// The list of others when their names have these lengths.
fn others(lengths: &[usize]) -> Others {
    let raised = |(alert, length): (u32, &usize)| Raised {
        alert,
        name: vec![b'x'; *length].into(),
        status: Status::Warning,
        since: 1,
    };
    let pass = Pass {
        next: None,
        due: Vec::new(),
        raised: (1..).zip(lengths).map(raised).collect(),
    };
    pass.others(0, Status::Warning)
}

#[test]
fn the_list_of_others_ends_at_a_whole_one() {
    // `=1` after each name, a comma between two, and a zero at the end of the argument.
    for (last, is_in) in [(4089, true), (4090, false)] {
        let others = others(&[4096, last, 1]);
        assert_eq!(others.count, 3);
        let length = if is_in { ARGUMENT_SIZE - 1 } else { 4098 };
        // Nothing comes after the first that does not fit, also when it would.
        assert_eq!(others.list.len(), length, "{last}");
    }
}

/// As after a restart with a clock that was set back.
#[test]
fn an_alert_waits_while_all_samples_are_in_the_future() {
    let (mut engine, mut node) = engine(1, 0);
    node.first = node.now + 4;
    let statuses: Vec<_> = (0..4)
        .map(|_| {
            pass(&mut engine, &mut node).expect("a pass");
            statuses(&engine)[0]
        })
        .collect();
    // From one interval before the first sample on.
    let waits = Status::Uninitialized;
    assert_eq!(statuses, [waits, waits, Clear, Clear]);
}

#[test]
fn an_alert_without_new_samples_is_not_among_the_others() {
    let (mut engine, mut node) = engine(4, 0);
    pass(&mut engine, &mut node).expect("a pass");
    node.values = vec![9.0, 9.0, 9.0, 0.0];
    let raised = pass(&mut engine, &mut node).expect("a pass");
    assert_eq!(raised.others(0, Status::Warning).count, 3);
    // The list is only made when there is something to send.
    node.values = vec![9.0; 4];
    node.is_new = Some(ChartId(1));
    let next = pass(&mut engine, &mut node).expect("a pass");
    assert_eq!(statuses(&engine), [Warning; 4]);
    assert_eq!(next.others(0, Status::Warning).count, 3);
}
