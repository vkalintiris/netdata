// SPDX-License-Identifier: GPL-3.0-or-later
//! Network interfaces: traffic, packets, errors, drops and events.

use std::io;

use nd_sys::macos::interfaces::{self, Interface};
use nd_text::SimplePattern;

use super::macos_module;
use crate::{
    ChartDef, Charts, Cx, Device, Devices, Env, Failure, Instance, Module, ModuleDef, Start, Table,
    Value, dim,
};

// disks and mounts are of the module `iokit` too, but each of the three needs a job of its own
pub(super) const MODULE: ModuleDef =
    macos_module("iokit", "iokit_net", "iokit", Start::Module(start));

static CHARTS: [ChartDef<Interface>; 5] = [
    ChartDef {
        type_id: "net",
        id: "{}",
        context: "net.net",
        family: "traffic",
        priority: 7000,
        title: "Bandwidth",
        units: "kilobits/s",
        dims: &[
            dim("received")
                .scale(8, 1000)
                .incremental(|i| i.received_bytes.into()),
            dim("sent")
                .scale(-8, 1000)
                .incremental(|i| i.sent_bytes.into()),
        ],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "net_packets",
        id: "{}",
        context: "net.packets",
        family: "packets",
        priority: 7001,
        title: "Packets",
        units: "packets/s",
        dims: &[
            dim("received").incremental(|i| i.received_packets.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|i| i.sent_packets.into()),
            dim("multicast_received").incremental(|i| i.received_multicast.into()),
            dim("multicast_sent")
                .scale(-1, 1)
                .incremental(|i| i.sent_multicast.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_errors",
        id: "{}",
        context: "net.errors",
        family: "errors",
        priority: 7002,
        title: "Interface Errors",
        units: "errors/s",
        dims: &[
            dim("inbound").incremental(|i| i.input_errors.into()),
            dim("outbound")
                .scale(-1, 1)
                .incremental(|i| i.output_errors.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_drops",
        id: "{}",
        context: "net.drops",
        family: "drops",
        priority: 7003,
        title: "Interface Drops",
        units: "drops/s",
        dims: &[
            dim("inbound").incremental(|i| i.input_drops.into()),
            dim("outbound")
                .scale(-1, 1)
                .incremental(|i| i.output_drops.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_events",
        id: "{}",
        context: "net.events",
        family: "errors",
        priority: 7006,
        title: "Network Interface Events",
        units: "events/s",
        // the agent in C makes `frames` and `carrier` and never gives them a value
        dims: &[
            dim("frames").incremental(|_| Value::Gap),
            dim("collisions")
                .scale(-1, 1)
                .incremental(|i| i.collisions.into()),
            dim("carrier").scale(-1, 1).incremental(|_| Value::Gap),
        ],
        ..ChartDef::LINE
    },
];

/// The bytes of all interfaces, also of those without charts, since the module started.
#[derive(Default)]
struct Total {
    received_bytes: u64,
    sent_bytes: u64,
}

impl Total {
    /// Adds what an interface counted since `before`, so that the sum does not jump when one comes or goes.
    fn add(&mut self, before: &Interface, now: &Interface) {
        self.received_bytes += now.received_bytes.saturating_sub(before.received_bytes);
        self.sent_bytes += now.sent_bytes.saturating_sub(before.sent_bytes);
    }
}

/// C calls it IPv4, but the kernel does not count by protocol.
static TOTAL: [ChartDef<Total>; 1] = [ChartDef {
    type_id: "system",
    id: "ipv4",
    family: "network",
    title: "IPv4 Bandwidth",
    units: "kilobits/s",
    priority: 500,
    dims: &[
        dim("InOctets")
            .named("received")
            .scale(8, 1000)
            .incremental(|t: &Total| t.received_bytes.into()),
        dim("OutOctets")
            .named("sent")
            .scale(-8, 1000)
            .incremental(|t: &Total| t.sent_bytes.into()),
    ],
    ..ChartDef::AREA
}];

/// The counters count from another start than those of the sample before.
fn started_again(before: &Interface, now: &Interface) -> bool {
    let counters = |i: &Interface| {
        [
            i.received_bytes,
            i.sent_bytes,
            i.received_packets,
            i.sent_packets,
            i.received_multicast,
            i.sent_multicast,
            i.input_errors,
            i.output_errors,
            i.collisions,
            i.input_drops,
            i.output_drops,
        ]
    };
    before.index != now.index
        || counters(before)
            .iter()
            .zip(counters(now))
            .any(|(a, b)| *a > b)
}

struct Known {
    /// None when the options leave it out.
    charts: Option<Charts<Interface>>,
    last: Option<Interface>,
}

impl Device for Known {
    fn gone(&mut self) {
        self.charts.gone();
    }
}

type Read = Box<dyn FnMut() -> io::Result<Vec<Interface>>>;

struct Interfaces {
    read: Read,
    excluded: SimplePattern,
    table: Table<Interface>,
    interfaces: Devices<String, Known>,
    total: Total,
    total_charts: Charts<Total>,
}

impl Module for Interfaces {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            read,
            excluded,
            table,
            interfaces,
            total,
            total_charts,
        } = self;
        let all = read()?;
        interfaces.scan(|interfaces| {
            for sample in all {
                let name = sample.name.as_str();
                let interface = interfaces.visit(name, || Known {
                    charts: (!excluded.matches(name))
                        .then(|| table.charts(Instance::new(name).label("device", name))),
                    last: None,
                });
                let again = match &interface.last {
                    Some(last) if started_again(last, &sample) => true,
                    Some(last) => {
                        total.add(last, &sample);
                        false
                    }
                    None => false,
                };
                if let Some(charts) = &mut interface.charts {
                    if again {
                        charts.restart_rates();
                    }
                    charts.update(cx, &sample);
                }
                interface.last = Some(sample);
            }
            Ok::<(), Failure>(())
        })?;
        total_charts.update(cx, total);
        Ok(())
    }
}

fn module(env: &Env, read: Read) -> Result<Box<dyn Module>, Failure> {
    // the option is in the section of `sysctl`, as in C
    let bandwidth = env
        .section("plugin:macos:sysctl")
        .boolean("bandwidth", true);
    let excluded = env.options().text(
        "disable by default network interfaces matching",
        "lo* awdl* llw* anpi* gif* bridge* ap*",
    );
    if !bandwidth {
        return Err(Failure::disable("all charts are switched off"));
    }
    Ok(Box::new(Interfaces {
        read,
        excluded: SimplePattern::words(&excluded),
        table: env.table(&CHARTS),
        interfaces: Devices::default(),
        total: Total::default(),
        total_charts: env.table(&TOTAL).charts(Instance::default()),
    }))
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    module(env, Box::new(interfaces::interfaces))
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;
    use crate::Rig;

    fn interface(name: &str, index: u32, received_bytes: u64) -> Interface {
        Interface {
            name: name.into(),
            index,
            received_bytes,
            ..Interface::default()
        }
    }

    #[test]
    fn interfaces_come_go_and_start_again() {
        let host = tempfile::tempdir().unwrap();
        let there = Rc::new(RefCell::new(vec![
            interface("lo0", 1, 5),
            interface("en0", 2, 5 << 32),
        ]));
        let answer = there.clone();
        let mut rig = Rig::start_with(&MODULE, host.path(), [], |env| {
            module(env, Box::new(move || Ok(answer.borrow().clone())))
        })
        .unwrap();
        rig.collect().unwrap();
        let charts = rig.recorder.charts();
        assert!(charts.get("net.lo0").is_none());
        let en0 = charts.get("net.en0").unwrap();
        assert_eq!(en0.value("received"), Some(5 << 32));
        let events = charts.get("net_events.en0").unwrap();
        assert_eq!(events.dimensions.len(), 3);
        assert_eq!(events.value("frames"), None);

        // the sum has what the loopback sends, too
        there.borrow_mut()[0].received_bytes += 30;
        there.borrow_mut()[1].received_bytes += 12;
        rig.after(1).unwrap();
        let received = |rig: &Rig| rig.recorder.charts()["system.ipv4"].value("InOctets");
        assert_eq!(received(&rig), Some(42));

        // it went and came again between two samples
        there.borrow_mut()[1] = interface("en0", 7, 10);
        rig.after(1).unwrap();
        assert_eq!(rig.recorder.charts().get("net.en0").unwrap().restarts, 1);
        // a counter that went back
        there.borrow_mut()[1] = interface("en0", 7, 9);
        rig.after(1).unwrap();
        assert_eq!(rig.recorder.charts().get("net.en0").unwrap().restarts, 2);

        there.borrow_mut().truncate(1);
        rig.after(1).unwrap();
        assert!(rig.recorder.charts().get("net.en0").unwrap().obsolete);
        assert_eq!(received(&rig), Some(42));
    }

    #[test]
    fn the_interfaces_of_this_host() {
        let host = tempfile::tempdir().unwrap();
        let mut rig = Rig::start(&MODULE, host.path(), []).unwrap();
        rig.collect().unwrap();
        let charts = rig.recorder.charts();
        assert!(charts.iter().any(|(_, chart)| chart.context == "net.net"));
        assert!(charts.get("net.lo0").is_none());
    }
}
