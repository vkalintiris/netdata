// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(target_os = "linux")]
//! The Function `network-protocols`. The samples and the table are those of the unit tests of the C daemon
//! (`proc_net_protocols_unittest()` and `proc_net_protocols_function_unittest()`).

use std::{cell::Cell, fs, os::unix::fs::symlink, time::Duration};

use nd_collect::{
    MemoryOptions, Recorder, Setup,
    modules::linux::network_protocols::{Family, Reader, Row, Sample, register, reply},
    start,
};
use nd_functions::{Functions, Limits, Request, access_from_name};
use serde_json::{Value, json};
use tempfile::TempDir;

const INITIAL: &str = "Tcp: OutSegs InSegs CurrEstab InErrs\nTcp: 30 20 4 3\n\
                       Udp: InDatagrams NoPorts OutDatagrams\nUdp: 50 0 70\n";
const SECOND: &str = "Tcp: OutSegs InSegs CurrEstab InErrs  \nTcp: 39 24 6 5\n\
                      Udp: InDatagrams NoPorts OutDatagrams\nUdp: 52 2 72\n";
const CHANGED: &str = "Tcp: OutSegs InSegs CurrEstab InErrs\nTcp: 49 1 7 6\n\
                       Udp: InDatagrams NoPorts OutDatagrams\nUdp: 62 3 82\n";
const MALFORMED: &str = "Tcp: OutSegs InSegs CurrEstab InErrs InErrs\nTcp: 53 5 18446744073709551615 8 9\n\
                         Udp: InDatagrams NoPorts OutDatagrams\nUdp: 64 4 84\n";
const INITIAL6: &str = "Ip6InReceives 18\nUdp6InDatagrams 3\nUdp6NoPorts 1\n";
const SECOND6: &str = "Ip6InReceives 20\nUdp6InDatagrams 11\nUdp6NoPorts 4\n";
const MALFORMED6: &str = "Ip6InReceives 22\nUdp6InDatagrams 13\nUdp6NoPorts 6x\nUdp6NoPorts 8\n";

const SNMP: &str = "proc/1/net/snmp";
const SNMP6: &str = "proc/1/net/snmp6";
const NAMESPACE: &str = "proc/1/ns/net";
const PROTOCOLS: &str = "proc/1/net/protocols";
const DISABLE: &str = "sys/module/ipv6/parameters/disable";

struct Host {
    dir: TempDir,
    reader: Reader,
    now: Cell<u64>,
}

impl Host {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        for path in ["proc/1/net", "proc/1/ns", "sys/module/ipv6/parameters"] {
            fs::create_dir_all(dir.path().join(path)).unwrap();
        }
        let reader = Reader::new(dir.path());
        Self {
            dir,
            reader,
            now: Cell::new(0),
        }
    }
    fn path(&self, path: &str) -> std::path::PathBuf {
        self.dir.path().join(path)
    }
    fn write(&self, path: &str, text: &str) {
        fs::write(self.path(path), text).unwrap();
    }
    fn remove(&self, path: &str) {
        fs::remove_file(self.path(path)).unwrap();
    }
    /// The two files are read at these seconds.
    fn at(&mut self, snmp: u64, snmp6: u64) -> Sample {
        let mut times = [snmp, snmp6].into_iter();
        self.now.set(snmp.max(snmp6));
        self.reader
            .sample(|| Duration::from_secs(times.next().unwrap()))
    }
    fn next(&mut self) -> Sample {
        let now = self.now.get() + 2;
        self.at(now, now)
    }
}

#[test]
fn samples_of_the_counters() {
    let mut host = Host::new();
    host.write(SNMP, INITIAL);
    host.write(SNMP6, INITIAL6);
    symlink("net:[100]", host.path(NAMESPACE)).unwrap();
    let sample = host.at(1, 2);
    assert!(sample.available);
    assert_eq!(sample.family, Family::Dual);
    assert_eq!(sample.namespace, "net:[100]");
    assert_eq!(sample.tcp.established, Some(4.0));
    assert_eq!((sample.tcp.received, sample.udp.received), (None, None));

    host.write(SNMP, SECOND);
    host.write(SNMP6, SECOND6);
    // IPv4 was read two seconds ago and IPv6 four
    let sample = host.at(3, 6);
    assert_eq!(sample.tcp.established, Some(6.0));
    assert_eq!(sample.tcp.received, Some(2.0));
    assert_eq!(sample.tcp.sent, Some(4.5));
    assert_eq!(sample.tcp.segments, Some(6.5));
    assert_eq!(sample.udp.received, Some(3.0));
    assert_eq!(sample.udp.no_port, Some(1.75));
    assert_eq!(sample.udp.sent, None);

    host.write(SNMP, CHANGED);
    host.write(SNMP6, MALFORMED6);
    let sample = host.next();
    // a counter that went back gives nothing, and one that is there twice or is no number
    assert_eq!(sample.tcp.received, None);
    assert_eq!(sample.udp.no_port, None);

    host.write(SNMP, MALFORMED);
    let sample = host.next();
    assert_eq!((sample.tcp.established, sample.tcp.errors), (None, None));
    assert_eq!(
        (sample.tcp.received, sample.tcp.sent),
        (Some(2.0), Some(2.0))
    );

    // times that do not go on give no rate, for that file only
    let now = host.now.get();
    let sample = host.at(now + 2, now);
    assert_eq!(
        (sample.tcp.received, sample.udp.received),
        (Some(0.0), None)
    );
    let sample = host.at(now + 2, now);
    assert_eq!((sample.tcp.received, sample.udp.received), (None, None));

    host.remove(SNMP6);
    host.write(DISABLE, " \n");
    let sample = host.next();
    assert_eq!(sample.family, Family::Unknown);
    assert_eq!(
        (sample.tcp.received, sample.udp.received),
        (Some(0.0), None)
    );

    host.write(DISABLE, "-1\n");
    let sample = host.next();
    assert_eq!(sample.family, Family::V4);
    assert_eq!((sample.tcp.received, sample.udp.received), (None, None));
    let sample = host.next();
    assert_eq!(sample.tcp.received, Some(0.0));
    assert_eq!(
        (sample.udp.received, sample.udp.sent),
        (Some(0.0), Some(0.0))
    );

    host.write(SNMP6, SECOND6);
    host.write(SNMP, CHANGED);
    let sample = host.next();
    assert_eq!(sample.family, Family::Dual);
    assert_eq!(
        (sample.tcp.established, sample.udp.received),
        (Some(7.0), None)
    );
    let sample = host.next();
    assert_eq!(
        (sample.tcp.received, sample.udp.received),
        (Some(0.0), Some(0.0))
    );

    fs::rename(host.path(SNMP), host.path("proc/1/net/snmp.old")).unwrap();
    let sample = host.next();
    assert!(!sample.available);
    assert_eq!(sample.tcp, Row::default());
    fs::rename(host.path("proc/1/net/snmp.old"), host.path(SNMP)).unwrap();
    let sample = host.next();
    assert!(sample.available);
    assert_eq!(
        (sample.tcp.established, sample.tcp.received),
        (Some(7.0), None)
    );
    assert_eq!(host.next().tcp.received, Some(0.0));

    host.remove(NAMESPACE);
    symlink("net:[200]", host.path(NAMESPACE)).unwrap();
    let sample = host.next();
    assert_eq!(
        (sample.tcp.established, sample.tcp.received),
        (Some(7.0), None)
    );
    assert_eq!(sample.namespace, "net:[200]");
    assert_eq!(host.next().tcp.received, Some(0.0));

    // another file at the same path
    fs::rename(host.path(SNMP), host.path("proc/1/net/snmp.old")).unwrap();
    host.write(SNMP, CHANGED);
    assert_eq!(host.next().tcp.received, None);
}

#[test]
fn a_kernel_without_ipv6() {
    let mut host = Host::new();
    let registry = |host: &Host, text: &str| host.write(PROTOCOLS, text);
    host.write(SNMP, CHANGED);
    host.next();
    // neither the file nor the parameter of the module
    let sample = host.next();
    assert_eq!(sample.family, Family::Unknown);
    assert_eq!(
        (sample.tcp.received, sample.udp.received),
        (Some(0.0), None)
    );
    assert!(sample.available);

    for inconclusive in [
        "protocol size sockets\nUDP 1152 0\nTCP 2368 1\nUDPv6 1344 0\n",
        "protocol size sockets\nUDP 1152 0\n",
        "protocol size sockets\nUDP 1152 0\nTCP 2368 1\ntruncated\n",
    ] {
        registry(&host, inconclusive);
        assert_eq!(host.next().family, Family::Unknown, "{inconclusive}");
    }
    registry(&host, "protocol  size sockets\nUDP 1152 0\nTCP 2368 1\n");
    host.write(SNMP, INITIAL);
    let sample = host.next();
    assert_eq!((sample.family, sample.udp.received), (Family::V4, None));
    host.write(SNMP, SECOND);
    let sample = host.next();
    assert_eq!(sample.tcp.received, Some(2.0));
    assert_eq!(
        (sample.udp.received, sample.udp.no_port),
        (Some(1.0), Some(1.0))
    );

    // a parameter that cannot be read or understood says nothing
    host.write(DISABLE, "invalid\n");
    assert_eq!(host.next().family, Family::Unknown);
    host.remove(DISABLE);
    symlink("disable", host.path(DISABLE)).unwrap();
    assert_eq!(host.next().family, Family::Unknown);
    host.remove(DISABLE);
    host.write(SNMP6, SECOND6);
    let sample = host.next();
    assert_eq!((sample.family, sample.udp.received), (Family::Dual, None));
}

fn body(sample: &Sample, info: bool) -> (u16, Value) {
    let reply = reply(sample, info);
    assert_eq!(reply.expires, 0);
    (reply.status, serde_json::from_slice(&reply.body).unwrap())
}

#[test]
fn the_table() {
    let nothing = Sample::default();
    let (status, error) = body(&nothing, false);
    assert_eq!((status, &error["status"]), (503, &json!(503)));
    let (status, info) = body(&nothing, true);
    assert_eq!((status, &info["v"]), (200, &json!(3)));
    assert_eq!((info.get("data"), info.get("columns")), (None, None));

    let sample = Sample {
        available: true,
        family: Family::V4,
        namespace: "net:[100]".into(),
        tcp: Row {
            received: Some(0.25),
            established: Some(3.0),
            ..Row::default()
        },
        udp: Row {
            received: Some(0.75),
            no_port: Some(0.0),
            ..Row::default()
        },
    };
    let (status, table) = body(&sample, false);
    assert_eq!(status, 200);
    assert_eq!(table["columns"]["Received"]["type"], "float");
    assert_eq!(table["columns"]["Received"]["max"].as_f64(), Some(0.75));
    assert_eq!(
        table["columns"]["ConnEstablished"]["max"].as_f64(),
        Some(3.0)
    );
    assert_eq!(table["columns"]["ConnEstablished"]["type"], "integer");
    assert_eq!(
        table["columns"]["DatagramsNoPort"]["max"].as_f64(),
        Some(0.0)
    );
    assert_eq!(table["columns"]["Sent"].get("max"), None);
    assert_eq!(table["data"][0][0], "TCP");
    assert_eq!(table["data"][0][2].as_f64(), Some(0.25));
    assert_eq!(table["data"][1][1], "IPv4");
    assert_eq!(table["data"][1].as_array().unwrap().len(), 12);
    assert_eq!(table["data"][1][6], Value::Null);
    assert!(
        table["help"]
            .as_str()
            .unwrap()
            .contains(" Namespace: net:[100]. TCP counts")
    );
}

#[test]
fn registered_and_sampled() {
    let host = Host::new();
    host.write(SNMP, INITIAL);
    host.write(SNMP6, INITIAL6);
    let options = MemoryOptions::new([]);
    let setup = Setup::bare(options.clone(), host.dir.path().into(), 1);
    let running = start(&[], &setup, Recorder::new());
    let functions = Functions::new(Limits::default());
    let ours = functions.host(());
    assert!(register(&setup, &ours));
    // it adds nothing to netdata.conf
    assert!(options.entries().is_empty());

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let call = |command: &str| {
        let access = access_from_name("signed-in").0 | access_from_name("same-space").0;
        let request = Request {
            command: command.as_bytes(),
            source: b"test",
            access: nd_functions::Access(access),
            timeout_s: 0,
            allow_restricted: false,
            transaction: None,
            payload: None,
        };
        runtime.block_on(functions.call(&ours, request, &()))
    };
    assert_eq!(call("network-protocols info").status, 200);
    let until = std::time::Instant::now() + Duration::from_secs(10);
    let mut reply = call("network-protocols");
    while reply.status != 200 && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
        reply = call("network-protocols");
    }
    let table: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(table["data"][0][6].as_f64(), Some(4.0));
    assert!(running.stop(Duration::from_secs(5)).is_empty());
}
