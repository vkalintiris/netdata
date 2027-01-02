// SPDX-License-Identifier: GPL-3.0-or-later
//! The netdata.conf that the running daemon tells. All of it is stored, so that a change of the code cannot change an option
//! without anybody seeing it: `served.linux.txt`, `served.freebsd.txt` and `served.macos.txt` in `tests/fixtures/netdata_conf/`.
//! `netdata_conf_of_c.rs` compares with C.
//!
//! After a change that is meant, store it anew, read the diff, and commit it:
//!
//! ```sh
//! NETDATA_STORE_CONF=1 cargo test -p netdatad --test it netdata_conf_is_as_stored
//! ```
//!
//! It is that of a build without the `NETDATA_BUILD_*` variables of the packaging.
//!
//! What depends on the machine is replaced, by these rules and no others:
//!
//! 1. The directory of the test becomes `<dir>`.
//! 2. The default of an option in [`OF_THE_MACHINE`] becomes `<machine>`. A value that the test sets stays.
//!
//! The collectors that look at the machine are off ([`same_on_every_machine`]): what they read of netdata.conf follows from the
//! devices, mounts and files that they find. So their options are not compared here, only the switches. `idlejitter` is
//! off for another reason: each collector thread adds its section when it gets there, so with two of them the order of
//! the sections differs from run to run.

use std::fs;

use nd_test::wait_until;

use crate::{agent::Agent, difference::difference};

// the collectors differ, and so their options
const STORED: &str = if cfg!(target_os = "freebsd") {
    concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/netdata_conf/served.freebsd.txt"
    )
} else if cfg!(target_os = "macos") {
    concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/netdata_conf/served.macos.txt"
    )
} else {
    concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/netdata_conf/served.linux.txt"
    )
};
const STORE: &str = "NETDATA_STORE_CONF";

/// The options whose default the machine gives, each with what it follows from.
const OF_THE_MACHINE: &[(&str, &str)] = &[
    ("global", "hostname"),                           // the name of the host
    ("global", "run as user"),                        // who runs the test
    ("global", "profile"),                            // memory, processors
    ("global", "cpu cores"),                          // processors
    ("global", "libuv worker threads"),               // processors, memory
    ("global", "pthread stack size"),                 // `ulimit -s`
    ("global", "glibc malloc arena max for netdata"), // processors
    ("global", "timezone"),                           // the time zone
    ("db", "dbengine out of memory protection"),      // memory
    ("directories", "home"),                          // the home of who runs the test
    ("web", "web server max sockets"),                // `ulimit -n`
    ("statsd", "statsd server max TCP sockets"),      // `ulimit -n`
    ("plugin:apps", "jvm"),                           // the architecture
];

/// The defaults, but for what would make the machine show. The stored order of the stop has them too.
pub fn same_on_every_machine(agent: &Agent) {
    let all = nd_collect::modules::ALL;
    let mut lines = String::from("[global]\n profile = standalone\n cpu cores = 2\n[plugins]\n");
    for plugin in ["idlejitter", "diskspace", "cgroups", "tc"] {
        if all
            .iter()
            .any(|m| m.switch_section == "plugins" && m.name == plugin)
        {
            lines += &format!(" {plugin} = no\n");
        }
    }
    // `timex` stays: it reads nothing of the machine, and shows that options read on a thread are waited for
    for section in ["plugin:proc", "plugin:freebsd", "plugin:macos"] {
        let modules = || all.iter().filter(|m| m.switch_section == section);
        if modules().next().is_some() {
            lines += &format!("[{section}]\n");
        }
        for module in modules() {
            lines += &format!(" {} = no\n", module.name);
        }
    }
    agent.configure(&lines);
}

fn normalized(conf: &str, dir: &str) -> String {
    let mut section = "";
    let mut option = "";
    let mut lines = String::new();
    for line in conf.replace(dir, "<dir>").lines() {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name;
        }
        // a set option has a block above it, which names it and says its default
        if let Some(named) = line.trim_start().strip_prefix("#| >>> [") {
            option = named
                .split_once("].")
                .map_or("", |(_, name)| name.trim_end_matches(" <<<"));
        }
        let known = |name: &str| OF_THE_MACHINE.contains(&(section, name));
        let default_of_set = line
            .split_once("default value: ")
            .filter(|(head, _)| head.trim_start().starts_with("#| ") && known(option));
        let unset = line
            .strip_prefix("\t# ")
            .and_then(|l| l.split_once(" = "))
            .filter(|(name, _)| known(name));
        match (default_of_set, unset) {
            (Some((head, _)), _) => lines += &format!("{head}default value: <machine>\n"),
            (_, Some((name, _))) => lines += &format!("\t# {name} = <machine>\n"),
            _ => lines += &format!("{line}\n"),
        }
    }
    lines
}

#[test]
fn netdata_conf_is_as_stored() {
    let agent = Agent::new();
    same_on_every_machine(&agent);
    let running = agent.start();
    // `timex` reads its options on its own thread: all of them before its first chart
    wait_until("the chart of timex", || {
        agent.json("/api/v1/charts")["charts"]["system.clock_sync_state"].is_object()
    });
    let dir = agent.at("");
    let dir = dir.to_str().unwrap().trim_end_matches('/');
    let found = || normalized(&agent.get("/netdata.conf").1, dir);
    if std::env::var_os(STORE).is_some() {
        fs::write(STORED, found()).unwrap();
    }
    let stored = fs::read_to_string(STORED).unwrap_or_default();
    let differs = difference(&stored, &found());
    assert!(
        differs.is_empty(),
        "netdata.conf is not as stored in {STORED} (- stored, + of this daemon). If that is meant, store it with \
         {STORE}=1 and read the diff.\n{differs}"
    );
    running.stop();
}

#[test]
fn netdata_conf_has_what_is_off_but_no_password() {
    let agent = Agent::new();
    agent.configure("[plugins]\n statsd = no\n[cloud]\n proxy = http://user:sesame@127.0.0.1:1\n");
    let running = agent.start();
    let (_, conf) = agent.get("/netdata.conf");
    assert!(conf.contains("decimal detail"), "{conf}");
    assert!(
        conf.contains("proxy = http://XXXXXXXXXXX@127.0.0.1:1"),
        "{conf}"
    );
    assert!(!conf.contains("sesame"), "{conf}");
    running.stop();
    assert!(!agent.log().contains("sesame"));
}
