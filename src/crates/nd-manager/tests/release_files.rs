// SPDX-License-Identifier: GPL-3.0-or-later

//! The policy, and the systemd unit that has to allow what the policy gives away.

#![cfg(target_os = "linux")]

use nd_manager::caps::CapSet;
use nd_manager::policy::{Policy, Program, RunAs};

const POLICY: &str = include_str!("../policy.json");
const UNIT: &str = include_str!("../../../../system/systemd/netdata.service.nd-manager.in");

fn policy() -> Policy {
    Policy::from_json(POLICY).unwrap()
}

fn setting(name: &str) -> impl Iterator<Item = &str> {
    let values = UNIT
        .lines()
        .filter_map(move |l| l.strip_prefix(name)?.strip_prefix('='));
    values.flat_map(str::split_whitespace)
}

fn seconds(name: &str) -> u32 {
    setting(name).next().unwrap().parse().unwrap()
}

#[test]
fn the_unit_allows_what_the_policy_gives() {
    let names: Vec<String> = setting("CapabilityBoundingSet")
        .map(|name| name.strip_prefix("CAP_").unwrap().to_lowercase())
        .collect();
    let allowed = CapSet::from_names(&names).unwrap();
    let mut needed = CapSet::from_names(&["kill", "setgid", "setuid", "setpcap"]).unwrap();
    let (from_source, all): (Vec<_>, Vec<_>) = policy()
        .programs
        .into_values()
        .partition(|p| p.only_from_source);
    for program in all {
        needed = needed.union(program.all_capabilities());
    }
    let missing = needed.difference(allowed);
    assert!(missing.is_empty(), "the unit lacks {missing}");
    // For the setuid programs of alert notifications.
    let others = CapSet::from_names(&["chown", "fowner"]).unwrap();
    let unused = allowed.difference(needed).difference(others);
    assert!(unused.is_empty(), "no program needs {unused}");
    // The unit of an installation from source gets more from NetdataManager.cmake, if it has xenstat.plugin.
    let more = from_source.iter().fold(CapSet::EMPTY, |all, p| {
        all.union(p.all_capabilities().difference(allowed))
    });
    assert_eq!(more, CapSet::from_names(&["ipc_lock"]).unwrap());
}

#[test]
fn the_unit_waits_for_the_manager() {
    let programs = policy().programs;
    let slowest = programs
        .values()
        .filter_map(|p| p.stop_seconds)
        .max()
        .unwrap();
    // The Agent had 150 seconds before there was a manager. That one also waits 5 seconds each for killed programs and
    // for orphans.
    assert!(seconds("TimeoutStopSec") > 150 + slowest + 10);
    // Only the manager may get the signal, because it stops the others in order.
    assert!(setting("KillMode").eq(["mixed"]));
    // The manager would ignore it.
    assert_eq!(programs["netdata"].stop_seconds, None);
}

#[test]
fn the_unit_replaces_a_frozen_manager() {
    assert!(setting("Type").eq(["notify"]));
    assert!((1..=300).contains(&seconds("WatchdogSec")));
    assert!(setting("Restart").eq(["on-failure"]));
}

#[test]
fn few_programs_are_powerful() {
    let policy = policy();
    let names = |wanted: &dyn Fn(&Program) -> bool| -> Vec<&str> {
        let found = policy.programs.iter().filter(|(_, p)| wanted(p));
        found.map(|(name, _)| name.as_str()).collect()
    };
    let having = |names: &[&str]| {
        let wanted = CapSet::from_names(names).unwrap();
        move |p: &Program| !p.all_capabilities().intersection(wanted).is_empty()
    };
    // These are as good as root, whatever the user.
    assert_eq!(
        names(&having(&["sys_admin", "sys_module", "setfcap"])),
        [
            "cgroup-network",
            "ebpf-dev.plugin",
            "ebpf-go.plugin",
            "ebpf.plugin",
            "ndsudo",
            "network-viewer.plugin",
            "perf.plugin"
        ]
    );
    assert_eq!(names(&having(&["setuid", "setgid"])), ["ndsudo"]);
    assert_eq!(names(&|p| !p.no_new_privs), ["go.d.plugin", "netdata"]);
    assert_eq!(
        names(&|p| p.user == RunAs::Root),
        ["cgroup-network", "xenstat.plugin"]
    );
    assert_eq!(
        names(&|p| p.user == RunAs::Setuid),
        ["ebpf-go.plugin", "ebpf.plugin", "ndsudo"]
    );
}

/// The file capabilities, and the setuid bit, that they have in an installation from source without nd-manager.
#[test]
fn programs_that_no_release_has() {
    let policy = policy();
    let programs = policy.programs.iter().filter(|(_, p)| p.only_from_source);
    let found: Vec<_> = programs
        .map(|(name, p)| {
            let (required, optional) = (p.capabilities, p.optional_capabilities);
            assert!(p.first_of.is_empty() && p.no_new_privs && p.may_start.is_empty());
            assert!(policy.programs["netdata"].may_start.contains(name));
            (
                name.as_str(),
                p.user,
                required.to_string(),
                optional.to_string(),
            )
        })
        .collect();
    let expected = [
        ("ebpf-dev.plugin", RunAs::Netdata, "sys_admin", "net_raw"),
        ("xenstat.plugin", RunAs::Root, "", "dac_override, ipc_lock"),
    ]
    .map(|(name, user, required, optional)| (name, user, required.into(), optional.into()));
    assert_eq!(found, expected);
}

/// It talks to the network and runs what users wrote, so it has nothing but the ports it listens on.
#[test]
fn the_agent_has_no_access_to_the_system() {
    let agent = policy().programs["netdata"].all_capabilities();
    assert_eq!(agent, CapSet::from_names(&["net_bind_service"]).unwrap());
}

/// Whoever may start `ndsudo` runs commands as root.
#[test]
fn ndsudo_is_for_one_caller() {
    let policy = policy();
    let callers = policy.programs.iter();
    let callers: Vec<_> = callers
        .filter(|(_, p)| p.may_start.contains("ndsudo"))
        .collect();
    assert_eq!(callers.len(), 1);
    assert_eq!(callers[0].0, "go.d.plugin");
    // One call for each disk or volume: a lower limit loses metrics on large systems.
    assert!(policy.programs["ndsudo"].max_running >= callers[0].1.max_children);
}

/// They cannot choose what a program with more privileges reads, writes or runs. See what reads a variable before adding
/// it here.
#[test]
fn callers_set_only_harmless_variables() {
    let policy = policy();
    let of_programs = policy.programs.values().flat_map(|p| &p.caller_env);
    for name in policy.caller_env.iter().chain(of_programs) {
        let about_logs = name.starts_with("NETDATA_LOG_") || name.starts_with("NETDATA_ERRORS_");
        let others = [
            // Only switches a part of apps.plugin on or off.
            "NETDATA_APPS_JVM",
            "NETDATA_HOSTNAME",
            "NETDATA_INTERNALS_MONITORING",
            "NETDATA_INVOCATION_ID",
            "NETDATA_REGISTRY_UNIQUE_ID",
            "NETDATA_SYSLOG_FACILITY",
        ];
        assert!(about_logs || others.contains(&name.as_str()), "{name}");
    }
}

/// The Agent asks for what it is told it may start. An entry nobody may start would hide a mistake.
#[test]
fn every_program_has_a_caller() {
    let policy = policy();
    for name in policy.programs.keys().filter(|name| *name != "netdata") {
        let callers = policy.programs.values();
        assert!(
            callers.into_iter().any(|p| p.may_start.contains(name)),
            "{name}"
        );
    }
}

/// Docker gives a container `dac_override` alone, which is enough to read everything.
#[test]
fn reading_has_a_substitute() {
    let set = |names: &[&str]| CapSet::from_names(names).unwrap();
    let everything = policy()
        .programs
        .values()
        .fold(CapSet::EMPTY, |all, p| all.union(p.all_capabilities()));
    let (reading, substitute) = (set(&["dac_read_search"]), set(&["dac_override"]));
    for (name, program) in policy().programs {
        let granted = program.granted(everything).unwrap();
        if !granted.intersection(reading).is_empty() {
            let instead = program.granted(everything.difference(reading)).unwrap();
            assert_eq!(instead.intersection(substitute), substitute, "{name}");
        }
    }
}

/// Docker gives these, and what users add for the plugins: sys_ptrace and sys_admin. Programs that work there as setuid
/// files must still start.
#[test]
fn programs_start_in_a_container() {
    let policy = policy();
    let usual =
        "chown dac_override fowner kill net_bind_service net_raw setgid setpcap setuid sys_chroot";
    let fails = |added: &str| -> Vec<&str> {
        let names: Vec<String> = format!("{usual} {added}")
            .split_whitespace()
            .map(String::from)
            .collect();
        let available = CapSet::from_names(&names).unwrap();
        let programs = policy.programs.iter();
        let failing = programs.filter(|(_, p)| p.granted(available).is_err());
        failing.map(|(name, _)| name.as_str()).collect()
    };
    assert_eq!(
        fails(""),
        [
            "ebpf-dev.plugin",
            "ebpf-go.plugin",
            "ebpf.plugin",
            "nfacct.plugin",
            "perf.plugin"
        ]
    );
    assert_eq!(
        fails("sys_ptrace sys_admin"),
        ["ebpf.plugin", "nfacct.plugin"]
    );
}
