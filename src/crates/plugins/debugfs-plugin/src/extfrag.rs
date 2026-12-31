// SPDX-License-Identifier: GPL-3.0-or-later
//! The fragmentation index of free memory, for each order, NUMA node and zone.
//!
//! A line of the file is `Node 0, zone   DMA32 -1.000 -1.000 0.950 ...`, with one index for each order that the kernel has.

use nd_plugin::{
    Algorithm, ChartDef, Cx, Device, Devices, DimensionSpec, DynChart, DynDim, DynTable, Env,
    Failure, Instance, KeptFile, Module, ModuleDef, Separators, Start, Value, decimal,
};

use crate::Shared;

pub const FILE: &str = "/sys/kernel/debug/extfrag/extfrag_index";

pub const MODULE: ModuleDef<Shared> = ModuleDef::new(
    "debugfs.plugin",
    "/sys/kernel/debug/extfrag",
    Start::Module(start),
);

static CHART: ChartDef<()> = ChartDef {
    type_id: "mem",
    id: "fragmentation_index_{}",
    context: "mem.numa_node_zone_fragmentation_index",
    family: "fragmentation",
    title: "Memory fragmentation index for each order",
    units: "index",
    priority: 1700,
    ..ChartDef::LINE
};

struct Zone(DynChart);

impl Device for Zone {
    fn gone(&mut self) {
        self.0.obsolete();
    }
}

struct Fragmentation {
    file: KeptFile,
    table: DynTable,
    zones: Devices<String, Zone>,
    /// `order0`, `order1`...: the ids of the dimensions.
    orders: Vec<String>,
}

fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    Ok(Box::new(Fragmentation {
        file: KeptFile::open(env.host_path(FILE)).map_err(Failure::disable)?,
        table: env.dynamic(&CHART),
        zones: Devices::default(),
        orders: Vec::new(),
    }))
}

impl Module for Fragmentation {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            file,
            table,
            zones,
            orders,
        } = self;
        zones.scan(|zones| {
            let separators = Separators::new(",");
            for line in file.read()?.lines() {
                let mut words = separators.words(line);
                let (Some("Node"), Some(node), Some("zone"), Some(zone)) =
                    (words.next(), words.next(), words.next(), words.next())
                else {
                    continue;
                };
                let indexes: Vec<f64> = words.map(decimal).collect();
                while orders.len() < indexes.len() {
                    orders.push(format!("order{}", orders.len()));
                }
                let id = format!("node_{node}_{}", zone.to_lowercase());
                let new = || {
                    let instance = Instance::new(id.clone())
                        .label("numa_node", format!("node{node}"))
                        .label("zone", zone);
                    Zone(table.chart(instance))
                };
                let dimensions = orders.iter().zip(indexes).map(|(order, index)| DynDim {
                    spec: DimensionSpec {
                        id: order,
                        name: order,
                        algorithm: Algorithm::Absolute,
                        multiplier: 1,
                        divisor: 1000,
                        hidden: false,
                    },
                    value: Value::scaled(index, 1000.0),
                });
                zones.visit(&id, new).0.update(cx, dimensions);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use nd_plugin::Rig;

    use super::*;

    const MODERN: &str = "\
Node 0, zone      DMA -1.000 -1.000 -1.000 -1.000 -1.000 -1.000 -1.000 -1.000 -1.000 -1.000 -1.000 
Node 0, zone    DMA32 -1.000 -1.000 -1.000 -1.000 -1.000 -1.000 -1.000 0.500 0.750 0.875 0.937 
Node 1, zone   Normal -1.000 -1.000 -1.000 -1.000 -1.000 -1.000 -1.000 -1.000 -1.000 -1.000 0.969 
";

    fn host(content: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE.trim_start_matches('/'));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
        dir
    }

    #[test]
    fn one_chart_for_each_zone_of_each_node() {
        let dir = host(MODERN);
        let mut rig = Rig::start(&MODULE, dir.path(), []).unwrap();
        rig.collect().unwrap();
        assert_eq!(
            rig.recorder.live(),
            [
                "mem.fragmentation_index_node_0_dma",
                "mem.fragmentation_index_node_0_dma32",
                "mem.fragmentation_index_node_1_normal",
            ]
        );
        let chart = rig
            .recorder
            .chart("mem.fragmentation_index_node_0_dma32")
            .unwrap();
        assert_eq!(chart.context, "mem.numa_node_zone_fragmentation_index");
        assert_eq!(chart.family, "fragmentation");
        assert_eq!(chart.units, "index");
        assert_eq!(chart.priority, 1700);
        assert_eq!(chart.module, "/sys/kernel/debug/extfrag");
        assert_eq!(chart.label("numa_node"), Some("node0"));
        assert_eq!(chart.label("zone"), Some("DMA32"));
        assert_eq!(chart.dimensions.len(), 11);
        assert_eq!(chart.value("order0"), Some(-1000));
        assert_eq!(chart.value("order8"), Some(750));
        assert_eq!(chart.dimension("order8").unwrap().divisor, 1000);
    }

    #[test]
    fn a_kernel_with_other_orders_and_a_zone_that_goes() {
        let dir = host("Node 0, zone   Normal -1.000 0.100 0.200\njunk\n");
        let mut rig = Rig::start(&MODULE, dir.path(), []).unwrap();
        rig.collect().unwrap();
        let id = "mem.fragmentation_index_node_0_normal";
        assert_eq!(rig.recorder.chart(id).unwrap().dimensions.len(), 3);

        std::fs::write(crate::under(dir.path(), FILE), "").unwrap();
        rig.after(1).unwrap();
        assert!(rig.recorder.live().is_empty());
    }

    #[test]
    fn without_the_file_the_module_is_off() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Rig::start(&MODULE, dir.path(), []).is_err());
    }
}
