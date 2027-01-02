// SPDX-License-Identifier: GPL-3.0-or-later
//! The environment that the daemon gives to its programs.

use std::fs;

use crate::agent::Agent;

#[test]
fn plugins_learn_about_the_daemon_from_their_environment() {
    let agent = Agent::new();
    let running = agent.start();
    // `system-info.sh` has written it
    let environment = agent.text("environment");
    for line in [
        format!("NETDATA_REGISTRY_UNIQUE_ID={}", agent.guid()),
        format!("NETDATA_LIB_DIR={}", agent.at("lib").display()),
        "NETDATA_HOSTNAME=tester".to_owned(),
        "LC_ALL=C".to_owned(),
    ] {
        assert!(
            environment.lines().any(|l| l == line),
            "{line}\n{environment}"
        );
    }

    // collectors look for this one in the environment of the daemon, which this child has as it is
    let invocation = environment
        .lines()
        .find(|l| l.starts_with("NETDATA_INVOCATION_ID="))
        .unwrap();
    if cfg!(target_os = "linux") {
        let pid = running.pid();
        let children = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap();
        let inherited = children.split_whitespace().any(|child| {
            fs::read(format!("/proc/{child}/environ"))
                .is_ok_and(|e| e.split(|b| *b == 0).any(|v| v == invocation.as_bytes()))
        });
        assert!(
            inherited,
            "{invocation} is not in the children '{children}'"
        );
    }
    running.stop();
}

/// The helpers of the collectors for traffic control and containers.
#[cfg(target_os = "linux")]
#[test]
fn helpers_of_collectors_have_the_environment_of_plugins() {
    use std::collections::BTreeSet;

    use nd_test::wait_for;

    let agent = Agent::new();
    let dump = |name: &str| {
        let file = agent.at(name).display().to_string();
        format!("env > '{file}.new' && mv '{file}.new' '{file}'\nsleep 60")
    };
    agent.program("test.plugin", &dump("of-plugin"));
    agent.program("tc-qos-helper.sh", &dump("of-tc"));
    let running = agent.start();
    let [plugin, tc] = ["of-plugin", "of-tc"].map(|file| {
        wait_for("the script", || {
            let text = agent.text(file);
            let names = text.lines().filter_map(|line| line.split_once('='));
            let names = names.map(|(name, _)| name.to_owned());
            let names: BTreeSet<_> = names.filter(|n| n.starts_with("NETDATA_")).collect();
            (!names.is_empty()).then_some(names)
        })
    });
    for name in ["NETDATA_USER_CONFIG_DIR", "NETDATA_CGROUP_NAME_TIMEOUT_MS"] {
        assert!(plugin.contains(name), "{name}: {plugin:?}");
    }
    let missing: Vec<_> = plugin.difference(&tc).collect();
    assert!(missing.is_empty(), "{missing:?}");
    running.stop();
}
