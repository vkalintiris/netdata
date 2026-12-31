// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(target_os = "linux")]
//! The modules of the network protocols over files made here. The collected values are those that the C daemon shows for
//! files of this shape (`tools/compare_charts.py` with the path options).

use std::{fs, path::Path};

use nd_collect::{Failure, ModuleDef, Rig, modules};
use tempfile::TempDir;

fn module(name: &str) -> &'static ModuleDef {
    modules::ALL.iter().find(|m| m.name == name).unwrap()
}

fn write(host: &Path, path: &str, text: &str) {
    let path = host.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn host(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().unwrap();
    for (path, text) in files {
        write(dir.path(), path, text);
    }
    dir
}

fn started<'a>(
    name: &str,
    host: &TempDir,
    options: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
) -> Rig {
    let mut rig = Rig::start(module(name), host.path(), options).unwrap();
    rig.collect().unwrap();
    rig
}

fn value(rig: &Rig, chart: &str, dimension: &str) -> Option<i64> {
    rig.recorder.chart(chart).unwrap().value(dimension)
}

#[test]
fn netstat_takes_columns_by_their_names() {
    // another order than any kernel, a column that is not known, and most of them missing
    let netstat = "\
TcpExt: TCPSynRetrans Unknown ListenDrops
TcpExt: 7 8 9
IpExt: OutOctets InNoRoutes InOctets
IpExt: 20 30 10
";
    let snmp = "\
Ip: OutRequests InReceives
Ip: 2 1
Tcp: CurrEstab MaxConn OutSegs
Tcp: 5 -1 6
Udp: InDatagrams OutDatagrams
Udp: 11 12 13
";
    let host = host(&[
        ("proc/net/netstat", netstat),
        ("proc/net/snmp", snmp),
        ("proc/net/snmp6", "Ip6OutOctets \t 4\nIp6InOctets \t 3\n"),
    ]);
    let mut rig = started("/proc/net/netstat", &host, []);
    // no charts of UDP-Lite, which the files do not list
    assert_eq!(rig.recorder.live().len(), 47);
    assert_eq!(value(&rig, "system.ip", "received"), Some(10));
    assert_eq!(value(&rig, "system.ip", "sent"), Some(20));
    assert_eq!(value(&rig, "ipv4.errors", "InNoRoutes"), Some(30));
    assert_eq!(value(&rig, "ipv4.packets", "sent"), Some(2));
    assert_eq!(value(&rig, "ipv4.packets", "forwarded"), Some(0));
    assert_eq!(value(&rig, "ip.tcpsock", "CurrEstab"), Some(5));
    assert_eq!(value(&rig, "ip.tcphandshake", "TCPSynRetrans"), Some(7));
    assert_eq!(value(&rig, "ip.tcp_accept_queue", "ListenDrops"), Some(9));
    // a line of values longer than the line of names is cut
    assert_eq!(value(&rig, "ipv4.udppackets", "sent"), Some(12));
    assert_eq!(value(&rig, "system.ipv6", "received"), Some(3));
    assert_eq!(
        rig.recorder.host_variable("tcp_max_connections"),
        Some(-1.0)
    );

    // what is gone keeps its value
    write(
        host.path(),
        "proc/net/netstat",
        "IpExt: InOctets\nIpExt: 15\n",
    );
    rig.after(1).unwrap();
    assert_eq!(value(&rig, "system.ip", "received"), Some(15));
    assert_eq!(value(&rig, "system.ip", "sent"), Some(20));
}

#[test]
fn netstat_options_of_three_sections() {
    let host = host(&[("proc/net/netstat", ""), ("proc/net/snmp", "")]);
    let options = [
        ("plugin:proc:/proc/net/netstat", "bandwidth", "no"),
        ("plugin:proc:/proc/net/snmp", "ipv4 ICMP packets", "no"),
        ("plugin:proc:/proc/net/snmp6", "icmp types", "no"),
    ];
    let rig = started("/proc/net/netstat", &host, options);
    let live = rig.recorder.live();
    // no snmp6, as without IPv6
    assert!(
        live.iter()
            .all(|id| !id.starts_with("ipv6.") && id != "system.ipv6")
    );
    for id in ["system.ip", "ipv4.icmp", "ipv4.icmp_errors"] {
        assert!(!live.contains(&id.into()), "{id}");
    }
    let registered = |section: &str| rig.options.section(section).len();
    assert_eq!(registered("plugin:proc:/proc/net/netstat"), 14);
    assert_eq!(registered("plugin:proc:/proc/net/snmp"), 15);
    assert_eq!(registered("plugin:proc:/proc/net/snmp6"), 23);
}

#[test]
fn sockstat_and_the_limits_of_tcp() {
    let host = host(&[
        (
            "proc/net/sockstat",
            "sockets: used 100\nTCP: inuse 1 orphan 2 tw 3 alloc 4 mem 5\nUDP: inuse 6 mem 7\nFRAG: memory 8 inuse 9\n",
        ),
        (
            "proc/net/sockstat6",
            "TCP6: inuse 10\nFRAG6: inuse 11 memory 12\n",
        ),
        ("proc/sys/net/ipv4/tcp_mem", "100\t200\t300\n"),
        ("proc/sys/net/ipv4/tcp_max_orphans", "8192\n"),
    ]);
    let rig = started("/proc/net/sockstat", &host, []);
    assert_eq!(value(&rig, "ip.sockstat_sockets", "used"), Some(100));
    let tcp = rig.recorder.chart("ipv4.sockstat_tcp_sockets").unwrap();
    let ids: Vec<_> = tcp.dimensions.iter().map(|d| &*d.id).collect();
    assert_eq!(ids, ["alloc", "orphan", "inuse", "timewait"]);
    assert_eq!(tcp.value("timewait"), Some(3));
    assert_eq!(value(&rig, "ipv4.sockstat_udp_mem", "mem"), Some(7));
    assert_eq!(value(&rig, "ipv4.sockstat_frag_mem", "mem"), Some(8));
    // Linux 7.1 has no UDP-Lite, and then no chart of it
    assert!(
        rig.recorder
            .chart("ipv4.sockstat_udplite_sockets")
            .is_none()
    );

    let page = f64::from(tcp_page(&rig));
    let variable = |name| rig.recorder.host_variable(name);
    assert_eq!(variable("tcp_mem_low"), Some(100.0 * page / 1024.0));
    assert_eq!(variable("tcp_mem_high"), Some(300.0 * page / 1024.0));
    assert_eq!(variable("tcp_max_orphans"), Some(8192.0));

    let rig = started("/proc/net/sockstat6", &host, []);
    assert_eq!(rig.recorder.live().len(), 4);
    assert_eq!(value(&rig, "ipv6.sockstat6_tcp_sockets", "inuse"), Some(10));
    assert_eq!(
        value(&rig, "ipv6.sockstat6_frag_sockets", "inuse"),
        Some(11)
    );
}

/// The size of a page is the multiplier of the memory of the sockets.
fn tcp_page(rig: &Rig) -> i32 {
    let chart = rig.recorder.chart("ipv4.sockstat_tcp_mem").unwrap();
    chart.dimension("mem").unwrap().multiplier
}

#[test]
fn sctp() {
    let text = "SctpInCtrlChunks\t4\nSctpCurrEstab\t1\nSctpOutOfBlues\t2\n\nSctpUnknown\t9\n";
    let host = host(&[("proc/net/sctp/snmp", text)]);
    let rig = started("/proc/net/sctp/snmp", &host, []);
    assert_eq!(rig.recorder.live().len(), 6);
    assert_eq!(value(&rig, "sctp.established", "SctpCurrEstab"), Some(1));
    assert_eq!(value(&rig, "sctp.packet_errors", "SctpOutOfBlues"), Some(2));
    assert_eq!(value(&rig, "sctp.chunks", "SctpInCtrlChunks"), Some(4));
}

/// Lines of `columns` counters; the one of CPU `n` in column `c` is `100 n + c`.
fn softnet_lines(cpus: u32, columns: u32) -> String {
    let line = |cpu| {
        let words: Vec<_> = (0..columns)
            .map(|c| format!("{:08x}", 100 * cpu + c))
            .collect();
        words.join(" ") + "\n"
    };
    (0..cpus).map(line).collect()
}

#[test]
fn softnet_by_the_columns_there_are() {
    let section = "plugin:proc:/proc/net/softnet_stat";
    let host = host(&[("proc/net/softnet_stat", &softnet_lines(2, 9))]);
    let options = [(section, "softnet_stat per core", "yes")];
    let mut rig = started("/proc/net/softnet_stat", &host, options);
    let all = rig.recorder.chart("system.softnet_stat").unwrap();
    assert_eq!(all.dimensions.len(), 3);
    assert_eq!(all.value("squeezed"), Some(104));
    let core = rig.recorder.chart("cpu.cpu1_softnet_stat").unwrap();
    assert_eq!((&*core.context, core.priority), ("cpu.softnet_stat", 4102));
    assert_eq!(core.value("dropped"), Some(101));

    // a CPU went offline
    write(host.path(), "proc/net/softnet_stat", &softnet_lines(1, 9));
    rig.after(1).unwrap();
    assert_eq!(
        rig.recorder.live(),
        ["cpu.cpu0_softnet_stat", "system.softnet_stat"]
    );

    write(host.path(), "proc/net/softnet_stat", &softnet_lines(2, 15));
    let rig = started("/proc/net/softnet_stat", &host, []);
    assert_eq!(rig.recorder.live(), ["system.softnet_stat"]);
    assert_eq!(
        value(&rig, "system.softnet_stat", "flow_limit_count"),
        Some(120)
    );

    // the sum wraps as the counters of the kernel do
    let large = "ffffffff 0 0\n00000002 0 0\n";
    write(host.path(), "proc/net/softnet_stat", large);
    let rig = started("/proc/net/softnet_stat", &host, []);
    assert_eq!(value(&rig, "system.softnet_stat", "processed"), Some(1));
}

#[test]
fn ip_vs() {
    let text = "\
   Total Incoming Outgoing         Incoming         Outgoing
   Conns  Packets  Packets            Bytes            Bytes
       A       1F        3        200000000                5
";
    let host = host(&[("proc/net/ip_vs_stats", text)]);
    let mut rig = started("/proc/net/ip_vs/stats", &host, []);
    let net = rig.recorder.chart("ipvs.net").unwrap();
    assert_eq!(net.module, "/proc/net/ip_vs_stats");
    assert_eq!(net.value("received"), Some(0x2_0000_0000));
    assert_eq!(value(&rig, "ipvs.sockets", "connections"), Some(10));
    assert_eq!(value(&rig, "ipvs.packets", "received"), Some(31));

    write(host.path(), "proc/net/ip_vs_stats", "nothing\n");
    assert!(matches!(rig.after(1), Err(Failure::Disable(_))));
}

#[test]
fn synproxy_sums_the_cpus() {
    let text = "\
entries syn_received cookie_invalid cookie_valid cookie_retrans conn_reopened
00000000 00000001 00000002 00000003 00000004 00000005
00000000 00000010 00000020 00000030 00000040 00000050
00000000 00000001
";
    let host = host(&[("proc/net/stat/synproxy", text)]);
    let rig = started("/proc/net/stat/synproxy", &host, []);
    assert_eq!(
        value(&rig, "netfilter.synproxy_syn_received", "received"),
        Some(17)
    );
    assert_eq!(
        value(&rig, "netfilter.synproxy_cookies", "invalid"),
        Some(34)
    );
    assert_eq!(value(&rig, "netfilter.synproxy_cookies", "valid"), Some(51));
    assert_eq!(
        value(&rig, "netfilter.synproxy_conn_reopened", "reopened"),
        Some(85)
    );
}

#[test]
fn conntrack_statistics() {
    let row = |first: u32| {
        let columns: Vec<_> = (first..first + 16).map(|c| format!("{c:08x}")).collect();
        format!("00000123 {}\n", columns.join(" "))
    };
    let head = "entries  searched found new invalid ignore delete delete_list insert insert_failed drop early_drop \
                icmp_error  expect_new expect_create expect_delete search_restart";
    let stat = format!("{head}\n{}{}0001 0002\n", row(1), row(101));
    let host = host(&[
        ("proc/net/stat/nf_conntrack", &stat),
        ("proc/sys/net/netfilter/nf_conntrack_max", "262144\n"),
    ]);
    let rig = started("/proc/net/stat/conntrack", &host, []);
    assert_eq!(rig.recorder.live().len(), 6);
    let get = |chart, dimension| value(&rig, chart, dimension);
    assert_eq!(
        get("netfilter.conntrack_sockets", "connections"),
        Some(0x123)
    );
    // column n has n in the first line and 100 + n in the second
    assert_eq!(get("netfilter.conntrack_new", "new"), Some(106));
    assert_eq!(get("netfilter.conntrack_search", "searched"), Some(102));
    assert_eq!(get("netfilter.conntrack_search", "restarted"), Some(132));
    assert_eq!(get("netfilter.conntrack_errors", "icmp_error"), Some(124));
    assert_eq!(get("netfilter.conntrack_expect", "new"), Some(126));
    assert_eq!(
        rig.recorder.host_variable("netfilter_conntrack_max"),
        Some(262_144.0)
    );
}

#[test]
fn conntrack_with_the_number_only() {
    let host = host(&[("proc/sys/net/netfilter/nf_conntrack_count", "42\n")]);
    let rig = started("/proc/net/stat/conntrack", &host, []);
    assert_eq!(rig.recorder.live(), ["netfilter.conntrack_sockets"]);
    assert_eq!(
        value(&rig, "netfilter.conntrack_sockets", "connections"),
        Some(42)
    );
    let registered = rig
        .options
        .section("plugin:proc:/proc/net/stat/nf_conntrack");
    assert!(registered.contains(&("netfilter errors".into(), "no".into())));
}

#[test]
fn netstat_has_no_dimension_for_a_counter_the_kernel_does_not_have() {
    let netstat = "TcpExt: TCPSACKReorder TCPRenoReorder\nTcpExt: 1 2\n";
    let snmp = "Udp: InDatagrams NoPorts\nUdp: 11 12\n";
    let host = host(&[("proc/net/netstat", netstat), ("proc/net/snmp", snmp)]);
    let rig = started("/proc/net/netstat", &host, []);
    let ids = |chart: &str| -> Vec<String> {
        let chart = rig.recorder.chart(chart).expect(chart);
        chart.dimensions.iter().map(|d| d.id.clone()).collect()
    };
    let has = |chart: &str, id: &str| ids(chart).iter().any(|found| found == id);
    assert!(!has("ip.tcpreorders", "TCPFACKReorder"));
    assert!(!has("ipv4.udperrors", "IgnoredMulti"));
}
