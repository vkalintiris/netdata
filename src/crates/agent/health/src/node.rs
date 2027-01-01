// SPDX-License-Identifier: GPL-3.0-or-later
//! A host of the model as the engine sees it, and the place where its messages go.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use nd_base::Algorithm;
use nd_model::{Chart, ChartFlags, Collected, Labels};
use nd_query::{Evaluator, Lookup, Options, Priority, Role};
use nd_text::pattern::PatternMatch;
use nd_text::units::format_value_and_unit;
use netdata_health_engine::engine::{
    self, Alert, Answer, ChartId, Collection, Event, Flags, Made, Message, Node, Outbox, Reading,
    Reminder, Shared, Status, Unsent,
};
use netdata_health_engine::log::{self, Added, Entry, State, Texts, Who, flags};
use netdata_health_engine::pattern::Label;
use uuid::Uuid;

use crate::host::Pinned;
use crate::log::{Found, entries_of};
use crate::messages::Sent;
use crate::rules::{Config, MATCH_IDS, MATCH_NAMES};
use crate::shown::{self, Alerts, Picture, Recorded};
use crate::told;

fn labels_of(labels: &Labels) -> Vec<Label> {
    let copy =
        |label: &nd_model::Label| (label.name.as_bytes().into(), label.value.as_bytes().into());
    labels.iter().map(copy).collect()
}

pub(crate) fn in_words(value: f64, units: &[u8]) -> Vec<u8> {
    format_value_and_unit(value, units, None)
}

/// When an event of an alert happens.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EventKind {
    /// An alert is made or removed, on any thread: the row is saved later.
    Outside,
    /// The status changes in a pass: the row is saved after it.
    InPass,
    /// One more message for an alert that stays raised, in a pass. It is no entry of the log.
    Repetition,
}

/// A host during one call, or one turn of the health thread.
pub(crate) struct Agent<'a> {
    node: Pinned<'a>,
    /// For the queries of a pass, `None` outside one.
    evaluator: Option<&'a mut Evaluator>,
    /// The engine asks for the same chart many times.
    last_chart: RefCell<Option<(ChartId, Arc<Chart>)>>,
    /// What the next alert is made from.
    next: Option<(Arc<Config>, Found)>,
    /// The last event, until its alert is published, which comes next. That of an alert that goes is not shown.
    recorded: Option<Recorded>,
    /// The events of a pass, until they are saved.
    added: Vec<Added>,
    /// What the messages of a pass are about, by number.
    kept: HashMap<u32, Arc<Entry>>,
}

impl<'a> Agent<'a> {
    pub(crate) fn new(node: Pinned<'a>) -> Self {
        Self {
            node,
            evaluator: None,
            last_chart: RefCell::default(),
            next: None,
            recorded: None,
            added: Vec::new(),
            kept: HashMap::new(),
        }
    }

    pub(crate) fn in_pass(node: Pinned<'a>, evaluator: &'a mut Evaluator) -> Self {
        Self {
            evaluator: Some(evaluator),
            ..Self::new(node)
        }
    }

    pub(crate) fn set_next(&mut self, config: Arc<Config>, found: Found) {
        self.next = Some((config, found));
    }

    /// Keeps these entries for the messages of the pass.
    pub(crate) fn keep(&mut self, entries: &[u32]) {
        let found = self.node.of.log.with_numbers(entries).into_iter();
        self.kept
            .extend(found.map(|entry| (entry.event.number, entry)));
    }

    /// Saves the events of the pass.
    pub(crate) fn save(&mut self) {
        let node = self.node;
        let added = std::mem::take(&mut self.added);
        let entries: Vec<_> = added
            .iter()
            .flat_map(entries_of)
            .map(|entry| (&*node.of.log, Some(node), entry))
            .collect();
        node.health.save_together(&entries);
    }

    /// `None` only for a chart that has no alerts and is gone.
    fn chart_of(&self, id: ChartId) -> Option<Arc<Chart>> {
        let mut last = self.last_chart.borrow_mut();
        match &*last {
            Some((known, chart)) if *known == id => Some(chart.clone()),
            _ => {
                let chart = self.node.of.chart(id)?;
                *last = Some((id, chart.clone()));
                Some(chart)
            }
        }
    }

    /// The entry of an event, without its number.
    fn entry_of(&self, event: &Event<'_, Arc<Picture>>) -> (log::Event, State) {
        let chart = self.chart(event.chart);
        let texts = Texts {
            rule: event.source.clone(),
            chart_name: chart.name,
            context: chart.context,
            units: event.shown.units().into(),
            summary: event.summary.into(),
            info: event.info.into(),
        };
        let flag = |is_set: bool, flag: u32| if is_set { flag } else { 0 };
        let flags = flag(event.no_clear, flags::NO_CLEAR_NOTIFICATION)
            | flag(event.silenced, flags::SILENCED)
            | flag(event.repeating, flags::IS_REPEATING);
        let when = self.node.health.engine_time.time_of_day(event.time);
        let entry = log::Event {
            number: 0,
            alert: event.alert,
            event: event.number,
            transition: Uuid::new_v4().into_bytes(),
            global_id: self.node.health.clock_us(),
            name: event.rule.name.as_slice().into(),
            chart: event.shown.chart.id.clone(),
            hash: event.source.hash,
            when,
            old_status: event.old_status,
            status: event.status,
            old_value: event.old_value,
            value: event.value,
            duration: event.duration.max(0),
            raised_for: 0,
            delay: event.delay,
            due: when.saturating_add(event.delay.into()),
            last_repeat: if event.repetition { when } else { 0 },
            replaces: 0,
        };
        let state = State {
            flags,
            texts: Some(Arc::new(texts)),
            ..State::default()
        };
        (entry, state)
    }

    fn tell(&self, kind: EventKind, entry: &Entry) {
        if kind != EventKind::Repetition {
            self.node.of.alerts.note_event();
        }
        let (event, state) = (&entry.event, entry.now());
        #[cfg(test)]
        self.node.health.probe.tell(event, &state);
        // a child that connects again can change it meanwhile
        let node = self.node.name();
        told::of_entry(&node, event, &state);
        if kind == EventKind::InPass {
            let texts = state.texts.as_deref();
            let units = texts.map_or(&b""[..], |texts| &texts.units);
            tracing::debug!(
                "[{node}]: Alert event for [{}.{}], value [{}], status [{}].",
                String::from_utf8_lossy(&event.chart),
                String::from_utf8_lossy(&event.name),
                String::from_utf8_lossy(&in_words(event.value, units)),
                event.status.name(),
            );
        }
    }

    /// Whether the last sample of a chart is from the time before the clock was set back, and later than now. New ones can be later
    /// too: the clock of a child can be ahead of this one.
    fn is_ahead(&self, chart: &Arc<Chart>, sample: i64, samples: u64) -> bool {
        let health = self.node.health;
        let time = &health.engine_time;
        time.ahead() != 0
            && health
                .of_chart(chart)
                .has_only_old(time.steps_back(), samples)
            && sample > health.clock()
    }

    fn engine_time_of_sample(&self, sample: i64, is_ahead: bool) -> i64 {
        let health = self.node.health;
        if is_ahead {
            // nobody knows better: it was the last one before the step
            health.engine_clock()
        } else {
            health.engine_time.of_stored(sample)
        }
    }

    fn may_go_on(&self) -> bool {
        self.node.health.is_running() && self.node.may_go_on()
    }

    /// Not once the chart is removed.
    ///
    /// Nor when a child went offline while the number of the alert was looked up. Whoever noticed that ends its alerts, and does so
    /// after the host is not collected any more. This round may have taken the notes that say to look at the charts again when the
    /// child is back, so they are made once more: a child that sends the same charts again would get no alerts.
    fn gets_alerts(&self, chart: &Chart) -> bool {
        if chart.flags().contains(ChartFlags::REMOVED) {
            return false;
        }
        let gets = self.node.is_collected();
        if !gets {
            self.node.note_new(chart);
        }
        gets
    }

    fn log_change_of_silence(&self, name: &[u8], old: u32, new: u32) {
        let of = |flag: Flags| (old & flag.0 != 0, new & flag.0 != 0);
        let (disabled, silenced) = (of(Flags::DISABLED), of(Flags::SILENCED));
        if disabled.0 != disabled.1 || silenced.0 != silenced.1 {
            tracing::info!(
                "Alarm silencing changed for host '{}' alarm '{}': Disabled {}->{} Silenced {}->{}",
                self.node.name(),
                String::from_utf8_lossy(name),
                disabled.0,
                disabled.1,
                silenced.0,
                silenced.1
            );
        }
    }
}

/// C reads names that are not text as what they are; the model has none, so nothing has such a name.
fn text(name: &[u8]) -> Option<&str> {
    std::str::from_utf8(name).ok()
}

impl Node for Agent<'_> {
    type Shown = Arc<Picture>;

    fn clock(&mut self) -> i64 {
        self.node.health.engine_clock()
    }

    fn goes_on(&self) -> bool {
        self.may_go_on()
    }

    fn chart(&self, chart: ChartId) -> engine::Chart {
        let Some(chart) = self.chart_of(chart) else {
            return engine::Chart::default();
        };
        let info = chart.info();
        engine::Chart {
            id: chart.id.as_bytes().into(),
            name: info.name.as_bytes().into(),
            context: info.context.as_bytes().into(),
            family: info.family.as_bytes().into(),
        }
    }

    fn labels(&self, chart: ChartId) -> Vec<Label> {
        let chart = self.chart_of(chart);
        chart.map_or_else(Vec::new, |chart| labels_of(&chart.labels()))
    }

    fn host(&self) -> Vec<u8> {
        self.node.name().into_bytes()
    }

    fn host_labels(&self) -> Vec<Label> {
        labels_of(&self.node.host.labels())
    }

    fn common_labels(&self, a: ChartId, b: ChartId) -> usize {
        match (self.chart_of(a), self.chart_of(b)) {
            (Some(a), Some(b)) => a.labels().common_count(&b.labels()),
            _ => 0,
        }
    }

    fn collection(&self, chart: ChartId) -> Collection {
        let Some(chart) = self.chart_of(chart) else {
            return Collection {
                every: 1,
                last: 0,
                samples: 0,
                obsolete: true,
                labels_version: 0,
            };
        };
        let (last, samples) = {
            let collection = chart.lock_collection();
            (collection.last_collected, collection.counter_done)
        };
        let last = (last / 1_000_000) as i64;
        // The clock was set back, and the chart gets no samples until it is there again: its alerts stay as they are.
        let is_ahead = self.is_ahead(&chart, last, samples.into());
        Collection {
            every: i32::try_from(chart.update_every()).unwrap_or(i32::MAX),
            last: self.engine_time_of_sample(last, is_ahead),
            samples: if is_ahead { 0 } else { samples.into() },
            obsolete: chart.flags().contains(ChartFlags::OBSOLETE),
            // another number is enough
            labels_version: chart.labels().version() as u32,
        }
    }

    fn stored(&self, chart: ChartId) -> (i64, i64) {
        let time = &self.node.health.engine_time;
        // not what a query of the chart can cover, which ends with its last update
        let dimensions = self.chart_of(chart).map(|chart| chart.dimensions());
        let stored = dimensions.iter().flatten().filter_map(|of| of.retention());
        stored
            .map(|retention| (retention.first, retention.last))
            .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
            .map(|(first, last)| (time.of_stored(first), time.of_stored(last)))
            .unwrap_or_default()
    }

    fn dimension(&self, chart: ChartId, name: &[u8], reading: Reading) -> Option<f64> {
        let chart = self.chart_of(chart)?;
        let name = text(name)?;
        let dimensions = chart.dimensions();
        let found = dimensions
            .iter()
            .find(|dimension| *dimension.id == *name || *dimension.info().name == *name)?;
        let latest = &found.latest;
        Some(match reading {
            Reading::Stored => latest.stored(),
            Reading::Collected => match latest.collected() {
                Collected::Integer(value) => value as f64,
                Collected::Float(value) => value,
            },
            Reading::CollectedAt => {
                let sample = (latest.collected_time() / 1_000_000) as i64;
                let samples = chart.lock_collection().counter_done;
                let is_ahead = self.is_ahead(&chart, sample, samples.into());
                self.engine_time_of_sample(sample, is_ahead) as f64
            }
        })
    }

    fn chart_variable(&self, chart: ChartId, name: &[u8]) -> Option<f64> {
        self.chart_of(chart)?.variables.get(text(name)?)
    }

    fn node_variable(&self, name: &[u8]) -> Option<f64> {
        self.node.host.variables.get(text(name)?)
    }

    /// The chart with this id, if it is collected, and then those of the context with this name.
    fn charts_of(&self, name: &[u8], visit: &mut dyn FnMut(ChartId)) {
        let Some(name) = text(name) else {
            return;
        };
        let mut visit = |chart: Arc<Chart>| {
            let id = ChartId(self.node.health.of_chart(&chart).number);
            // it can be removed during the visit
            *self.last_chart.borrow_mut() = Some((id, chart));
            visit(id);
        };
        let chart = self.node.host.chart_by_id(name);
        if let Some(chart) = chart.filter(|chart| chart.is_discoverable()) {
            visit(chart);
        }
        for chart in self.node.of.charts_in(name) {
            visit(chart);
        }
    }

    fn query(&mut self, alert: &Arc<Picture>, chart: ChartId) -> Answer {
        const NOTHING: Answer = Answer {
            value: None,
            empty: true,
            after: 0,
            before: 0,
        };
        let health = self.node.health;
        let now = health.clock();
        let Some(chart) = self.chart_of(chart) else {
            return NOTHING;
        };
        let Some(evaluator) = self.evaluator.as_mut() else {
            return NOTHING;
        };
        let config = &alert.config;
        let rule = &config.rule.definition.rule;
        let is_percentage = config.options.contains(Options::PERCENTAGE);
        let dimensions = chart.dimensions();
        let selected: Vec<nd_query::Dimension<'_>> = dimensions
            .iter()
            .filter_map(|dimension| {
                let info = dimension.info();
                let is_wanted = match &config.dimensions {
                    Some(names) => is_named(names, &dimension.id, &info.name, config.options),
                    None => !info.hidden,
                };
                let role = match (is_wanted, &config.dimensions) {
                    (true, Some(_)) => Role::Named,
                    (true, None) => Role::Selected,
                    // the rest of the percentage
                    (false, _) if is_percentage => Role::Hidden,
                    (false, _) => return None,
                };
                Some(nd_query::Dimension {
                    metric: dimension.metrics.first()?,
                    stored_as_rate: info.algorithm == Algorithm::Incremental,
                    role,
                })
            })
            .collect();
        let lookup = Lookup {
            after: rule.after.into(),
            before: rule.before.into(),
            now,
            grouping: config.grouping,
            grouping_options: &config.condition,
            options: config.options,
            priority: Priority::Synchronous,
        };
        match evaluator.lookup(&lookup, chart.update_every(), &selected) {
            Ok(answer) => Answer {
                value: Some(answer.value),
                empty: answer.empty,
                after: health.engine_time.of_stored(answer.after),
                before: health.engine_time.of_stored(answer.before),
            },
            Err(_) => NOTHING,
        }
    }

    fn make(&mut self, id: ChartId, rule: &Shared) -> Option<Made<Arc<Picture>>> {
        let (config, found) = self.next.take()?;
        let chart = self.chart_of(id)?;
        let node = self.node;
        let who = who(rule, chart.id.as_bytes());
        let (numbers, is_new) = node.of.log.identify(node.health, &who, found);
        if !self.gets_alerts(&chart) {
            return None;
        }
        // Nobody else can have it: alerts of a host are made under the lock of its engine.
        if is_new {
            node.of.log.take_number();
        }
        let has_no_units = config.rule.definition.units.is_empty();
        let own_units = has_no_units.then(|| chart.info().units.as_bytes().into());
        let shown = node.health.of_chart(&chart);
        let place = node.of.alerts.next_place();
        Some(Made {
            shown: Arc::new(Picture::new(numbers.alert, place, config, shown, own_units)),
            alert: numbers.alert,
            next_event: numbers.next_event,
        })
    }

    fn texts(
        &mut self,
        alert: &Arc<Picture>,
        summary: Option<&Arc<[u8]>>,
        info: Option<&Arc<[u8]>>,
    ) {
        alert.set_texts(summary, info);
    }

    fn appear(&mut self, alert: &Alert<Arc<Picture>>) {
        let event = self.recorded.take();
        let alerts = &self.node.of.alerts;
        alerts.add(
            &alert.shown,
            shown::State::of(alert, &self.node.health.engine_time),
            event,
        );
    }

    fn publish(&mut self, alert: &Alert<Arc<Picture>>) {
        let event = self.recorded.take();
        let state = shown::State::of(alert, &self.node.health.engine_time);
        let before = Alerts::change(&alert.shown, state, event);
        if before.flags != state.flags {
            self.log_change_of_silence(&alert.rule().name, before.flags, state.flags);
        }
    }

    fn unmake(&mut self, alert: &Arc<Picture>) {
        self.node.of.alerts.remove(alert);
    }

    fn record(&mut self, event: &Event<'_, Arc<Picture>>) -> u32 {
        let (health, log) = (self.node.health, &self.node.of.log);
        let is_in_pass = self.evaluator.is_some();
        // the next start ends these alerts
        if !is_in_pass && event.status == Status::Removed && !health.is_running() {
            return 0;
        }
        let (entry, state) = self.entry_of(event);
        if event.repetition {
            let entry = log.repeat(entry, state);
            self.tell(EventKind::Repetition, &entry);
            let number = entry.event.number;
            self.kept.insert(number, entry);
            return number;
        }
        self.recorded = Some(Recorded {
            global_id: entry.global_id,
            transition: entry.transition,
        });
        let added = log.add(entry, state);
        let number = added.entry.event.number;
        if is_in_pass {
            self.tell(EventKind::InPass, &added.entry);
            self.added.push(added);
        } else {
            self.tell(EventKind::Outside, &added.entry);
            log.save_later(health, added);
        }
        number
    }
}

/// Without one of the two options both the id and the name count.
fn is_named(names: &nd_text::SimplePattern, id: &str, name: &str, options: Options) -> bool {
    let (by_id, by_name) = (options.contains(MATCH_IDS), options.contains(MATCH_NAMES));
    let is_any = by_id == by_name;
    let mut result = PatternMatch::NotMatched;
    if by_id || is_any {
        result = names.check(id);
    }
    if result == PatternMatch::NotMatched && (by_name || is_any) {
        result = names.check(name);
    }
    result == PatternMatch::Positive
}

pub(crate) fn who<'a>(rule: &'a Shared, chart: &'a [u8]) -> Who<'a> {
    Who {
        name: &rule.source.definition.rule.name,
        chart,
        hash: rule.source.hash,
    }
}

/// Where the messages of a pass go.
pub(crate) struct Letters<'a> {
    agent: &'a Agent<'a>,
    /// The CLEAR of which it is not known whether people were told of what it ends.
    unsure: Option<u32>,
    /// Entries of which nobody is told. After a reload all alerts have one, so they are saved together.
    decided: Vec<Arc<Entry>>,
}

impl<'a> Letters<'a> {
    pub(crate) fn new(agent: &'a Agent<'a>) -> Self {
        Self {
            agent,
            unsure: None,
            decided: Vec::new(),
        }
    }

    /// Saves what was decided without a message. No message goes while such a decision is not in the database.
    pub(crate) fn save_decided(&mut self) {
        let node = self.agent.node;
        let decided = std::mem::take(&mut self.decided);
        let entries: Vec<_> = decided
            .iter()
            .map(|entry| (&*node.of.log, Some(node), entry))
            .collect();
        node.health.save_together(&entries);
    }
}

impl Letters<'_> {
    fn log(&self, entry: &Entry, what: &str, end: &str) {
        let event = &entry.event;
        tracing::debug!(
            "[{}]: {what} notification for alarm '{}.{}' status {}{end}",
            self.agent.node.name(),
            String::from_utf8_lossy(&event.chart),
            String::from_utf8_lossy(&event.name),
            event.status.name(),
        );
    }

    fn save(&self, entry: &Arc<Entry>) {
        let node = self.agent.node;
        node.of.log.save(node.health, Some(node), entry);
    }
}

/// An entry that is not kept is gone from the log since its event: then there is nothing to say about it.
impl Outbox for Letters<'_> {
    fn goes_on(&self) -> bool {
        self.agent.may_go_on()
    }

    fn has(&self, reminder: &Reminder) -> bool {
        self.agent.node.has(reminder)
    }

    fn last_sent(&mut self, _alert: u32, entry: u32) -> Option<Status> {
        let node = self.agent.node;
        let (health, log) = (node.health, &node.of.log);
        let entry = self.agent.kept.get(&entry)?;
        let is_clear = entry.event.status == Status::Clear;
        let last = match health.last_waiting(log, entry.event.alert) {
            Some(last) => Ok(Some(last)),
            None => log.last_sent(health, entry),
        };
        match last {
            // The engine tells an alert with a `repeat` whatever was told before. Nobody has to hear twice that it is over.
            Ok(Some(Status::Clear)) if is_clear => None,
            Ok(last) => last,
            // it is asked again before the script starts
            Err(_) if is_clear => {
                self.unsure = Some(entry.event.number);
                Some(Status::Removed)
            }
            // better twice than never
            Err(_) => None,
        }
    }

    fn not_sent(&mut self, entry: u32, why: Unsent) {
        let Some(entry) = self.agent.kept.get(&entry) else {
            return;
        };
        let reason = match why {
            Unsent::InternalStatus => "internal status",
            Unsent::NoClearNotification => "no-clear-notification",
            Unsent::SameAsLastSent => "same as the last one sent",
            Unsent::NothingToClear => "clear, and nothing raised was sent before",
            Unsent::Silenced => "silenced",
        };
        entry.set(flags::PROCESSED);
        self.log(entry, "Health not sending", &format!(" ({reason})"));
        self.decided.push(entry.clone());
    }

    fn send(&mut self, message: &Message<'_>) {
        self.save_decided();
        let Some(entry) = self.agent.kept.get(&message.entry) else {
            return;
        };
        // the entry drops its texts as soon as it is saved and decided
        let state = entry.now();
        let settings = &self.agent.node.health.settings;
        let uses_default = |texts: &Texts| texts.rule.definition.exec == settings.script;
        if !settings.is_script_supported && state.texts.as_deref().is_some_and(uses_default) {
            entry.set(flags::PROCESSED);
            self.log(
                entry,
                "Health not sending",
                " (its script is not supported)",
            );
            self.decided.push(entry.clone());
            return;
        }
        self.log(entry, "Sending", ".");
        if entry.event.last_repeat != 0 {
            // The rows of the others are saved by now. No message goes before its row.
            self.save(entry);
        }
        let node = self.agent.node;
        let is_unsure = self.unsure == Some(message.entry);
        let sent = node
            .health
            .send_letter(node, entry, &state, message, is_unsure);
        if sent != Sent::Yes {
            entry.set(flags::PROCESSED);
        }
    }
}
