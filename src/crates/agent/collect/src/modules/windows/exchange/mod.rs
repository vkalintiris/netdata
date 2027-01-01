// SPDX-License-Identifier: GPL-3.0-or-later
//! Microsoft Exchange: its web services, RPC and transport queues.
//!
//! **Not verified against a server**: no Exchange was at hand. The objects, counters and types are those that the C
//! collector expects, and the tests give it counters that are made up.

mod tables;
#[cfg(test)]
mod tests;

use nd_collect_framework::perf::{Object, Query, Reader, Row, Snapshot};

use super::{Collector, Env, ModuleDef, names, windows_module};
use crate::{Charts, Cx, Device, Devices, Failure, Instance, Module, Table};
use tables::{Metric, SERVICES};

pub(super) const MODULE: ModuleDef = windows_module::<Exchange>("PerflibExchange");

/// An object with an instance for each thing that has charts.
struct Kind {
    object: Object,
    /// Stands in the ids of the charts.
    group: &'static str,
    /// The label with the name of the instance.
    label: &'static str,
    /// An instance that adds up the others, besides `_Total`.
    sum: &'static str,
    metrics: &'static [Metric],
}

static KINDS: [Kind; 4] = [
    Kind {
        object: Object {
            name: "MSExchange ADAccess Processes",
            counters: &[
                "LDAP Read Time",
                "LDAP Search Time",
                "LDAP Write Time",
                "LDAP Timeout Errors/sec",
                "Long Running LDAP Operations/min",
            ],
        },
        group: "ad_access",
        label: "process",
        sum: "_Total",
        metrics: &tables::AD_ACCESS,
    },
    Kind {
        object: Object {
            name: "MSExchange HttpProxy",
            counters: &[
                "Average Authentication Latency",
                "Average ClientAccess Server Processing Latency",
                "Mailbox Server Proxy Failure Rate",
                "MailboxServerLocator Average Latency (Moving Average)",
                "Outstanding Proxy Requests",
                "Proxy Requests/Sec",
            ],
        },
        group: "proxy",
        label: "http_proxy",
        sum: "_Total",
        metrics: &tables::HTTP_PROXY,
    },
    Kind {
        object: Object {
            name: "MSExchange WorkloadManagement Workloads",
            counters: &[
                "ActiveTasks",
                "CompletedTasks",
                "QueuedTasks",
                "YieldedTasks",
                "Active",
            ],
        },
        group: "workload",
        label: "workload",
        sum: "_Total",
        metrics: &tables::WORKLOADS,
    },
    Kind {
        object: Object {
            name: "MSExchangeTransport Queues",
            counters: &[
                "Active Mailbox Delivery Queue Length",
                "External Active Remote Delivery Queue Length",
                "External Largest Delivery Queue Length",
                "Internal Active Remote Delivery Queue Length",
                "Internal Largest Delivery Queue Length",
                "Retry Mailbox Delivery Queue Length",
                "Unreachable Queue Length",
                "Poison Queue Length",
                "Messages Queued For Delivery Total",
                "Messages Submitted Total",
                "Messages Delayed Total",
                "Messages Completed Delivery Total",
                "Aggregate Shadow Queue Length",
                "Submission Queue Length",
                "Delay Queue Length",
                "Items Completed Delivery Total",
                "Items Queued For Delivery Expired Total",
                "Items Queued For Delivery Total",
                "Items Resubmitted Total",
            ],
        },
        group: "transport_queues",
        label: "priority",
        sum: "total",
        metrics: &tables::QUEUES,
    },
];

/// The charts of one instance, one for each metric.
struct Charted(Vec<Charts<Row>>);

impl Device for Charted {
    fn gone(&mut self) {
        self.0.iter_mut().for_each(Charts::obsolete);
    }
}

struct Instances {
    kind: &'static Kind,
    reader: Reader,
    tables: Vec<Table<Row>>,
    all: Devices<String, Charted>,
}

impl Instances {
    /// `exchange_<group>_<instance>_<metric>_<hash of the instance>`, as the ids were made ever since.
    fn charts(kind: &Kind, tables: &[Table<Row>], name: &str) -> Charted {
        let hashed = names::with_hash(name);
        let hash = hashed.rsplit_once('_').map_or("", |(_, hash)| hash);
        let charts = kind.metrics.iter().zip(tables).map(|(metric, table)| {
            let id = format!("exchange_{}_{name}_{}_{hash}", kind.group, metric.name);
            table.charts(Instance::new(id).sanitized().label(kind.label, name))
        });
        Charted(charts.collect())
    }

    fn collect(&mut self, cx: &Cx<'_>, snapshot: &Snapshot<'_>) -> Result<(), Failure> {
        let Self {
            kind,
            reader,
            tables,
            all,
        } = self;
        // without the object the charts stay and get a gap
        let Some(rows) = reader.read(snapshot)? else {
            return Ok(());
        };
        let is_sum =
            |name: &str| name.eq_ignore_ascii_case("_Total") || name.eq_ignore_ascii_case(kind.sum);
        all.scan(|scan| {
            for row in rows.iter().filter(|row| row.nth() == 0) {
                // an instance without a name may be any of those that are known
                if row.name().is_empty() {
                    scan.keep_all();
                    continue;
                }
                if is_sum(row.name()) {
                    continue;
                }
                let new = || Self::charts(kind, tables, row.name());
                for charts in &mut scan.visit(row.name(), new).0 {
                    if row.is_new() {
                        charts.restart_rates();
                    }
                    charts.update(cx, row);
                }
            }
            Ok(())
        })
    }
}

struct Exchange {
    query: Query,
    services: Vec<(Reader, Charts<Row>)>,
    instances: Vec<Instances>,
}

impl Collector for Exchange {
    const EVERY: u32 = 10;

    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        let objects: Vec<&Object> = SERVICES
            .iter()
            .map(|service| &service.object)
            .chain(KINDS.iter().map(|kind| &kind.object))
            .collect();
        let services = SERVICES.iter().map(|service| {
            let charts = env.table(service.charts).charts(Instance::default());
            (Reader::new(&service.object), charts)
        });
        let instances = KINDS.iter().map(|kind| Instances {
            kind,
            reader: Reader::new(&kind.object),
            tables: kind
                .metrics
                .iter()
                .map(|metric| env.table(std::slice::from_ref(&metric.chart)))
                .collect(),
            all: Devices::default(),
        });
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&objects),
            services: services.collect(),
            instances: instances.collect(),
        }))
    }
}

impl Module for Exchange {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let snapshot = self.query.read(cx.tick.uptime)?;
        for (reader, charts) in &mut self.services {
            // without the object the charts stay and get a gap
            let Some([service, ..]) = reader.read(&snapshot)? else {
                continue;
            };
            if service.is_new() {
                charts.restart_rates();
            }
            charts.update(cx, service);
        }
        for instances in &mut self.instances {
            instances.collect(cx, &snapshot)?;
        }
        Ok(())
    }
}
