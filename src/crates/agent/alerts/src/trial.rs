// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/trial.rs at 5e09cda807.
//! What a change of the settings would have done in the last days, told to the person who makes it.
use crate::prometheus::time;
use netdata_alert_rules::{
    engine::{Data, Engine, Message, Reason},
    file::Rule,
    query::{Labels, Query, Row},
    settings::Level,
};
use std::{cell::RefCell, collections::HashMap};

const LONGEST_MS: i64 = 7 * 24 * 60 * 60_000;
/// How many alerts are told one by one.
const MOST: usize = 10;
/// How many queries show how long one takes.
const PROBES: i64 = 5;

/// The rules of an alert, as they are now and with the change.
pub(crate) struct Trial {
    /// None for a new alert.
    pub(crate) now: Option<Engine>,
    pub(crate) changed: Engine,
    /// That of the rule, to find out how long one takes.
    pub(crate) query: Query,
    pub(crate) every_ms: i64,
    pub(crate) unit: String,
}

/// Both engines ask for the same.
struct Shared<'a, D> {
    data: &'a D,
    answers: RefCell<HashMap<String, Result<Vec<Row>, String>>>,
}

impl<D: Data> Data for Shared<'_, D> {
    fn rows(&self, query: &Query, time_ms: i64) -> Result<Vec<Row>, String> {
        if let Some(rows) = self.answers.borrow().get(&*query.text) {
            return rows.clone();
        }
        let rows = self.data.rows(query, time_ms);
        let mut answers = self.answers.borrow_mut();
        answers.insert(query.text.to_string(), rows.clone());
        rows
    }

    /// Nobody knows for a time that is over. The alert then ends as `no_data` says.
    fn removed(&self, _: &Rule, _: &Labels, _: i64) -> bool {
        false
    }
}

/// One time that an alert was raised.
struct Raised {
    alert: u32,
    from_ms: i64,
    to_ms: Option<i64>,
    /// The worst, and the value that raised it, if it was not missing data.
    level: Level,
    value: Option<f64>,
    labels: Labels,
}

fn note(raised: &mut Vec<Raised>, messages: Vec<Message>) {
    for message in messages {
        let value = message.value.filter(|_| message.reason != Reason::NoData);
        let open = raised
            .iter_mut()
            .rev()
            .find(|one| one.alert == message.alert && one.to_ms.is_none());
        match (open, message.to) {
            (Some(one), Level::Clear) => one.to_ms = Some(message.time_ms),
            (Some(one), level) if level > one.level => (one.level, one.value) = (level, value),
            (Some(_), _) => {}
            (None, Level::Clear) => {}
            (None, level) => raised.push(Raised {
                alert: message.alert,
                from_ms: message.time_ms,
                to_ms: None,
                level,
                labels: message.labels,
                value,
            }),
        }
    }
}

/// To the minute.
fn minute(ms: i64) -> String {
    time(ms)[..16].replace('T', " ")
}

fn times(count: usize) -> String {
    match count {
        0 => "never raised".into(),
        1 => "raised 1 time".into(),
        count => format!("raised {count} times"),
    }
}

impl Trial {
    /// `spent` is the part of the allowed time that is over.
    pub(crate) fn run(mut self, data: &impl Data, now_ms: i64, spent: impl Fn() -> f64) -> String {
        let every_ms = self.every_ms;
        // A rule that runs less often than this looks back is only tried now.
        let last_ms = match every_ms > LONGEST_MS {
            true => now_ms,
            false => now_ms.div_euclid(every_ms) * every_ms,
        };
        let mut told = (Vec::new(), Vec::new());
        let mut go = |time_ms: i64| {
            let shared = Shared {
                data,
                answers: RefCell::default(),
            };
            note(&mut told.0, self.changed.run(time_ms, &shared));
            if let Some(now) = &mut self.now {
                note(&mut told.1, now.run(time_ms, &shared));
            }
        };
        let first_ms = last_ms - LONGEST_MS;
        for part in (0..PROBES).take_while(|_| spent() < 1.0) {
            // An error comes again in the last run, which tells it.
            _ = data.rows(&self.query, first_ms + LONGEST_MS / PROBES * part);
        }
        // Other queries of the rule can need as long again.
        let part = 2.0 * spent().max(1e-9) / PROBES as f64;
        let possible = ((1.0 - spent()).max(0.0) / part) as i64;
        let begin_ms = last_ms - possible.min(LONGEST_MS / every_ms) * every_ms;
        let mut end_ms = begin_ms;
        go(end_ms);
        while end_ms < last_ms && spent() < 1.0 {
            end_ms += every_ms;
            go(end_ms);
        }
        let (changed, now) = told;
        self.tell(&changed, &now, [begin_ms, end_ms, last_ms])
    }

    fn tell(
        &self,
        changed: &[Raised],
        now: &[Raised],
        [begin_ms, end_ms, last_ms]: [i64; 3],
    ) -> String {
        let (mut all, mut raised, mut problem) = (0, 0, None);
        for (_, alerts, error) in self.changed.alerts() {
            all += alerts.len();
            raised += alerts
                .values()
                .filter(|alert| alert.told > Level::Clear)
                .count();
            problem = problem.or(error);
        }
        let mut text = String::new();
        if let Some(problem) = problem {
            text += &format!("The last run failed: {problem}\n");
        }
        if end_ms == last_ms {
            text += &format!("Now: {all} alerts, {raised} raised.\n");
        }
        text += &format!(
            "From {} to {} UTC, with this change: {}",
            minute(begin_ms),
            minute(end_ms),
            times(changed.len())
        );
        if self.now.is_some() {
            text += &format!(". Without it: {}", times(now.len()));
        }
        text += ".\n";
        if end_ms < last_ms {
            text += "The queries are too slow, so the test ended early.\n";
        }
        for one in changed.iter().rev().take(MOST) {
            let end = match one.to_ms {
                Some(end_ms) => minute(end_ms),
                None if end_ms == last_ms => "now".into(),
                None => format!("after {}", minute(end_ms)),
            };
            let hidden = |name: &str| matches!(name, "alertname" | "netdata_host_id");
            let labels = one.labels.iter().filter(|(name, _)| !hidden(name));
            let labels: Vec<_> = labels
                .map(|(name, value)| format!("{name}=\"{value}\""))
                .collect();
            let value = one.value.map(|value| format!("{value} {}", self.unit));
            let level = one.level.name();
            let value = value.unwrap_or_else(|| "no data".into());
            text += &format!(
                "  {} to {end}  {level}  {}  {}\n",
                minute(one.from_ms),
                labels.join(", "),
                value.trim_end()
            );
        }
        if changed.len() > MOST {
            text += &format!("  and {} earlier\n", changed.len() - MOST);
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netdata_alert_rules::{engine::Saved, file};
    use std::cell::Cell;

    const HOUR_MS: i64 = 60 * 60_000;
    const NOW_MS: i64 = 1_800_000_000_000;

    /// 95 for an hour, a day ago and now, else 50.
    struct Disk;

    impl Data for Disk {
        fn rows(&self, _: &Query, time_ms: i64) -> Result<Vec<Row>, String> {
            let ago = NOW_MS - time_ms;
            let is_full = ago < HOUR_MS || (24 * HOUR_MS..25 * HOUR_MS).contains(&ago);
            Ok(vec![Row {
                labels: vec![("mount_point".into(), "/".into())],
                value: if is_full { 95.0 } else { 50.0 },
            }])
        }

        fn removed(&self, _: &Rule, _: &Labels, _: i64) -> bool {
            true
        }
    }

    fn trial(limit: i32) -> Trial {
        let engine = |limit: i32| {
            let rule = format!("{{alert: disk, expr: used, warning: {{above: {limit}}}}}");
            let text = format!("groups: [{{name: g, rules: [{rule}]}}]");
            let file = file::parse(&text, Default::default()).expect("a correct file");
            Engine::new(
                vec![("f".into(), file)],
                Vec::new(),
                60_000,
                Saved::default(),
            )
        };
        Trial {
            now: Some(engine(90)),
            changed: engine(limit),
            query: Query::new("used", Default::default()).expect("a query"),
            every_ms: 60_000,
            unit: "%".into(),
        }
    }

    #[test]
    fn tells_when_it_would_have_been_raised() {
        assert_eq!(
            trial(80).run(&Disk, NOW_MS, || 0.0),
            "Now: 1 alerts, 1 raised.\n\
             From 2027-01-08 08:00 to 2027-01-15 08:00 UTC, with this change: raised 2 times. Without it: raised 2 times.\n  \
             2027-01-15 07:01 to now  warning  mount_point=\"/\"  95 %\n  \
             2027-01-14 07:01 to 2027-01-14 08:01  warning  mount_point=\"/\"  95 %\n"
        );
        let text = trial(97).run(&Disk, NOW_MS, || 0.0);
        assert!(
            text.contains("change: never raised. Without it: raised 2 times."),
            "{text}"
        );
        let text = trial(10).run(&Disk, NOW_MS, || 0.0);
        assert!(text.contains("change: raised 1 time."), "{text}");
    }

    #[test]
    fn the_value_is_that_of_the_level() {
        let message = |time_ms, value, to, reason| Message {
            alert: 1,
            time_ms,
            labels: Vec::new(),
            annotations: Vec::new(),
            unit: String::new(),
            value: Some(value),
            from: Level::Clear,
            to,
            raised_ms: None,
            reason,
            notify: None,
            is_sent: true,
        };
        for (reason, value) in [(Reason::Value, Some(97.0)), (Reason::NoData, None)] {
            let mut raised = Vec::new();
            note(
                &mut raised,
                vec![
                    message(1, 85.0, Level::Warning, Reason::Value),
                    message(2, 97.0, Level::Critical, reason),
                    message(3, 86.0, Level::Warning, Reason::Value),
                ],
            );
            assert_eq!((raised[0].level, raised[0].value), (Level::Critical, value));
        }
    }

    #[test]
    fn the_times_are_those_of_the_rule() {
        for (every_ms, begin) in [
            (11 * 60_000, "2027-01-08 07:56"),
            (7 * 24 * HOUR_MS, "2027-01-07 00:00"),
            (30 * 24 * HOUR_MS, "2027-01-15 08:00"),
            (i64::MAX / 2, "2027-01-15 08:00"),
        ] {
            let mut trial = trial(80);
            trial.every_ms = every_ms;
            let text = trial.run(&Disk, NOW_MS, || 0.0);
            assert!(text.contains(&format!("From {begin}")), "{text}");
        }
    }

    #[test]
    fn a_slow_query_has_a_shorter_time() {
        let spent = Cell::new(0.0);
        // Five queries, then two hours of runs with twice of what a query needs.
        let slow = || {
            let now = spent.get();
            spent.set(now + 0.002);
            now
        };
        spent.set(0.04);
        let text = trial(80).run(&Disk, NOW_MS, slow);
        assert!(text.contains("From 2027-01-15 07:"), "{text}");
        assert!(!text.contains("too slow"), "{text}");
        spent.set(0.9);
        let text = trial(80).run(&Disk, NOW_MS, || 1.0);
        assert!(
            text.contains("From 2027-01-15 08:00 to 2027-01-15 08:00"),
            "{text}"
        );
    }
}
