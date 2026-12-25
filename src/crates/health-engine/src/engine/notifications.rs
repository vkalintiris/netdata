// SPDX-License-Identifier: GPL-3.0-or-later
//! Events of alerts, and which of them become messages.

use super::node::{Event, Message, Node, Others, Status, Unsent};
use super::{Alert, Engine, Flags};

/// The space for one argument of the script, with its final zero.
const ARGUMENT_SIZE: usize = 8191;

/// An event whose notification is not decided.
#[derive(Debug, Clone, Copy)]
pub(super) struct Waiting {
    entry: u32,
    order: u64,
    due: i64,
    status: Status,
    duration: i64,
    raised_for: i64,
    silenced: bool,
    repeating: bool,
    no_clear: bool,
}

impl Waiting {
    pub(super) fn removed(entry: u32, due: i64) -> Self {
        Self {
            entry,
            order: 0,
            due,
            status: Status::Removed,
            duration: 0,
            raised_for: 0,
            silenced: false,
            repeating: false,
            no_clear: false,
        }
    }
}

/// A change of a status.
pub(super) struct Transition {
    pub old: Status,
    pub new: Status,
    pub old_value: f64,
    pub value: f64,
    pub time: i64,
    pub delay: i32,
}

/// The raised alerts of the node, the last raised first. Made for the first message of a pass.
type Raised = Option<Vec<usize>>;

impl Engine {
    /// Records a transition. The members of the alert that it changes are left to the caller.
    pub(super) fn change(&mut self, place: usize, change: &Transition, node: &mut impl Node) {
        let Transition { old, new, .. } = *change;
        let alert = self.alerts[place].as_mut().expect("it is there");
        let duration = change.time.saturating_sub(alert.changed).max(0);
        let raised_for = if old.is_raised() { duration } else { 0 };
        let raised_for = raised_for.saturating_add(alert.raised_before);
        alert.raised_before = if new.is_raised() { raised_for } else { 0 };

        // set only for an alert that is made, and for a status that expressions gave
        let is_evaluated = !matches!(new, Status::Removed | Status::Uninitialized);
        let waiting = Waiting {
            entry: 0,
            order: 0,
            due: change.time.saturating_add(change.delay.into()),
            status: new,
            duration,
            raised_for,
            silenced: is_evaluated && alert.flags.has(Flags::SILENCED),
            repeating: new != Status::Removed && alert.is_repeating(),
            no_clear: is_evaluated && alert.rule().no_clear_notification,
        };
        let entry = node.record(&event(alert, change, &waiting, false));
        alert.next_event += 1;
        let id = alert.id;
        self.wait(id, Waiting { entry, ..waiting });
    }

    pub(super) fn wait(&mut self, alert: u32, waiting: Waiting) {
        self.events += 1;
        let order = self.events;
        self.waiting.insert(alert, Waiting { order, ..waiting });
    }

    /// The end of a pass: repetitions first, then the events that are due.
    pub(super) fn notify(&mut self, now: i64, repeat: bool, node: &mut impl Node) {
        let clock = node.clock();
        let mut due: Vec<(u32, Waiting)> = Vec::new();
        self.waiting.retain(|alert, waiting| {
            let is_due = clock >= waiting.due;
            if is_due {
                due.push((*alert, *waiting));
            }
            !is_due
        });
        due.sort_unstable_by_key(|(_, waiting)| std::cmp::Reverse(waiting.order));

        let mut raised = None;
        if repeat {
            for place in 0..self.alerts.len() {
                self.repeat(place, now, &mut raised, node);
            }
        }
        for (alert, waiting) in due {
            self.decide(alert, &waiting, &mut raised, node);
        }
    }

    fn repeat(&mut self, place: usize, now: i64, raised: &mut Raised, node: &mut impl Node) {
        let Some(alert) = &mut self.alerts[place] else {
            return;
        };
        let every = match alert.status {
            Status::Warning => alert.rule().repeat.warning,
            Status::Critical => alert.rule().repeat.critical,
            _ => return,
        };
        if !alert.is_repeating() || alert.delay_until > now {
            return;
        }
        alert.flags.set(Flags::REPEATED, false);
        // as in C, where a number that does not fit is negative
        let every = every as i32;
        if every <= 0 || alert.last_repeat.saturating_add(every.into()) > now {
            return;
        }

        alert.last_repeat = now;
        alert.repeats = alert.repeats.saturating_add(1);
        let duration = now.saturating_sub(alert.changed).max(0);
        let waiting = Waiting {
            entry: 0,
            order: 0,
            due: 0,
            status: alert.status,
            duration,
            raised_for: if alert.old_status.is_raised() {
                duration
            } else {
                0
            },
            silenced: alert.flags.has(Flags::SILENCED),
            repeating: true,
            no_clear: alert.rule().no_clear_notification,
        };
        let last = Transition {
            old: alert.old_status,
            new: alert.status,
            old_value: alert.old_value,
            value: alert.value,
            time: now,
            delay: alert.last_delay,
        };
        let entry = node.record(&event(alert, &last, &waiting, true));
        alert.next_event += 1;
        alert.flags.set(Flags::REPEATED, true);
        let id = alert.id;
        self.decide(id, &Waiting { entry, ..waiting }, raised, node);
    }

    fn decide(&self, alert: u32, event: &Waiting, raised: &mut Raised, node: &mut impl Node) {
        let why = if event.status < Status::Clear {
            Some(Unsent::InternalStatus)
        } else if event.no_clear && event.status == Status::Clear {
            Some(Unsent::NoClearNotification)
        } else {
            let last = if event.no_clear {
                None
            } else {
                Some(node.last_sent(alert, event.entry))
            };
            match last {
                Some(Some(last)) if last == event.status && !event.repeating => {
                    Some(Unsent::SameAsLastSent)
                }
                Some(None) if event.status == Status::Clear => Some(Unsent::NothingToClear),
                _ => event.silenced.then_some(Unsent::Silenced),
            }
        };
        if let Some(why) = why {
            node.not_sent(event.entry, why);
            return;
        }

        let raised = raised.get_or_insert_with(|| self.raised(node));
        let others = |status| self.others(raised, alert, status);
        // C looks for it among the alerts of collected charts, and takes the status it has now
        let own = self
            .alerts()
            .find(|own| own.id == alert && node.collection(own.chart).last != 0);
        let (expression, log) = own.map_or((None, &[][..]), |own| {
            if own.status == Status::Critical {
                (own.rule().critical.as_ref(), &own.critical_log[..])
            } else {
                (own.rule().warning.as_ref(), &own.warning_log[..])
            }
        });
        let raised_for = if event.repeating && event.status.is_raised() {
            event.duration
        } else {
            event.raised_for
        };
        node.send(&Message {
            entry: event.entry,
            expression: expression.map_or(&[], |expression| expression.source()),
            log,
            raised_for: u32::try_from(raised_for).unwrap_or(u32::MAX),
            warnings: &others(Status::Warning),
            criticals: &others(Status::Critical),
        });
    }

    fn raised(&self, node: &impl Node) -> Vec<usize> {
        let is_shown =
            |alert: &Alert| alert.status.is_raised() && node.collection(alert.chart).last != 0;
        let mut raised: Vec<(std::cmp::Reverse<i64>, u32, usize)> = self
            .alerts
            .iter()
            .enumerate()
            .filter_map(|(place, alert)| Some((place, alert.as_ref()?)))
            .filter(|(_, alert)| is_shown(alert))
            .map(|(place, alert)| (std::cmp::Reverse(alert.changed), alert.id, place))
            .collect();
        raised.sort_unstable();
        raised.into_iter().map(|(_, _, place)| place).collect()
    }

    fn others(&self, raised: &[usize], than: u32, status: Status) -> Others {
        let mut others = Others::default();
        let mut is_full = false;
        for alert in raised.iter().flat_map(|place| &self.alerts[*place]) {
            if alert.status != status || alert.id == than {
                continue;
            }
            others.count += 1;
            if is_full {
                continue;
            }
            let length = others.list.len();
            if length > 0 {
                others.list.push(b',');
            }
            others.list.extend_from_slice(&alert.shared.name);
            others
                .list
                .extend_from_slice(format!("={}", alert.changed).as_bytes());
            if others.list.len() >= ARGUMENT_SIZE {
                others.list.truncate(length);
                is_full = true;
            }
        }
        others
    }
}

fn event<'a>(
    alert: &'a Alert,
    change: &Transition,
    waiting: &Waiting,
    repetition: bool,
) -> Event<'a> {
    Event {
        alert: alert.id,
        number: alert.next_event,
        rule: alert.rule(),
        hash: alert.shared.hash,
        chart: alert.chart,
        summary: alert.summary(),
        info: alert.info(),
        time: change.time,
        old_status: change.old,
        status: change.new,
        old_value: change.old_value,
        value: change.value,
        delay: change.delay,
        duration: waiting.duration,
        raised_for: waiting.raised_for,
        silenced: waiting.silenced,
        no_clear: waiting.no_clear,
        repeating: waiting.repeating,
        repetition,
    }
}
