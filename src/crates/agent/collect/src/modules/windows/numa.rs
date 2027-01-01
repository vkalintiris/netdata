// SPDX-License-Identifier: GPL-3.0-or-later
//! The free memory of each node.

use nd_collect_framework::perf::{Object, Query, Reader, Row};

use super::{Collector, Env, ModuleDef, windows_module};
use crate::{ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Table, dim};

pub(super) const MODULE: ModuleDef = windows_module::<Nodes>("PerflibNUMA");

static OBJECT: Object = Object {
    name: "NUMA Node Memory",
    counters: &["Free & Zero Page List MBytes", "Standby List MBytes"],
};

const MIB: i32 = 1024 * 1024;

static CHARTS: [ChartDef<Row>; 1] = [ChartDef {
    type_id: "numa_node_mem_usage",
    id: "numa_node_{}_mem_usage",
    context: "mem.numa_node_mem_usage",
    family: "numa",
    title: "NUMA Node Memory Usage",
    units: "bytes",
    priority: 1411,
    dims: &[
        dim("free")
            .scale(MIB, 1)
            .absolute(|n: &Row| n.raw("Free & Zero Page List MBytes")),
        dim("standby")
            .scale(MIB, 1)
            .absolute(|n: &Row| n.raw("Standby List MBytes")),
    ],
    ..ChartDef::LINE
}];

struct Nodes {
    query: Query,
    reader: Reader,
    table: Table<Row>,
    nodes: Devices<String, Charts<Row>>,
}

impl Collector for Nodes {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&[&OBJECT]),
            reader: Reader::new(&OBJECT),
            table: env.table(&CHARTS),
            nodes: Devices::default(),
        }))
    }
}

impl Module for Nodes {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            query,
            reader,
            table,
            nodes,
        } = self;
        let snapshot = query.read(cx.tick.uptime)?;
        // without the object the charts stay and get a gap
        let Some(rows) = reader.read(&snapshot)? else {
            return Ok(());
        };
        nodes.scan(|nodes| {
            for row in rows.iter().filter(|row| !row.is_total()) {
                let new = || table.charts(Instance::new(row.name()).label("node", row.name()));
                nodes.visit(row.name(), new).update(cx, row);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::perf::FakeObject;

    use super::*;
    use crate::modules::windows::Rig;

    #[test]
    fn each_node_has_a_chart_while_it_is_there() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let machine = rig.setup.shared.machine.clone();
        let object = |nodes: &[&str]| {
            let object = FakeObject::new("NUMA Node Memory").counters(OBJECT.counters);
            nodes
                .iter()
                .fold(object, |object, node| object.instance(node, &[3, 5]))
        };
        machine.set([object(&["0", "1", "_Total"])]);
        rig.collect().unwrap();
        assert_eq!(
            rig.recorder.live(),
            [
                "numa_node_mem_usage.numa_node_0_mem_usage",
                "numa_node_mem_usage.numa_node_1_mem_usage"
            ]
        );
        let node = rig
            .recorder
            .chart("numa_node_mem_usage.numa_node_1_mem_usage")
            .unwrap();
        assert_eq!(
            (&*node.context, node.priority),
            ("mem.numa_node_mem_usage", 1411)
        );
        assert_eq!(node.label("node"), Some("1"));
        assert_eq!(
            (node.value("free"), node.value("standby")),
            (Some(3), Some(5))
        );

        machine.set([object(&["0"])]);
        rig.after(1).unwrap();
        assert_eq!(
            rig.recorder.live(),
            ["numa_node_mem_usage.numa_node_0_mem_usage"]
        );
    }
}
