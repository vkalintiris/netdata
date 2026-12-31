// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/net/netstat`, `/proc/net/snmp` and `/proc/net/snmp6`.

mod charts;
mod counters;

use self::charts::{NETSTAT_CHARTS, SNMP_CHARTS, SNMP6_CHARTS};
use self::counters::{ICMP, ICMP_MSG, IP, IP_EXT, Net, SNMP6, TCP, TCP_EXT, UDP, UDP_LITE};
use super::proc_module;
use crate::{
    Charts, Cx, Env, Failure, Instance, KeptFile, Keys, Module, ModuleDef, Separators, Start,
    signed,
};

pub(super) const MODULE: ModuleDef =
    proc_module("/proc/net/netstat", "netstat", Start::Module(start));

const SNMP_SECTION: &str = "plugin:proc:/proc/net/snmp";
const SNMP6_SECTION: &str = "plugin:proc:/proc/net/snmp6";
const WORDS: Separators = Separators::new(":");

/// The sections of a file of pairs of lines, with the keys that are read from each.
type Sections = [(&'static str, Keys<Net>)];

/// A line of names and a line of values, both starting with the name of the section.
fn read_pairs(sections: &mut Sections, net: &mut Net, text: &str) {
    let mut lines = text.lines();
    while let Some(header) = lines.next() {
        let mut names = WORDS.words(header);
        let Some(section) = names.next() else {
            continue;
        };
        let Some((_, keys)) = sections.iter_mut().find(|(name, _)| *name == section) else {
            continue;
        };
        let Some(line) = lines.next() else {
            break;
        };
        let mut values = WORDS.words(line);
        if values.next() != Some(section) {
            tracing::error!("the line of values of {section} is missing");
            continue;
        }
        if section == "Tcp"
            && let Some((_, value)) = names
                .clone()
                .zip(values.clone())
                .find(|(name, _)| *name == "MaxConn")
        {
            net.max_conn = signed(value);
        }
        net.udplite |= section == "UdpLite";
        keys.read(net, names.zip(values));
    }
}

struct Netstat {
    netstat: KeptFile,
    snmp: KeptFile,
    /// Not there without IPv6.
    snmp6: Option<KeptFile>,
    ext: [(&'static str, Keys<Net>); 2],
    mib: [(&'static str, Keys<Net>); 6],
    mib6: Keys<Net>,
    net: Net,
    charts: [Charts<Net>; 2],
    charts6: Charts<Net>,
    max_connections: Option<i64>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let of = |own_section| {
        env.setup.env(&ModuleDef {
            own_section,
            ..MODULE
        })
    };
    let (snmp, snmp6) = (of(SNMP_SECTION), of(SNMP6_SECTION));
    let ext_charts = env.table(&NETSTAT_CHARTS).charts(Instance::default());
    let mib_charts = snmp.table(&SNMP_CHARTS).charts(Instance::default());
    let charts6 = snmp6.table(&SNMP6_CHARTS).charts(Instance::default());
    let netstat = KeptFile::open(env.path("filename to monitor", "/proc/net/netstat"))?;
    let mib = KeptFile::open(snmp.path("filename to monitor", "/proc/net/snmp"))?;
    let mib6 = KeptFile::open(snmp6.path("filename to monitor", "/proc/net/snmp6")).ok();
    Ok(Box::new(Netstat {
        netstat,
        snmp: mib,
        snmp6: mib6,
        ext: [("IpExt", Keys::new(IP_EXT)), ("TcpExt", Keys::new(TCP_EXT))],
        mib: [
            ("Ip", Keys::new(IP)),
            ("Icmp", Keys::new(ICMP)),
            ("IcmpMsg", Keys::new(ICMP_MSG)),
            ("Tcp", Keys::new(TCP)),
            ("Udp", Keys::new(UDP)),
            ("UdpLite", Keys::new(UDP_LITE)),
        ],
        mib6: Keys::new(SNMP6),
        net: Net::default(),
        charts: [ext_charts, mib_charts],
        charts6,
        max_connections: None,
    }))
}

impl Module for Netstat {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let net = &mut self.net;
        read_pairs(&mut self.ext, net, self.netstat.read()?);
        read_pairs(&mut self.mib, net, self.snmp.read()?);
        for charts in &mut self.charts {
            charts.update(cx, net);
        }
        if self.max_connections.replace(net.max_conn) != Some(net.max_conn) {
            cx.sink
                .host_variable("tcp_max_connections", net.max_conn as f64);
        }
        if let Some(file) = &mut self.snmp6 {
            let text = file.read()?;
            net.udplite6 |= text.contains("UdpLite6");
            self.mib6.read_lines(net, text, &WORDS);
            self.charts6.update(cx, net);
        }
        Ok(())
    }
}
