// SPDX-License-Identifier: GPL-3.0-or-later
//! One host of the catalogue, with a clock that the test moves.

use crate::support::*;
use nd_contexts::*;
use std::sync::Arc;

use nd_base::Seconds;
use nd_text::pattern::{PrefixMode, SimplePattern};
use uuid::Uuid;

pub(crate) const T: Seconds = 1_700_000_000;

pub(crate) const HOST: Uuid = Uuid::from_u128(0xabc);

pub(crate) fn pattern(text: &str) -> Option<SimplePattern> {
    SimplePattern::from_config(text, PrefixMode::Exact, true)
}

pub(crate) struct Run {
    pub(crate) world: Arc<World>,
    pub(crate) all: Catalogue<TestChart>,
    pub(crate) host: Arc<Host<TestChart>>,
    pub(crate) now: Seconds,
    pub(crate) cloud: Cloud,
}

impl Run {
    pub(crate) fn new(world: &Arc<World>, now: Seconds) -> Self {
        Self::with(world, now, Settings::default())
    }
    pub(crate) fn with(world: &Arc<World>, now: Seconds, settings: Settings) -> Self {
        let all = catalogue(world, settings, now);
        let host = all.add_host(HOST, identity("box"), true);
        while all.work() {}
        Self {
            world: world.clone(),
            all,
            host,
            now,
            cloud: Cloud::Unclaimed,
        }
    }
    pub(crate) fn start(&self, id: &str, context: &str, dimensions: &[&str]) -> Collector {
        Collector::start(&self.host, id, context, dimensions, |_| {})
    }
    pub(crate) fn describe(&self, collector: &Collector, edit: impl FnOnce(&mut ChartDescription)) {
        collector.chart.edit(edit);
        self.host.open().chart_changed(&collector.chart);
    }
    pub(crate) fn seconds(&mut self, count: Seconds, collectors: &[&Collector]) {
        for _ in 0..count {
            self.now += 1;
            for collector in collectors {
                collector.collect(&self.world, self.now);
            }
            self.all.tick(self.now, self.cloud);
            while self.all.work() {}
        }
    }
    /// `title|units|family|type|priority|first|last|collected`, times relative to now.
    pub(crate) fn context(&self, id: &str) -> String {
        let Some(context) = self.host.context(id) else {
            return "none".into();
        };
        let s = context.summary();
        let span = s.span.unwrap();
        format!(
            "{}|{}|{}|{}|{}|{}|{}|{}",
            s.title,
            s.units,
            s.family,
            s.chart_type.name(),
            s.priority,
            span.first - self.now,
            span.last_at(self.now) - self.now,
            span.collected
        )
    }
    /// The metrics that have data: `instance/metric first last`, with a `*` when collected.
    pub(crate) fn metrics(&self, context: &str) -> Vec<String> {
        let open = self.host.open();
        let context = self.host.context(context).unwrap();
        let mut all = Vec::new();
        for instance in open.instances(&context) {
            for metric in instance.metrics() {
                let span = metric.span().unwrap();
                all.push(format!(
                    "{}/{} {} {}{}",
                    instance.id,
                    metric.id,
                    span.first - self.now,
                    span.last_at(self.now) - self.now,
                    if span.collected { "*" } else { "" }
                ));
            }
        }
        all
    }
    pub(crate) fn ids(&self) -> Vec<String> {
        let mut ids: Vec<_> = self.host.contexts().map(|c| c.id.to_string()).collect();
        ids.sort();
        ids
    }
}
