// SPDX-License-Identifier: GPL-3.0-or-later
//! The nodes and the charts of a scenario, and the steps about them.

use std::ffi::{CStr, CString};
use std::ptr::NonNull;

use netdata_agent::play::{self, Connection, Dimension, NewChart, NewDimension};
use netdata_agent::{ChartRef, RRDHOST, RRDSET};
use netdata_health_engine::Value;

use super::step::{Step, integer_of};
use crate::entry::{Pinned, clock, terminated};
use crate::interface as c;
use crate::life::Changes;
use crate::trace;

/// The Agent itself is one of them.
const MAX_NODES: usize = 4;

struct Node {
    /// Empty for the Agent itself, whose name is another one in each run.
    name: CString,
    /// `None` after it was freed.
    host: Option<NonNull<RRDHOST>>,
    /// Of a child that is connected.
    connection: Option<Connection>,
}

struct Chart {
    id: Vec<u8>,
    node: usize,
    chart: NonNull<RRDSET>,
    dimensions: Vec<Dimension>,
}

impl Chart {
    fn get(&self) -> ChartRef<'_> {
        // SAFETY: a chart that is freed leaves the list of the scenario.
        unsafe { ChartRef::from_ptr(self.chart.as_ptr()) }
    }
}

/// A host of the scenario.
fn lent(host: NonNull<RRDHOST>) -> netdata_agent::Host {
    // SAFETY: a host that is freed leaves the list of the scenario, and nobody keeps the result for longer than a step.
    unsafe { netdata_agent::Host::lent(host.as_ptr()) }
}

fn guid(node: usize) -> CString {
    terminated(format!("00000000-0000-4000-8000-{node:012}").as_bytes())
}

#[derive(Default)]
pub(super) struct Nodes {
    /// The first one is the Agent itself.
    nodes: Vec<Node>,
    /// By their numbers in the trace. `None` after one was freed.
    charts: Vec<Option<Chart>>,
    /// The chart that a step holds.
    held: Option<(NonNull<RRDHOST>, netdata_agent::Chart)>,
}

impl Nodes {
    /// The Agent itself.
    pub(super) fn add_own(&mut self, host: &netdata_agent::Host) {
        self.nodes.push(Node {
            name: CString::default(),
            host: NonNull::new(host.as_ptr()),
            connection: None,
        });
    }

    /// The Agent ends: the alerts go, and that is no event. An entry that something still holds would never leave memory.
    pub(super) fn free_alerts(&self) {
        for (_, host) in self.each() {
            // SAFETY: the host is there, and no thread of the scenario uses it any more. What the database refused goes too.
            unsafe {
                c::netdata_health_close(host.as_ptr());
                c::netdata_health_free(host.as_ptr());
            }
        }
    }

    /// With their numbers.
    pub(super) fn each(&self) -> impl Iterator<Item = (usize, netdata_agent::Host)> {
        let of = |(number, node): (usize, &Node)| Some((number, lent(node.host?)));
        self.nodes.iter().enumerate().filter_map(of)
    }

    /// The first one without a name.
    fn find(&self, step: &Step, name: Option<&[u8]>) -> usize {
        let is_this =
            |host: &netdata_agent::Host| name.is_none_or(|name| host.name().as_bytes() == name);
        let found = self.each().find(|(_, host)| is_this(host));
        found.map_or_else(|| step.fail("unknown node"), |(number, _)| number)
    }

    fn node_of(&self, step: &Step) -> usize {
        self.find(step, step.text("node").as_deref().map(CStr::to_bytes))
    }

    fn host(&self, node: usize) -> netdata_agent::Host {
        lent(self.nodes[node].host.expect("the node is there"))
    }

    pub(super) fn host_of(&self, step: &Step) -> netdata_agent::Host {
        self.host(self.node_of(step))
    }

    /// The node and the id of a chart. One of another node than the first is `node:chart`.
    fn place<'a>(&self, step: &Step, id: &'a [u8]) -> (usize, &'a [u8]) {
        match id.iter().position(|byte| *byte == b':') {
            Some(colon) => (self.find(step, Some(&id[..colon])), &id[colon + 1..]),
            None => (self.find(step, None), id),
        }
    }

    fn find_chart(&self, step: &Step, id: &[u8]) -> (usize, &Chart) {
        let (node, id) = self.place(step, id);
        let is_this = |chart: &&Chart| chart.node == node && chart.id == id;
        let mut charts = self.charts.iter().enumerate();
        let found = charts.find_map(|(number, chart)| {
            chart.as_ref().filter(is_this).map(|chart| (number, chart))
        });
        found.unwrap_or_else(|| step.fail("unknown chart"))
    }

    fn chart_of(&self, step: &Step) -> (usize, &Chart) {
        self.find_chart(step, step.text_or("chart", c"").to_bytes())
    }

    fn write_node(&self, node: usize) {
        // SAFETY: the trace hears of its end.
        unsafe { trace::node(node, self.host(node).as_ptr()) }
    }

    fn write_chart(&self, number: usize) {
        let chart = self.charts[number].as_ref().expect("the chart is there");
        // SAFETY: the trace hears of its end.
        unsafe { trace::chart(number, chart.node, chart.get(), &chart.dimensions) }
    }

    /// The labels of a node.
    pub(super) fn label(&self, step: &Step) {
        self.label_node(step, self.node_of(step));
    }

    fn label_node(&self, step: &Step, node: usize) {
        let host = self.host(node);
        host.set_labels(&step.labels().get());
        Pinned::of_host(&host).of.life.note(Changes::LABELS);
        self.write_node(node);
    }

    /// A virtual node.
    pub(super) fn add(&mut self, step: &Step) {
        let node = self.nodes.len();
        if node == MAX_NODES {
            step.fail("too many nodes");
        }
        let name = step.text_or("node", c"");
        let Some(host) = play::virtual_node(&name, &guid(node)) else {
            step.fail("the node cannot be made");
        };
        Pinned::of_host(&lent(host)).of.life.switch(true);
        self.nodes.push(Node {
            name,
            host: Some(host),
            connection: None,
        });
        self.label_node(step, node);
    }

    /// A child connects, for the first time or again.
    pub(super) fn connect(&mut self, step: &Step) {
        let name = step.text_or("node", c"");
        let known = self.nodes.iter().skip(1).position(|node| node.name == name);
        let node = known.map_or(self.nodes.len(), |place| place + 1);
        if node == MAX_NODES {
            step.fail("too many nodes");
        }
        let before = self.nodes.get_mut(node);
        let before = before.and_then(|node| node.connection.take());
        if before.is_some() != step.is("takes_over") {
            step.fail("the node is connected, and must not be, or the other way round");
        }
        let connected = play::connect(&name, &guid(node), before, step.is("refused"));
        let Some((host, connection)) = connected else {
            step.fail(
                "the node is connected although it had to be refused, or the other way round",
            );
        };
        if connection.is_none() {
            return;
        }

        let new = Node {
            name,
            host: Some(host),
            connection,
        };
        match self.nodes.get_mut(node) {
            Some(known) => *known = new,
            None => self.nodes.push(new),
        }
        self.label_node(step, node);
    }

    /// The connection ends: that of a child, or as it were that of the first node, which stays online.
    pub(super) fn disconnect(&mut self, step: &Step) {
        let name = step.text("node");
        if name.is_some() {
            let node = self.node_of(step);
            match self.nodes[node].connection.take() {
                Some(connection) => connection.end(),
                None => step.fail("the node is not connected"),
            }
        } else {
            // SAFETY: the Agent itself is never freed.
            unsafe {
                let agent = self.host(0).as_ptr();
                c::netdata_health_disconnected(agent, true);
                // the node stays, so it keeps its alerts
                c::netdata_health_switch_host(agent, true);
            }
        }

        trace::tell("disconnected", |record| {
            if let Some(name) = &name {
                record.text("node", name.to_bytes());
            }
            record.integer("now", clock());
        });
    }

    fn forget_chart(&mut self, number: usize) {
        self.charts[number] = None;
        trace::chart_gone(number);
    }

    /// Nodes and charts that others freed meanwhile, as METASYNC does it with those that are away for long.
    pub(super) fn forget_what_is_gone(&mut self) {
        for (number, node) in self.nodes.iter_mut().enumerate().skip(1) {
            if node.host.is_some() && play::find_host(&guid(number)) != node.host {
                node.host = None;
                trace::node_gone(number);
            }
        }

        for number in 0..self.charts.len() {
            let Some(chart) = &self.charts[number] else {
                continue;
            };
            let is_there = self.nodes[chart.node].host.is_some_and(|host| {
                let found = lent(host).chart(&chart.id);
                found.is_some_and(|found| found.get().as_ptr() == chart.chart.as_ptr())
            });
            if !is_there {
                self.forget_chart(number);
            }
        }
    }

    pub(super) fn remove(&mut self, step: &Step) {
        if !self.host_of(step).remove() {
            step.fail("the node is in use");
        }
        self.forget_what_is_gone();
    }

    pub(super) fn archive(&mut self, step: &Step) {
        self.host_of(step).archive();
        self.forget_what_is_gone();
    }

    pub(super) fn set_timezone(&self, step: &Step) {
        let (name, short) = (step.text_or("name", c"UTC"), step.text_or("short", c"UTC"));
        let offset = step.integer("offset", 0) as i32;
        self.host_of(step).set_timezone(&name, &short, offset);
    }

    /// A chart is new, or its collector says something else of it.
    pub(super) fn make_chart(&mut self, step: &Step) {
        let id = step.text_or("id", c"");
        let id = id.to_bytes();
        let Some(dot) = id.iter().position(|byte| *byte == b'.') else {
            step.fail("a chart needs an id with a dot");
        };
        let node = self.node_of(step);
        let [name, context, module] = ["name", "context", "module"].map(|key| step.text(key));
        let made = self.host(node).make_chart(&NewChart {
            kind: &terminated(&id[..dot]),
            id: &terminated(&id[dot + 1..]),
            name: name.as_deref(),
            family: &step.text_or("family", c"family"),
            context: context.as_deref(),
            units: &step.text_or("units", c"units"),
            module: module.as_deref(),
            every: step.integer("every", 1) as i32,
        });
        // SAFETY: the chart was just made, and leaves the list when it is freed.
        let chart = unsafe { ChartRef::from_ptr(made.as_ptr()) };
        chart.set_labels(&step.labels().get());

        let mut known = self.charts.iter();
        let known = known.position(|known| known.as_ref().is_some_and(|known| known.chart == made));
        let number = known.unwrap_or_else(|| {
            let dimensions = step.steps("dims");
            let dimensions = dimensions.iter().map(|of| {
                chart.make_dimension(&NewDimension {
                    id: &of.text_or("id", c""),
                    name: of.text("name").as_deref(),
                    multiplier: of.integer("mul", 1),
                    divisor: of.integer("div", 1),
                    algorithm: &of.text_or("algo", c"absolute"),
                })
            });
            self.charts.push(Some(Chart {
                id: chart.texts().id.as_bytes().into(),
                node,
                chart: made,
                dimensions: dimensions.collect(),
            }));
            self.charts.len() - 1
        });
        self.write_chart(number);
    }

    /// As a collector does it that does not ask for a new look at the alerts of the chart.
    pub(super) fn label_chart(&self, step: &Step) {
        let (number, chart) = self.chart_of(step);
        let (name, value) = (step.text_or("name", c""), step.text_or("value", c""));
        chart.get().add_label((&name, &value));
        self.write_chart(number);
    }

    pub(super) fn retire_chart(&self, step: &Step) {
        self.chart_of(step).1.get().retire();
    }

    /// As the service thread does it with a chart that is obsolete for long.
    pub(super) fn free_chart(&mut self, step: &Step) {
        let (number, chart) = self.chart_of(step);
        chart.get().delete();
        self.forget_chart(number);
        trace::tell("freed", |record| {
            record.integer("c", number as i64);
            record.integer("now", clock());
        });
    }

    /// Somebody uses a chart, as a query does: when it is deleted now, it stays in memory until `let_go`.
    pub(super) fn hold_chart(&mut self, step: &Step) {
        if self.held.is_some() {
            step.fail("a chart is held already");
        }
        let (_, chart) = self.chart_of(step);
        let host = self.nodes[chart.node].host;
        let found = host.and_then(|host| Some((host, lent(host).chart(&chart.id)?)));
        self.held = found;
    }

    pub(super) fn let_go(&mut self, step: &Step) {
        let Some((host, chart)) = self.held.take() else {
            step.fail("no chart is held");
        };
        drop(chart);
        lent(host).free_charts();
    }

    pub(super) fn set_variable(&self, step: &Step) {
        let (name, value) = (step.text_or("name", c""), step.real("value"));
        let chart = step.member("chart").map(|_| self.chart_of(step));
        let node = chart.map_or_else(|| self.node_of(step), |(_, chart)| chart.node);
        let host = self.host(node);
        host.set_variable(chart.map(|(_, chart)| chart.get()), &name, value);

        trace::tell("setvar", |record| {
            if let Some((number, _)) = chart {
                record.integer("c", number as i64);
            } else if node > 0 {
                record.text("node", host.name().as_bytes());
            }
            record.text("name", name.to_bytes());
            record.real("v", value);
        });
    }

    /// The charts of a step `run` that are due collect. `second` counts from its start.
    pub(super) fn collect(&self, step: &Step, second: i64, now: i64) {
        for (id, values) in step.members("set") {
            let (_, chart) = self.find_chart(step, id);
            let every = i64::from(chart.get().state().every);
            if now % every == 0 {
                collect(step, chart, values, second / every, now);
            }
        }
    }
}

fn collect(step: &Step, chart: &Chart, values: &Value, sample: i64, now: i64) {
    let mut collected = Vec::new();
    for (id, value) in values.members() {
        let value = match value {
            Value::List(samples) if samples.is_empty() => step.fail("no values for a dimension"),
            Value::List(samples) => &samples[sample as usize % samples.len()],
            value => value,
        };
        if *value != Value::Null {
            let mut dimensions = chart.dimensions.iter();
            let Some(dimension) = dimensions.find(|dimension| dimension.texts().0 == id) else {
                step.fail("unknown dimension");
            };
            collected.push((*dimension, integer_of(value)));
        }
    }
    if !collected.is_empty() {
        chart.get().collect(now, &collected);
    }
}
