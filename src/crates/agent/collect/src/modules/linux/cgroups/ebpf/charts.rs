// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of containers and services with what [`Reader`] sums, as a source of the thread that charts cgroups.
//!
//! A group of charts begins when the plugin publishes it; those of the page cache and of the traffic only once the cgroup
//! had some. They stay until the cgroup is gone.

use std::collections::HashMap;

use nd_base::Algorithm;

use super::{FD_SCALE, Reader, Round, Values};
use crate::{
    ChartDef, Cx, DimensionSpec, DynChart, DynDim, DynTable, Env, Instance, ModuleDef, Value,
    modules::linux::cgroups::{Cgroup, MODULE, Snapshot, collector::Source},
};

/// The priorities of containers and of services start here.
const CONTAINERS: i32 = 40_000;
const SERVICES: i32 = 19_000;

/// `{}` in a context stands for `cgroup.` or `systemd.service.`.
macro_rules! chart {
    ($id:literal, $context:literal, $family:literal, $title:literal, $units:literal, $priority:literal) => {
        ChartDef {
            type_id: "{}",
            id: $id,
            context: concat!("{}", $context),
            family: $family,
            title: $title,
            units: $units,
            priority: $priority,
            ..ChartDef::LINE
        }
    };
}

macro_rules! cache {
    ($id:literal, $title:literal, $units:literal, $priority:literal) => {
        chart!($id, $id, "page_cache", $title, $units, $priority)
    };
}

macro_rules! file {
    ($id:literal, $title:literal, $priority:literal) => {
        chart!($id, $id, "file_access", $title, "calls/s", $priority)
    };
}

macro_rules! net {
    ($id:literal, $context:literal, $title:literal, $units:literal, $priority:literal) => {
        chart!($id, $context, "network", $title, $units, $priority)
    };
}

static CACHESTAT: [ChartDef<()>; 4] = [
    cache!("cachestat_ratio", "Hit ratio", "%", 5200),
    cache!("cachestat_dirties", "Number of dirty pages", "page/s", 5201),
    cache!("cachestat_hits", "Number of accessed files", "hits/s", 5202),
    cache!(
        "cachestat_misses",
        "Files out of page cache",
        "misses/s",
        5203
    ),
];

static DCSTAT: [ChartDef<()>; 4] = [
    chart!(
        "dc_hit_ratio",
        "dc_ratio",
        "directory_cache",
        "Percentage of directory lookups resolved by the cache",
        "%",
        5700
    ),
    chart!(
        "dc_reference",
        "dc_reference",
        "directory_cache",
        "Count file access",
        "files",
        5701
    ),
    chart!(
        "dc_not_cache",
        "dc_not_cache",
        "directory_cache",
        "Files not present inside directory cache",
        "files",
        5702
    ),
    chart!(
        "dc_not_found",
        "dc_not_found",
        "directory_cache",
        "Files not found",
        "files",
        5703
    ),
];

static FD: [ChartDef<()>; 2] = [
    file!("fd_open", "Number of open files", 5400),
    file!("fd_close", "Files closed", 5402),
];

static FD_ERRORS: [ChartDef<()>; 2] = [
    file!("fd_open_error", "Fails to open files", 5401),
    file!("fd_close_error", "Fails to close files", 5403),
];

static SOCKET: [ChartDef<()>; 8] = [
    net!(
        "outbound_conn_v4",
        "net_conn_ipv4",
        "TCP v4 outbound connections",
        "connections/s",
        5300
    ),
    net!(
        "outbound_conn_v6",
        "net_conn_ipv6",
        "TCP v6 outbound connections",
        "connections/s",
        5301
    ),
    net!(
        "total_bandwidth",
        "net_total_bandwidth",
        "Bandwidth",
        "kilobits/s",
        5302
    ),
    net!(
        "bandwidth_tcp_recv",
        "net_tcp_recv",
        "TCP calls to cleanup buffer",
        "calls/s",
        5303
    ),
    net!(
        "bandwidth_tcp_send",
        "net_tcp_send",
        "TCP calls to send",
        "calls/s",
        5304
    ),
    net!(
        "bandwidth_tcp_retransmit",
        "net_retransmit",
        "TCP retransmits",
        "calls/s",
        5305
    ),
    net!(
        "bandwidth_udp_send",
        "net_udp_send",
        "UDP calls to send",
        "calls/s",
        5306
    ),
    net!(
        "bandwidth_udp_recv",
        "net_udp_recv",
        "UDP calls to receive",
        "calls/s",
        5307
    ),
];

struct Tables<const N: usize>([DynTable; N]);

impl<const N: usize> Tables<N> {
    fn new(env: &Env, defs: &'static [ChartDef<()>; N]) -> Self {
        Self(defs.each_ref().map(|def| env.dynamic(def)))
    }

    fn charts(&self, instance: &Instance) -> [DynChart; N] {
        self.0.each_ref().map(|table| table.chart(instance.clone()))
    }
}

/// The tables of containers or of services.
struct Kind {
    context: &'static str,
    priority: i32,
    cachestat: Tables<4>,
    dcstat: Tables<4>,
    fd: Tables<2>,
    fd_errors: Tables<2>,
    socket: Tables<8>,
}

impl Kind {
    fn new(env: &Env, context: &'static str, priority: i32) -> Self {
        Self {
            context,
            priority,
            cachestat: Tables::new(env, &CACHESTAT),
            dcstat: Tables::new(env, &DCSTAT),
            fd: Tables::new(env, &FD),
            fd_errors: Tables::new(env, &FD_ERRORS),
            socket: Tables::new(env, &SOCKET),
        }
    }
}

/// The charts of one cgroup.
struct Charted {
    cachestat: [DynChart; 4],
    dcstat: [DynChart; 4],
    fd: [DynChart; 2],
    fd_errors: [DynChart; 2],
    socket: [DynChart; 8],
    /// The groups that began because there was something to show.
    with_cachestat: bool,
    with_socket: bool,
}

impl Charted {
    fn new(kind: &Kind, cgroup: &Cgroup) -> Self {
        let instance = Instance::new(cgroup.chart_type())
            .context(kind.context)
            .priority(kind.priority)
            .labels(cgroup.labels.clone());
        Self {
            cachestat: kind.cachestat.charts(&instance),
            dcstat: kind.dcstat.charts(&instance),
            fd: kind.fd.charts(&instance),
            fd_errors: kind.fd_errors.charts(&instance),
            socket: kind.socket.charts(&instance),
            with_cachestat: false,
            with_socket: false,
        }
    }

    fn end(&mut self) {
        let charts = self.cachestat.iter_mut().chain(&mut self.dcstat);
        let charts = charts.chain(&mut self.fd).chain(&mut self.fd_errors);
        charts.chain(&mut self.socket).for_each(DynChart::obsolete);
    }

    fn update(&mut self, cx: &Cx<'_>, values: Values, fd_errors: Option<bool>) {
        let every = i32::try_from(cx.tick.update_every).unwrap_or(1);
        if let Some(cache) = values.cachestat {
            self.with_cachestat |= (cache.dirty, cache.hit, cache.miss) != (0, 0, 0);
            if self.with_cachestat {
                let ratio = i64::try_from(cache.ratio).unwrap_or(i64::MAX);
                let [a, b, c, d] = &mut self.cachestat;
                one(cx, a, "ratio", ratio, 1);
                one(cx, b, "dirty", cache.dirty, every);
                one(cx, c, "hit", cache.hit, every);
                one(cx, d, "miss", cache.miss, every);
            }
        }
        if let Some(dc) = values.dcstat {
            let value = |v: u64| v as i64;
            let [a, b, c, d] = &mut self.dcstat;
            one(cx, a, "ratio", value(dc.ratio), 1);
            one(cx, b, "reference", value(dc.reference), 1);
            one(cx, c, "slow", value(dc.slow), 1);
            one(cx, d, "miss", value(dc.not_found), 1);
        }
        if fd_errors == Some(false) {
            self.fd_errors.iter_mut().for_each(DynChart::obsolete);
        }
        if let Some(fd) = values.fd {
            let scale = FD_SCALE as i32;
            let [open, close] = &mut self.fd;
            one(cx, open, "calls", fd.open, scale);
            one(cx, close, "calls", fd.close, scale);
            if fd_errors == Some(true) {
                let [open, close] = &mut self.fd_errors;
                one(cx, open, "calls", fd.open_errors, scale);
                one(cx, close, "calls", fd.close_errors, scale);
            }
        }
        if let Some(net) = values.socket {
            let counts = [
                net.bytes_received,
                net.bytes_sent,
                net.tcp_received,
                net.tcp_sent,
                net.retransmit,
                net.udp_received,
                net.udp_sent,
                net.connections_v4,
                net.connections_v6,
            ];
            self.with_socket |= counts.iter().any(|count| *count != 0);
            if !self.with_socket {
                return;
            }
            // a slower publisher sends what happened in a longer interval
            let divisor = match net.update_every {
                0 => every,
                said => i32::try_from(said).unwrap_or(i32::MAX),
            };
            let value = |v: u64| v as i64;
            let [
                v4,
                v6,
                bandwidth,
                tcp_recv,
                tcp_send,
                retransmit,
                udp_send,
                udp_recv,
            ] = &mut self.socket;
            one(cx, v4, "connections", value(net.connections_v4), divisor);
            one(cx, v6, "connections", value(net.connections_v6), divisor);
            let bits = divisor.saturating_mul(1000);
            bandwidth.update(
                cx,
                [
                    dimension("received", value(net.bytes_received), 8, bits),
                    dimension("sent", value(net.bytes_sent), 8, bits),
                ],
            );
            one(cx, tcp_recv, "calls", value(net.tcp_received), divisor);
            one(cx, tcp_send, "calls", value(net.tcp_sent), divisor);
            one(cx, retransmit, "calls", value(net.retransmit), divisor);
            one(cx, udp_send, "calls", value(net.udp_sent), divisor);
            one(cx, udp_recv, "calls", value(net.udp_received), divisor);
        }
    }
}

fn dimension(id: &'static str, value: i64, multiplier: i32, divisor: i32) -> DynDim<'static> {
    DynDim {
        spec: DimensionSpec {
            id,
            name: "",
            algorithm: Algorithm::Absolute,
            multiplier,
            divisor,
            hidden: false,
        },
        value: Value::from(value),
    }
}

fn one(cx: &Cx<'_>, chart: &mut DynChart, id: &'static str, value: i64, divisor: i32) {
    chart.update(cx, [dimension(id, value, 1, divisor)]);
}

pub(in crate::modules::linux::cgroups) struct Charts {
    containers: Kind,
    services: Kind,
    reader: Reader,
    /// Of this tick.
    round: Option<Round>,
    /// By [`Cgroup::instance`].
    charted: HashMap<u64, Charted>,
}

impl Charts {
    pub fn new(env: &Env) -> Self {
        Self::of(env, Reader::default())
    }

    pub(super) fn of(env: &Env, reader: Reader) -> Self {
        let services = ModuleDef {
            module: "systemd",
            ..MODULE
        };
        let services = env.setup.env(&services);
        Self {
            containers: Kind::new(env, "cgroup.", CONTAINERS),
            services: Kind::new(&services, "systemd.service.", SERVICES),
            reader,
            round: None,
            charted: HashMap::new(),
        }
    }
}

impl Source for Charts {
    fn tick(&mut self, cx: &Cx<'_>, snapshot: &Snapshot) {
        self.round = self.reader.read(snapshot, cx.tick.update_every);
    }

    fn update(&mut self, cx: &Cx<'_>, _: &Snapshot, cgroup: &Cgroup) {
        let Some(round) = &self.round else { return };
        let Some(&values) = round.cgroups.get(&cgroup.instance) else {
            return;
        };
        let kind = if cgroup.service {
            &self.services
        } else {
            &self.containers
        };
        let charted = self.charted.entry(cgroup.instance);
        let charted = charted.or_insert_with(|| Charted::new(kind, cgroup));
        charted.update(cx, values, round.fd_errors);
    }

    fn remove(&mut self, instance: u64) {
        if let Some(mut gone) = self.charted.remove(&instance) {
            gone.end();
        }
    }
}
