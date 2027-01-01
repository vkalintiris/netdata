// SPDX-License-Identifier: GPL-3.0-or-later
//! Network interfaces: traffic, packets, errors, drops and events.

use std::{collections::HashMap, io};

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
/// `system.ipv4`, which C has with the values of `sysctl()`: its switch is that one.
pub(super) const TOTAL_MODULE: ModuleDef =
    macos_module("sysctl", "sysctl_net", "sysctl", Start::Module(start_total));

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
}

impl Module for Interfaces {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            read,
            excluded,
            table,
            interfaces,
        } = self;
        let all = read()?;
        interfaces.scan(|interfaces| {
            for sample in all {
                let name = sample.name.as_str();
                let interface = interfaces.visit(name, || Known {
                    charts: (!excluded.matches(name)).then(|| {
                        let mut charts = table.charts(Instance::new(name).label("device", name));
                        // an interface that comes back finds its old charts
                        charts.restart_rates();
                        charts
                    }),
                    last: None,
                });
                if let Some(charts) = &mut interface.charts {
                    let last = interface.last.as_ref();
                    if last.is_some_and(|last| started_again(last, &sample)) {
                        charts.restart_rates();
                    }
                    charts.update(cx, &sample);
                }
                interface.last = Some(sample);
            }
            Ok::<(), Failure>(())
        })
    }
}

/// The bytes of all interfaces, also of those without charts, since the module started.
#[derive(Default)]
struct Total {
    received_bytes: u64,
    sent_bytes: u64,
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

struct Sum {
    read: Read,
    /// The interfaces of the sample before, by name.
    last: HashMap<String, Interface>,
    total: Total,
    charts: Charts<Total>,
}

impl Module for Sum {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let all = (self.read)()?;
        // what each counted since the sample before, so that the sum does not jump when an interface comes or goes
        for now in &all {
            let before = self.last.get(&now.name);
            if let Some(before) = before.filter(|before| !started_again(before, now)) {
                self.total.received_bytes += now.received_bytes - before.received_bytes;
                self.total.sent_bytes += now.sent_bytes - before.sent_bytes;
            }
        }
        self.last = all.into_iter().map(|i| (i.name.clone(), i)).collect();
        self.charts.update(cx, &self.total);
        Ok(())
    }
}

/// Ends a module when `bandwidth` is off. Both have this option, in the section of `sysctl`.
fn require_bandwidth(env: &Env) -> Result<(), Failure> {
    if env
        .section("plugin:macos:sysctl")
        .boolean("bandwidth", true)
    {
        Ok(())
    } else {
        Err(Failure::disable("all charts are switched off"))
    }
}

fn module(env: &Env, read: Read) -> Result<Box<dyn Module>, Failure> {
    let excluded = env.options().text(
        "disable by default network interfaces matching",
        "lo* awdl* llw* anpi* gif* bridge* ap*",
    );
    require_bandwidth(env)?;
    Ok(Box::new(Interfaces {
        read,
        excluded: SimplePattern::words(&excluded),
        table: env.table(&CHARTS),
        interfaces: Devices::default(),
    }))
}

fn total(env: &Env, read: Read) -> Result<Box<dyn Module>, Failure> {
    require_bandwidth(env)?;
    Ok(Box::new(Sum {
        read,
        last: HashMap::new(),
        total: Total::default(),
        charts: env.table(&TOTAL).charts(Instance::default()),
    }))
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    module(env, Box::new(interfaces::interfaces))
}

fn start_total(env: &Env) -> Result<Box<dyn Module>, Failure> {
    total(env, Box::new(interfaces::interfaces))
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, path::Path, rc::Rc};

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

    type There = Rc<RefCell<Vec<Interface>>>;

    type Started = Result<Box<dyn Module>, Failure>;

    fn rig(def: &ModuleDef, start: fn(&Env, Read) -> Started, there: &There) -> Rig {
        let answer = there.clone();
        Rig::start_with(def, Path::new(""), [], |env| {
            start(env, Box::new(move || Ok(answer.borrow().clone())))
        })
        .unwrap()
    }

    #[test]
    fn interfaces_come_go_and_start_again() {
        let there: There = Rc::new(RefCell::new(vec![
            interface("lo0", 1, 5),
            interface("en0", 2, 5 << 32),
        ]));
        let mut rig = rig(&MODULE, module, &there);
        rig.collect().unwrap();
        let charts = rig.recorder.charts();
        assert!(charts.get("net.lo0").is_none());
        let en0 = charts.get("net.en0").unwrap();
        assert_eq!(en0.value("received"), Some(5 << 32));
        let events = charts.get("net_events.en0").unwrap();
        assert_eq!(events.dimensions.len(), 3);
        assert_eq!(events.value("frames"), None);
        let restarts = |rig: &Rig| rig.recorder.charts().get("net.en0").unwrap().restarts;
        let first = restarts(&rig);

        // it went and came again between two samples
        there.borrow_mut()[1] = interface("en0", 7, 10);
        rig.after(1).unwrap();
        assert_eq!(restarts(&rig), first + 1);
        // a counter that went back
        there.borrow_mut()[1] = interface("en0", 7, 9);
        rig.after(1).unwrap();
        assert_eq!(restarts(&rig), first + 2);

        let gone = there.borrow_mut().pop().unwrap();
        rig.after(1).unwrap();
        assert!(rig.recorder.charts().get("net.en0").unwrap().obsolete);
        // what comes back may find the counters of before in the data
        there.borrow_mut().push(gone);
        rig.after(1).unwrap();
        assert!(restarts(&rig) > 0);
    }

    #[test]
    fn the_sum_does_not_jump() {
        let there: There = Rc::new(RefCell::new(vec![
            interface("lo0", 1, 5),
            interface("en0", 2, 5 << 32),
        ]));
        let mut rig = rig(&TOTAL_MODULE, total, &there);
        let received = |rig: &mut Rig| {
            rig.after(1).unwrap();
            rig.recorder.charts()["system.ipv4"].value("InOctets")
        };
        assert_eq!(received(&mut rig), Some(0));
        // it has what the loopback receives, too
        there.borrow_mut()[0].received_bytes += 30;
        there.borrow_mut()[1].received_bytes += 12;
        assert_eq!(received(&mut rig), Some(42));
        // one that starts again adds nothing, and one that goes takes nothing away
        there.borrow_mut()[1] = interface("en0", 7, 10);
        assert_eq!(received(&mut rig), Some(42));
        there.borrow_mut().pop();
        assert_eq!(received(&mut rig), Some(42));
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
