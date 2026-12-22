// SPDX-License-Identifier: GPL-3.0-or-later

//! The policy, and the systemd unit that has to allow what the policy gives away.

#![cfg(target_os = "linux")]

use nd_manager::caps::CapSet;
use nd_manager::policy::{Policy, RunAs};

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
    for program in policy().programs.values() {
        needed = needed.union(program.all_capabilities());
    }
    let missing = needed.difference(allowed);
    assert!(missing.is_empty(), "the unit lacks {missing}");
    // For the setuid programs of alert notifications.
    let others = CapSet::from_names(&["chown", "fowner"]).unwrap();
    let unused = allowed.difference(needed).difference(others);
    assert!(unused.is_empty(), "no program needs {unused}");
}

#[test]
fn the_unit_waits_for_the_manager() {
    let policy = policy();
    let agent = policy.programs["netdata"].stop_seconds.unwrap();
    let others = policy
        .programs
        .iter()
        .filter(|(name, _)| *name != "netdata");
    let slowest = others.filter_map(|(_, p)| p.stop_seconds).max().unwrap();
    // The manager also waits 5 seconds each for killed programs and for orphans.
    assert!(seconds("TimeoutStopSec") > agent + slowest + 10);
}

#[test]
fn few_programs_can_gain_privileges_or_have_uid_0() {
    let policy = policy();
    let names = |wanted: fn(&nd_manager::policy::Program) -> bool| -> Vec<&str> {
        let found = policy.programs.iter().filter(|(_, p)| wanted(p));
        found.map(|(name, _)| name.as_str()).collect()
    };
    assert_eq!(names(|p| !p.no_new_privs), ["go.d.plugin", "netdata"]);
    assert_eq!(names(|p| p.user == RunAs::Root), ["cgroup-network"]);
    assert_eq!(
        names(|p| p.user == RunAs::Setuid),
        ["ebpf-go.plugin", "ebpf.plugin", "ndsudo"]
    );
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
