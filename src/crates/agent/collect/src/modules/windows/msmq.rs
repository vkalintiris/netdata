// SPDX-License-Identifier: GPL-3.0-or-later
//! The queues of Message Queuing. There can be very many: those that the options choose have charts of their own, and the
//! others are added up.

use nd_collect_framework::perf::{Object, Query, Reader, Row};
use nd_text::{
    SimplePattern,
    pattern::{PrefixMode, Separators},
};

use super::{Collector, Env, ModuleDef, names, windows_module};
use crate::{ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Section, Table, Value, dim};

pub(super) const MODULE: ModuleDef = windows_module::<Msmq>("PerflibMSMQ");

const DEFAULT_MAX: i64 = 100;

static QUEUES: Object = Object {
    name: "MSMQ Queue",
    counters: &[
        "Messages in Queue",
        "Bytes in Queue",
        "Messages in Journal Queue",
        "Bytes in Journal Queue",
    ],
};

/// The sums over the queues without charts of their own, in the order of the counters.
struct Others([Option<u64>; 4]);

impl Others {
    fn get(&self, at: usize) -> Value {
        Value::or_gap(self.0.get(at).copied().flatten())
    }
}

static CHARTS: [ChartDef<Row>; 4] = [
    ChartDef {
        type_id: "msmq_queue_messages",
        id: "msmq_queue_{}_messages",
        context: "msmq.queue_messages",
        family: "queues",
        title: "MSMQ messages in queue",
        units: "messages",
        priority: 21281,
        dims: &[dim("queued").absolute(|q: &Row| q.raw("Messages in Queue"))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "msmq_queue_bytes",
        id: "msmq_queue_{}_bytes",
        context: "msmq.queue_bytes",
        family: "queues",
        title: "MSMQ bytes in queue",
        units: "bytes",
        priority: 21282,
        dims: &[dim("queued").absolute(|q: &Row| q.raw("Bytes in Queue"))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "msmq_queue_journal_messages",
        id: "msmq_queue_{}_journal_messages",
        context: "msmq.queue_journal_messages",
        family: "journal",
        title: "MSMQ messages in journal queue",
        units: "messages",
        priority: 21283,
        dims: &[dim("queued").absolute(|q: &Row| q.raw("Messages in Journal Queue"))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "msmq_queue_journal_bytes",
        id: "msmq_queue_{}_journal_bytes",
        context: "msmq.queue_journal_bytes",
        family: "journal",
        title: "MSMQ bytes in journal queue",
        units: "bytes",
        priority: 21284,
        dims: &[dim("queued").absolute(|q: &Row| q.raw("Bytes in Journal Queue"))],
        ..ChartDef::LINE
    },
];

static OTHER_CHARTS: [ChartDef<Others>; 4] = [
    ChartDef {
        type_id: "msmq_queue_messages",
        id: "msmq_queue_aggregate_messages_total",
        context: "msmq.queue_messages",
        family: "queues",
        title: "MSMQ messages in other queues",
        units: "messages",
        priority: 21281,
        dims: &[dim("queued").absolute(|o: &Others| o.get(0))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "msmq_queue_bytes",
        id: "msmq_queue_aggregate_bytes_total",
        context: "msmq.queue_bytes",
        family: "queues",
        title: "MSMQ bytes in other queues",
        units: "bytes",
        priority: 21282,
        dims: &[dim("queued").absolute(|o: &Others| o.get(1))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "msmq_queue_journal_messages",
        id: "msmq_queue_aggregate_journal_messages_total",
        context: "msmq.queue_journal_messages",
        family: "journal",
        title: "MSMQ messages in other journal queues",
        units: "messages",
        priority: 21283,
        dims: &[dim("queued").absolute(|o: &Others| o.get(2))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "msmq_queue_journal_bytes",
        id: "msmq_queue_aggregate_journal_bytes_total",
        context: "msmq.queue_journal_bytes",
        family: "journal",
        title: "MSMQ bytes in other journal queues",
        units: "bytes",
        priority: 21284,
        dims: &[dim("queued").absolute(|o: &Others| o.get(3))],
        ..ChartDef::LINE
    },
];

fn pattern(options: &Section, name: &str, default: &str) -> SimplePattern {
    let patterns = names::patterns(&options.text(name, default));
    SimplePattern::new(patterns, Separators::Set(",|"), PrefixMode::Exact, false)
}

struct Msmq {
    query: Query,
    reader: Reader,
    individually: SimplePattern,
    ignored: SimplePattern,
    max: usize,
    table: Table<Row>,
    queues: Devices<String, Charts<Row>>,
    others: Charts<Others>,
}

impl Collector for Msmq {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        let options = env.options();
        let individually = pattern(&options, "queues to chart individually", "*");
        let ignored = pattern(&options, "queues to ignore", "");
        let max = options.number("max individually charted queues", DEFAULT_MAX);
        let others = Instance::default().label("queue", "Other (aggregated)");
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&[&QUEUES]),
            reader: Reader::new(&QUEUES),
            individually,
            ignored,
            max: usize::try_from(max).unwrap_or(DEFAULT_MAX as usize),
            table: env.table(&CHARTS),
            queues: Devices::default(),
            others: env.table(&OTHER_CHARTS).charts(others),
        }))
    }
}

impl Module for Msmq {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            query,
            reader,
            individually,
            ignored,
            max,
            table,
            queues,
            others,
        } = self;
        let snapshot = query.read(cx.tick.uptime)?;
        // without the object, as when the service is stopped, there is no queue
        let rows = reader.read(&snapshot)?.unwrap_or_default();
        let mut chosen: Vec<&Row> = rows
            .iter()
            .filter(|row| !row.name().eq_ignore_ascii_case("_Total") && row.nth() == 0)
            .filter(|row| !ignored.matches(row.name()))
            .collect();
        // which ones are charted must not depend on the order of Windows
        chosen.sort_by_cached_key(|row| (row.name().to_ascii_lowercase(), row.name().to_owned()));

        let mut individual = 0;
        let mut aggregated = 0;
        let mut sums = [Some(0_u64); 4];
        queues.scan(|queues| {
            for row in chosen {
                let name = row.name();
                let new = || {
                    let instance = Instance::new(names::with_hash(name)).sanitized();
                    table.charts(instance.label("queue", name))
                };
                let charts = queues.visit(name, new);
                if individual < *max && individually.matches(name) {
                    individual += 1;
                    charts.update(cx, row);
                } else {
                    charts.obsolete();
                    aggregated += 1;
                    for (sum, counter) in sums.iter_mut().zip(QUEUES.counters) {
                        let value = row.sample(counter).map(|sample| sample.value);
                        *sum = sum.zip(value).map(|(sum, value)| sum.wrapping_add(value));
                    }
                }
            }
            Ok::<(), Failure>(())
        })?;
        if aggregated > 0 {
            others.update(cx, &Others(sums));
        } else {
            others.obsolete();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::perf::FakeObject;

    use super::*;
    use crate::modules::windows::Rig;

    fn queues(names: &[&str]) -> FakeObject {
        let object = FakeObject::new("MSMQ Queue").counters(QUEUES.counters);
        names.iter().fold(object, |object, name| {
            object.instance(name, &[1, 20, 3, 40])
        })
    }

    const OTHERS: &str = "msmq_queue_messages.msmq_queue_aggregate_messages_total";

    #[test]
    fn each_queue_has_four_charts() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let machine = rig.setup.shared.machine.clone();
        machine.set([queues(&[r"host\private$\orders", "_Total"])]);
        rig.collect().unwrap();

        let live = rig.recorder.live();
        assert_eq!(live.len(), 4, "{live:?}");
        let id = format!("{}_messages", names::with_hash(r"host\private$\orders"));
        let id = nd_text::sanitize::fix_chart_name(format!("msmq_queue_{id}"));
        let id = format!("msmq_queue_messages.{}", String::from_utf8_lossy(&id));
        let chart = rig.recorder.chart(&id);
        let chart = chart.unwrap_or_else(|| panic!("{id}: {live:?}"));
        assert_eq!(chart.value("queued"), Some(1));
        let value = |suffix| {
            let id = live.iter().find(|id| id.ends_with(suffix)).unwrap();
            rig.recorder.chart(id).unwrap().value("queued")
        };
        assert_eq!(value("_bytes"), Some(20));
        assert_eq!(value("_journal_messages"), Some(3));
        assert_eq!(value("_journal_bytes"), Some(40));

        // the object is gone, as when the service stops
        machine.set([]);
        rig.after(1).unwrap();
        assert!(rig.recorder.live().is_empty());
    }

    #[test]
    fn queues_beyond_the_limit_are_added_up() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let machine = rig.setup.shared.machine.clone();
        let many: Vec<String> = (0..105).map(|at| format!("q{at:03}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        machine.set([queues(&many)]);
        rig.collect().unwrap();
        assert_eq!(rig.recorder.live().len(), 100 * 4 + 4);
        assert_eq!(rig.recorder.chart(OTHERS).unwrap().value("queued"), Some(5));

        machine.set([queues(&many[..100])]);
        rig.after(1).unwrap();
        assert_eq!(rig.recorder.live().len(), 100 * 4);
    }

    #[test]
    fn the_options_choose_the_queues() {
        let section = "plugin:windows:PerflibMSMQ";
        let options = [
            (section, "queues to ignore", r"host\private$\tmp*"),
            (section, "queues to chart individually", "*orders|*billing"),
            (section, "max individually charted queues", "1"),
        ];
        let mut rig = Rig::start(&MODULE, Path::new(""), options).unwrap();
        let machine = rig.setup.shared.machine.clone();
        machine.set([queues(&[
            r"host\private$\orders",
            r"host\private$\TMP1",
            r"host\private$\other",
            r"host\private$\billing",
        ])]);
        rig.collect().unwrap();

        let live = rig.recorder.live();
        assert_eq!(live.len(), 8, "{live:?}");
        // the first of the names that are chosen
        let billing = live.iter().filter(|id| id.contains("billing"));
        assert_eq!(billing.count(), 4);
        assert_eq!(rig.recorder.chart(OTHERS).unwrap().value("queued"), Some(2));
    }
}
