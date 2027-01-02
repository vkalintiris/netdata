// SPDX-License-Identifier: GPL-3.0-or-later
//! Whole modules of Linux, from files to the points of the data model.

use super::*;
use crate::{Cx, MemoryOptions, Setup, Tick, modules};

/// Runs a module into the model, over files in `host` that `step` writes before each second.
fn run(f: &Fixture, host: &std::path::Path, name: &str, seconds: Seconds, step: impl Fn(Seconds)) {
    let def = modules::ALL.iter().find(|m| m.name == name).unwrap();
    let Some(start) = def.start.module() else {
        panic!("{name} has a loop of its own");
    };
    let setup = Setup::bare(MemoryOptions::new([]), host.into(), 1);
    step(0);
    let mut module = start(&setup.env(def)).unwrap();
    for at in 0..seconds {
        step(at);
        f.at(at);
        let tick = Tick {
            now: (T0 + at).cast_unsigned() * 1_000_000,
            uptime: std::time::Duration::from_secs(1000 + at.cast_unsigned()),
            elapsed: std::time::Duration::from_secs(u64::from(at > 0)),
            update_every: 1,
        };
        module
            .collect(&Cx {
                sink: &f.sink,
                tick,
            })
            .unwrap();
    }
}

fn write(host: &std::path::Path, path: &str, text: &str) {
    nd_test::write_files(host, &[(path, text)]);
}

#[test]
fn load_average_into_the_model() {
    let host = tempfile::tempdir().unwrap();
    write(host.path(), "proc/sys/kernel/pid_max", "4194304\n");
    let f = fixture();
    run(&f, host.path(), "/proc/loadavg", 11, |at| {
        let line = format!("0.50 1.25 {at}.00 3/{} 7890\n", 400 + at);
        write(host.path(), "proc/loadavg", &line);
    });
    assert_points(
        &f.points("system.active_processes", "active", 4),
        &[(1, 401.0), (2, 402.0), (3, 403.0), (4, 404.0)],
    );
    let load = f.chart("system.load");
    assert_eq!(load.update_every(), 5);
    assert_eq!(&*load.info().context, "system.load");
    // the samples of seconds 0, 5 and 10 go to points of 5 seconds
    let dimension = load.dimension("load5").unwrap();
    assert_eq!(dimension.latest.stored(), 1.25);
    assert_eq!(dimension.info().divisor, 1000);
    let active = f.chart("system.active_processes");
    assert_eq!(active.variables.get("pidmax"), Some(4_194_304.0));
}

#[test]
fn network_interfaces_into_the_model() {
    let host = tempfile::tempdir().unwrap();
    let f = fixture();
    run(&f, host.path(), "/proc/net/dev", 4, |at| {
        let at = at.cast_unsigned();
        let line = |name: &str, step: u64| {
            format!(
                "{name}: {} {at} 0 0 0 0 0 0 {} {at} 0 0 0 0 0 0\n",
                step * 125_000 * at,
                step * 250_000 * at
            )
        };
        let mut text = String::from("header\nheader\n");
        text += &line("eth0", 1);
        // the second interface goes away after two seconds
        if at < 2 {
            text += &line("eth1", 2);
        }
        write(host.path(), "proc/1/net/dev", &text);
    });
    assert_points(
        &f.points("net.eth0", "received", 3),
        &[(1, 1000.0), (2, 1000.0), (3, 1000.0)],
    );
    assert_points(
        &f.points("net.eth0", "sent", 3),
        &[(1, -2000.0), (2, -2000.0), (3, -2000.0)],
    );
    let chart = f.chart("net.eth0");
    assert_eq!(chart.labels().get("device").map(|v| &**v), Some("eth0"));
    assert!(!chart.flags().contains(ChartFlags::OBSOLETE));
    // no `speed` file: the module says zero
    assert_eq!(chart.variables.get("nic_speed_max"), Some(0.0));
    assert!(f.chart("net.eth1").flags().contains(ChartFlags::OBSOLETE));
    assert_points(
        &f.points("net.eth1", "received", 3),
        &[(1, 2000.0), (2, NAN), (3, NAN)],
    );
    assert!(f.host.chart_by_id("system.net").is_some());
}
