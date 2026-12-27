// SPDX-License-Identifier: GPL-3.0-or-later
//! Events of alerts, and which of them become messages.

use std::collections::HashMap;
use std::sync::Arc;

use super::node::{Event, Message, Node, Others, Outbox, Reminder, Status, Unsent};
use super::{Alert, Engine, Flags};
use crate::expression::Expression;
use crate::message::ARGUMENT_SIZE;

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

/// An event that is due, with what its message needs.
#[derive(Debug)]
struct Due {
    /// None for an event.
    reminder: Option<Reminder>,
    alert: u32,
    event: Waiting,
    expression: Box<[u8]>,
    log: Box<[u8]>,
}

#[derive(Debug)]
struct Raised {
    alert: u32,
    name: Arc<[u8]>,
    status: Status,
    since: i64,
}

/// What came out of a pass over the alerts.
#[derive(Debug)]
pub struct Pass {
    /// When the next one is due.
    pub next: Option<i64>,
    /// Repetitions first, then the events, the newest first.
    due: Vec<Due>,
    /// The last raised first. Empty if there is no message to send.
    raised: Vec<Raised>,
}

impl<S> Engine<S> {
    /// Records a transition. The members of the alert that it changes are left to the caller.
    pub(super) fn change(
        &mut self,
        place: usize,
        change: &Transition,
        node: &mut impl Node<Shown = S>,
    ) {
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

    /// Takes back the events of a pass that did not become messages, for a later one.
    pub fn keep(&mut self, pass: &Pass) {
        for due in &pass.due {
            // a repetition has no order, and comes again when it is time for it
            if due.event.order != 0 {
                self.waiting.entry(due.alert).or_insert(due.event);
            }
        }
    }

    pub(super) fn finish(
        &mut self,
        now: i64,
        repeat: bool,
        next: Option<i64>,
        node: &mut impl Node<Shown = S>,
    ) -> Pass {
        let clock = node.clock();
        let mut waiting: Vec<(u32, Waiting)> = self
            .waiting
            .extract_if(|_, waiting| clock >= waiting.due)
            .collect();
        waiting.sort_unstable_by_key(|(_, waiting)| std::cmp::Reverse(waiting.order));

        let mut events = Vec::new();
        if repeat {
            for place in 0..self.alerts.len() {
                events.extend(self.repeat(place, now, node));
            }
        }
        events.append(&mut waiting);

        let raised = if events.iter().any(|(_, event)| event.never_sent().is_none()) {
            self.raised(node)
        } else {
            Vec::new()
        };
        let due = self.with_expressions(events, node);
        Pass { next, due, raised }
    }

    fn repeat(
        &mut self,
        place: usize,
        now: i64,
        node: &mut impl Node<Shown = S>,
    ) -> Option<(u32, Waiting)> {
        let alert = self.alerts[place].as_mut()?;
        let every = match alert.status {
            Status::Warning => alert.rule().repeat.warning,
            Status::Critical => alert.rule().repeat.critical,
            _ => return None,
        };
        if !alert.is_repeating() || alert.delay_until > now {
            return None;
        }
        // as in C, where a number that does not fit is negative
        let every = every as i32;
        if every <= 0 || alert.last_repeat.saturating_add(every.into()) > now {
            if alert.flags.has(Flags::REPEATED) {
                alert.flags.set(Flags::REPEATED, false);
                self.publish(place, node);
            }
            return None;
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
        self.publish(place, node);
        Some((id, Waiting { entry, ..waiting }))
    }

    /// Whether the alert was not deleted since the pass, while the messages before its own were sent.
    pub fn has_reminded(&self, reminder: &Reminder) -> bool {
        let is_it = |alert: &Alert<S>| alert.id == reminder.alert;
        let at_its_place = self.alerts.get(reminder.place).and_then(Option::as_deref);
        // Others that were deleted can have changed its place.
        at_its_place.is_some_and(is_it) || self.alerts().any(is_it)
    }

    /// C looks for the alert among those of collected charts, and takes the expression of the status that it has now.
    fn with_expressions(&self, events: Vec<(u32, Waiting)>, node: &impl Node) -> Vec<Due> {
        let sendable = events
            .iter()
            .filter(|(_, event)| event.never_sent().is_none());
        let mut places: HashMap<u32, Option<usize>> = sendable.map(|(id, _)| (*id, None)).collect();
        if !places.is_empty() {
            for (place, alert) in self.alerts.iter().enumerate() {
                if let Some(alert) = alert
                    && let Some(found) = places.get_mut(&alert.id)
                {
                    *found = Some(place);
                }
            }
        }
        let with_expression = |(id, event): (u32, Waiting)| {
            let place = places.get(&id).copied().flatten();
            let alert = place.and_then(|place| self.alerts[place].as_ref());
            let alert = alert.filter(|alert| node.collection(alert.chart).last != 0);
            let (expression, log) = alert.map_or((None, &[][..]), |alert| {
                if alert.status == Status::Critical {
                    (alert.rule().critical.as_ref(), &alert.critical_log[..])
                } else {
                    (alert.rule().warning.as_ref(), &alert.warning_log[..])
                }
            });
            Due {
                reminder: place
                    .filter(|_| event.order == 0)
                    .map(|place| Reminder { place, alert: id }),
                alert: id,
                event,
                expression: expression.map_or(&[][..], Expression::source).into(),
                log: log.into(),
            }
        };
        events.into_iter().map(with_expression).collect()
    }

    fn raised(&self, node: &impl Node) -> Vec<Raised> {
        let is_shown =
            |alert: &&Alert<S>| alert.status.is_raised() && node.collection(alert.chart).last != 0;
        let mut raised: Vec<Raised> = self
            .alerts()
            .filter(is_shown)
            .map(|alert| Raised {
                alert: alert.id,
                name: alert.shared.name.clone(),
                status: alert.status,
                since: alert.changed,
            })
            .collect();
        raised.sort_by_key(|raised| (std::cmp::Reverse(raised.since), raised.alert));
        raised
    }
}

impl Waiting {
    /// Why there will be no message, if that does not depend on the ones sent before.
    fn never_sent(&self) -> Option<Unsent> {
        if self.status < Status::Clear {
            Some(Unsent::InternalStatus)
        } else if self.no_clear && self.status == Status::Clear {
            Some(Unsent::NoClearNotification)
        } else {
            None
        }
    }

    fn why_not_sent(&self, alert: u32, outbox: &mut impl Outbox) -> Option<Unsent> {
        if let Some(why) = self.never_sent() {
            return Some(why);
        }
        if !self.no_clear {
            match outbox.last_sent(alert, self.entry) {
                Some(last) if last == self.status && !self.repeating => {
                    return Some(Unsent::SameAsLastSent);
                }
                None if self.status == Status::Clear => return Some(Unsent::NothingToClear),
                _ => {}
            }
        }
        self.silenced.then_some(Unsent::Silenced)
    }
}

impl Pass {
    /// The entries of the log that the pass decides, in this order; the repetitions of raised alerts are not in the log.
    pub fn entries(&self) -> impl Iterator<Item = u32> {
        let events = self.due.iter().filter(|due| due.event.order != 0);
        events.map(|due| due.event.entry)
    }

    /// Decides the notifications one after the other: each one depends on what was sent before it. `false` if the outbox did not
    /// go on: then the engine has to [keep](Engine::keep) the events, and the repetitions that are left are lost.
    pub fn notify(&self, outbox: &mut impl Outbox) -> bool {
        // as in C, events are not stopped once the first one is decided
        let mut are_events = false;
        for due in &self.due {
            let event = &due.event;
            if !are_events {
                if !outbox.goes_on() {
                    return false;
                }
                are_events = event.order != 0;
            }
            // Each message can take as long as its script.
            if let Some(reminder) = &due.reminder
                && !outbox.has(reminder)
            {
                continue;
            }
            if let Some(why) = event.why_not_sent(due.alert, outbox) {
                outbox.not_sent(event.entry, why);
                continue;
            }
            let raised_for = if event.repeating && event.status.is_raised() {
                event.duration
            } else {
                event.raised_for
            };
            outbox.send(&Message {
                entry: event.entry,
                expression: &due.expression,
                log: &due.log,
                raised_for: u32::try_from(raised_for).unwrap_or(u32::MAX),
                warnings: &self.others(due.alert, Status::Warning),
                criticals: &self.others(due.alert, Status::Critical),
            });
        }
        true
    }

    fn others(&self, than: u32, status: Status) -> Others {
        let mut others = Others::default();
        let mut is_full = false;
        for raised in &self.raised {
            if raised.status != status || raised.alert == than {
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
            others.list.extend_from_slice(&raised.name);
            others
                .list
                .extend_from_slice(format!("={}", raised.since).as_bytes());
            if others.list.len() >= ARGUMENT_SIZE {
                others.list.truncate(length);
                is_full = true;
            }
        }
        others
    }
}

fn event<'a, S>(
    alert: &'a Alert<S>,
    change: &Transition,
    waiting: &Waiting,
    repetition: bool,
) -> Event<'a, S> {
    Event {
        shown: &alert.shown,
        alert: alert.id,
        number: alert.next_event,
        rule: alert.rule(),
        source: &alert.shared.source,
        rule_number: alert.shared.number,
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

#[cfg(test)]
mod tests;
