// SPDX-License-Identifier: GPL-3.0-or-later
//! What a change of the structure must not change: the netdata.conf that the daemon tells, and the order of its stop.
//!
//! The stored netdata.conf is `kept-netdata.txt`, and `kept-netdata.freebsd.txt` and `kept-netdata.macos.txt` for these
//! systems. After a change that is meant, store it anew, read the diff, and commit it:
//!
//! ```sh
//! NETDATA_STORE_CONF=1 cargo test -p netdatad --test daemon netdata_conf_is_as_stored
//! ```
//!
//! It is that of a build without the `NETDATA_BUILD_*` variables of the packaging.
//!
//! What depends on the machine is replaced, by these rules and no others:
//!
//! 1. The directory of the test becomes `<dir>`.
//! 2. The default of an option in [`OF_THE_MACHINE`] becomes `<machine>`. A value that the test sets stays.
//!
//! The collectors that look at the machine are off ([`profile`]): what they read of netdata.conf follows from the
//! devices, mounts and files that they find. So their options are not compared here, only the switches. `idlejitter` is
//! off for another reason: each collector thread adds its section when it gets there, so with two of them the order of
//! the sections differs from run to run.

use super::*;

// the collectors differ, and so their options
const STORED: &str = if cfg!(target_os = "freebsd") {
    concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/daemon/kept-netdata.freebsd.txt"
    )
} else if cfg!(target_os = "macos") {
    concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/daemon/kept-netdata.macos.txt"
    )
} else {
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/daemon/kept-netdata.txt")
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

/// The configuration of both tests: the defaults, but for what would make the machine show.
fn profile(agent: &Agent) {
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

/// The lines that differ, as `diff` marks them, each with its number, and in netdata.conf its section.
fn difference(stored: &str, found: &str) -> String {
    let (old, new): (Vec<&str>, Vec<&str>) = (stored.lines().collect(), found.lines().collect());
    // how many lines the rests from here on have in common, in their order
    let mut common = vec![vec![0u32; new.len() + 1]; old.len() + 1];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            common[i][j] = match old[i] == new[j] {
                true => common[i + 1][j + 1] + 1,
                false => common[i + 1][j].max(common[i][j + 1]),
            };
        }
    }
    let section = |lines: &[&str], to: usize| {
        let name = lines[..to].iter().rev().find(|l| l.starts_with('['));
        name.copied().unwrap_or("").to_owned()
    };
    let (mut i, mut j, mut said) = (0, 0, String::new());
    while i < old.len() || j < new.len() {
        if i < old.len() && j < new.len() && old[i] == new[j] {
            (i, j) = (i + 1, j + 1);
        } else if j == new.len() || (i < old.len() && common[i + 1][j] >= common[i][j + 1]) {
            said += &format!("- {} line {}: {}\n", section(&old, i), i + 1, old[i]);
            i += 1;
        } else {
            said += &format!("+ {} line {}: {}\n", section(&new, j), j + 1, new[j]);
            j += 1;
        }
    }
    said
}

#[test]
fn netdata_conf_is_as_stored() {
    let agent = Agent::new();
    profile(&agent);
    let running = agent.start();
    // `timex` reads its options on its own thread: all of them before its first chart
    wait_for("the chart of timex", || {
        let charts = agent.json("/api/v1/charts");
        charts["charts"]["system.clock_sync_state"]
            .is_object()
            .then_some(())
    });
    let dir = agent.dir.path().display().to_string();
    let found = || normalized(&agent.get("/netdata.conf").1, &dir);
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
    assert!(running.stop(Signal::SIGTERM).success());
}

/// Each step of the stop, and below it its parts in the order in which they are told to stop. Those of a step that says
/// `together` stop at the same time; in the others each waits for the one above.
const STOP: &[&str] = &[
    "RefuseWork together", // nothing new begins before anything ends
    "  PromQL",
    "  new children",
    "  functions", // ends the running calls, so nobody waits for a plugin that stops later
    "  commands",
    "Maintenance together",
    "  status file",
    "  unused memory",
    "  log of the alerts",
    "  system info",
    "  obsolete charts",
    "ExportersHealthWeb together",
    "  exporters",
    "  web server",
    "  slow alert rules",
    "  slow alert rules",
    "  alert rules", // told to end here, waited for in Metadata: what it stores must not hold up the steps between
    "  health",      // as the alert rules
    "CollectorsStreaming",
    "  streams to parents", // before the collectors, whose charts have to stay at the parents
    "  profile plugin",
    "  profile plugin",
    "  plugins",
    "  collectors",
    "  statsd charts",
    "  statsd",
    "  children", // after the collectors (head of parts/streaming.rs, which gives no reason)
    "Replication",
    "  replication",
    "MachineLearning",
    "  detection", // detection and the reader before the workers, which store the models that wait
    "  models",
    "  training",
    "Contexts", // after collection has stopped
    "  retention of contexts",
    "  retention of contexts",
    "  contexts",
    "  changes of the contexts", // one more look, which stores what the end of collection changed
    "CloudSync",                 // ends what tells of nodes; the goodbye to Cloud is the step after
    "  alerts for Cloud",
    "  nodes for Cloud",
    "CloudConnection",
    "  connection to Cloud",
    "Workers",
    "  pulse",                   // late, so that it sees what the others do
    "  metadata",                // the look of each second; then the last one below
    "  changes of the metadata", // collection has ended: the last changes begin now, while the storage writes
    "  saved configurations", // after all who change them: the disk may still have to take the last ones
    "MainThreads",
    "  notification methods",
    "HostCollection",
    "  collection of the hosts", // closes all metrics before the engine closes
    "Storage",
    "  dbengine", // stores the open pages: nothing may collect any more
    "Metadata",
    "  alert rules",
    "  health",
    "  last events of the alerts", // what others did to the alerts after the thread of health ended
    "  last changes of the metadata", // they are all submitted before the writer stops
    "  metadata",                  // the writer: after everything that submits
    "Databases",                   // after their writers
    "  ml.db",
    "  databases",
    "PidFile",
    "  pid file",
];

#[test]
fn the_stop_is_in_the_stored_order() {
    let agent = Agent::new();
    profile(&agent);
    // all parts that a setting can switch on
    agent.configure(
        "[plugins]\n profile = yes\n[plugin:profile]\n number of charts = 1\n seconds to backfill = 0\n\
         [ml]\n enabled = yes\n[logs]\n level = debug\n",
    );
    agent.program("alarm-notify.sh", "exit 0");
    fs::write(
        agent.at("etc/exporting.conf"),
        "[exporting:global]\n enabled = yes\n[graphite:nobody]\n enabled = yes\n destination = 127.0.0.1:1\n",
    )
    .unwrap();
    assert!(agent.start().stop(Signal::SIGTERM).success());

    let log = agent.log();
    let found: Vec<String> = log
        .lines()
        .filter_map(|line| {
            let said = line.split_once("msg=\"stopping ")?.1.trim_end_matches('"');
            said.strip_prefix("step ")
                .map(str::to_owned)
                .or_else(|| Some(format!("  {}", said.strip_prefix("part ")?)))
        })
        .collect();
    let differs = difference(&STOP.join("\n"), &found.join("\n"));
    assert!(
        differs.is_empty(),
        "the order of the stop changed (- STOP, + of this daemon). If that is meant, change STOP, with the reason of \
         the new order.\n{differs}"
    );
}
