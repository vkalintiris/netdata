// SPDX-License-Identifier: GPL-3.0-or-later
//! What kind of thing a cgroup is: a container, a virtual machine, a unit of systemd, or just processes.

use netipc::protocol::{
    ORCHESTRATOR_DOCKER, ORCHESTRATOR_K8S, ORCHESTRATOR_KVM, ORCHESTRATOR_LXC, ORCHESTRATOR_NSPAWN,
    ORCHESTRATOR_PODMAN, ORCHESTRATOR_SYSTEMD,
};

/// What is known of a cgroup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Knowledge {
    /// The daemon named it, and said what runs it.
    Known(u16),
    /// It is that of the whole host.
    HostRoot,
    Never,
    Later,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    /// What runs it.
    pub orchestrator: &'static str,
    pub actor_kind: &'static str,
    pub actor_type: &'static str,
}

const fn kind(
    orchestrator: &'static str,
    actor_kind: &'static str,
    actor_type: &'static str,
) -> Kind {
    Kind {
        orchestrator,
        actor_kind,
        actor_type,
    }
}

/// The suffixes of units, the kind that each is, and its type.
const UNITS: [(&str, &str, &str); 10] = [
    (".service", "service", "systemd_service"),
    (".scope", "scope", "systemd_scope"),
    (".slice", "slice", "systemd_slice"),
    (".socket", "socket", "systemd_socket"),
    (".target", "target", "systemd_target"),
    (".timer", "timer", "systemd_timer"),
    (".mount", "mount", "systemd_mount"),
    (".path", "path", "systemd_path"),
    (".swap", "swap", "systemd_swap"),
    (".device", "device", "systemd_device"),
];

/// A unit of systemd.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unit<'a> {
    pub name: &'a str,
    pub kind: &'static str,
    actor_type: &'static str,
}

/// The innermost unit of a path.
pub fn unit(path: &str) -> Option<Unit<'_>> {
    path.rsplit('/').map(str::trim).find_map(|name| {
        let (_, kind, actor_type) = UNITS.iter().find(|(suffix, ..)| name.ends_with(suffix))?;
        Some(Unit {
            name,
            kind,
            actor_type,
        })
    })
}

/// The path leads out of the cgroup namespace that we are in, so that it does not tell what is inside.
fn is_outside(path: &str) -> bool {
    path.trim_start_matches('/').split('/').next() == Some("..")
}

fn of_orchestrator(orchestrator: u16) -> Kind {
    match orchestrator {
        ORCHESTRATOR_DOCKER => kind("docker", "docker_container", "docker_container"),
        ORCHESTRATOR_K8S => kind("k8s", "k8s_container", "k8s_container"),
        ORCHESTRATOR_KVM => kind("kvm", "vm", "vm"),
        ORCHESTRATOR_LXC => kind("lxc", "lxc_container", "lxc_container"),
        ORCHESTRATOR_PODMAN => kind("podman", "podman_container", "podman_container"),
        ORCHESTRATOR_NSPAWN => kind("nspawn", "nspawn_container", "nspawn_container"),
        ORCHESTRATOR_SYSTEMD => kind("systemd", "systemd_unit", "systemd_unit"),
        _ => kind("unknown", "unknown_container", "container"),
    }
}

pub fn classify(knowledge: Knowledge, path: &str) -> Kind {
    let known = matches!(knowledge, Knowledge::Known(_));
    if let Knowledge::Known(orchestrator) = knowledge {
        let kind = of_orchestrator(orchestrator);
        if !matches!(kind.orchestrator, "systemd" | "unknown") {
            return kind;
        }
    }
    if let Some(unit) = unit(path).filter(|_| known || !is_outside(path)) {
        return kind("systemd", unit.kind, unit.actor_type);
    }
    match knowledge {
        Knowledge::Known(orchestrator) => of_orchestrator(orchestrator),
        Knowledge::HostRoot => kind("host_root", "process", "process_group"),
        Knowledge::Never => kind("unknown", "process", "process_group"),
        Knowledge::Later => kind("unknown", "pending", "container"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POD: &str =
        "/../../kubepods.slice/kubepods-besteffort.slice/podabc/cri-containerd-0123.scope";

    #[test]
    fn the_innermost_unit_counts() {
        let path = "/user.slice/user-1001.slice/user@1001.service/app.slice/code.scope";
        let found = unit(path).unwrap();
        assert_eq!((found.name, found.kind), ("code.scope", "scope"));
        assert_eq!(
            unit("/system.slice/a.service/workers").unwrap().name,
            "a.service"
        );
        assert_eq!(unit("/docker/0123"), None);
    }

    #[test]
    fn a_path_out_of_the_namespace_is_no_unit_before_it_is_known() {
        assert_eq!(
            classify(Knowledge::Later, POD),
            kind("unknown", "pending", "container")
        );
        assert_eq!(classify(Knowledge::Never, POD).actor_type, "process_group");
        assert_eq!(
            classify(Knowledge::Known(0), POD).actor_type,
            "systemd_scope"
        );
        for (path, outside) in [
            ("/../foo", true),
            ("../../foo", true),
            ("/..", true),
            ("/foo/../bar", false),
            ("/..../foo", false),
            ("/foo", false),
            ("/", false),
        ] {
            assert_eq!(is_outside(path), outside, "{path}");
        }
    }

    #[test]
    fn a_container_is_what_the_daemon_says() {
        let docker = classify(
            Knowledge::Known(ORCHESTRATOR_DOCKER),
            "/system.slice/docker-1.scope",
        );
        assert_eq!(
            docker,
            kind("docker", "docker_container", "docker_container")
        );
        assert_eq!(
            classify(Knowledge::Known(ORCHESTRATOR_KVM), "/x").actor_kind,
            "vm"
        );
        assert_eq!(
            classify(Knowledge::Known(0), "/x"),
            kind("unknown", "unknown_container", "container")
        );
        let unit = classify(
            Knowledge::Known(ORCHESTRATOR_SYSTEMD),
            "/system.slice/a.service",
        );
        assert_eq!(unit, kind("systemd", "service", "systemd_service"));
        assert_eq!(
            classify(Knowledge::Known(ORCHESTRATOR_SYSTEMD), "/x").actor_kind,
            "systemd_unit"
        );
    }

    #[test]
    fn a_unit_is_known_without_the_daemon() {
        assert_eq!(
            classify(Knowledge::Later, "/system.slice/a.service").actor_kind,
            "service"
        );
        assert_eq!(
            classify(Knowledge::HostRoot, "/init.scope").actor_kind,
            "scope"
        );
        assert_eq!(
            classify(Knowledge::HostRoot, "/"),
            kind("host_root", "process", "process_group")
        );
    }
}
