// SPDX-License-Identifier: GPL-3.0-or-later
//! What kind of thing a cgroup is.

use super::{Cgroup, Orchestrator, Status};

/// The kind of an actor. All words are part of the answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Class {
    pub orchestrator: &'static str,
    pub actor_type: &'static str,
    pub actor_kind: &'static str,
}

impl Class {
    const fn new(
        orchestrator: &'static str,
        actor_type: &'static str,
        actor_kind: &'static str,
    ) -> Self {
        Self {
            orchestrator,
            actor_type,
            actor_kind,
        }
    }
    /// The processes of a user session.
    pub const USER: Self = Self::new("systemd", "user", "user");
    /// Nothing is known.
    pub const PROCESS: Self = Self::new("unknown", "process_group", "process");

    pub fn is_systemd_unit(self) -> bool {
        self.actor_type.starts_with("systemd_")
    }
}

/// A unit of systemd, from the path of its cgroup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unit<'a> {
    pub name: &'a str,
    pub kind: &'static str,
    actor_type: &'static str,
}

/// The kinds of units, which are the endings of their names.
const UNIT_KINDS: [(&str, &str); 10] = [
    ("service", "systemd_service"),
    ("scope", "systemd_scope"),
    ("slice", "systemd_slice"),
    ("socket", "systemd_socket"),
    ("target", "systemd_target"),
    ("timer", "systemd_timer"),
    ("mount", "systemd_mount"),
    ("path", "systemd_path"),
    ("swap", "systemd_swap"),
    ("device", "systemd_device"),
];

impl<'a> Unit<'a> {
    /// The innermost unit in the path: a service may have made groups below its own.
    pub fn of(path: &'a str) -> Option<Self> {
        path.rsplit('/').map(str::trim).find_map(|name| {
            let (_, ending) = name.rsplit_once('.')?;
            let (kind, actor_type) = UNIT_KINDS.into_iter().find(|(kind, _)| *kind == ending)?;
            Some(Self {
                name,
                kind,
                actor_type,
            })
        })
    }
}

/// What the cgroup is, by the first rule that fits.
pub(super) fn classify<S>(cgroup: &Cgroup<'_, S>, unit: Option<Unit<'_>>) -> Class {
    let known = cgroup.status == Status::Known;
    if known && let Some(class) = container(cgroup.orchestrator) {
        return class;
    }
    // seen from another cgroup namespace, the scope in the path is that of a container whose name comes later
    if let Some(unit) = unit
        && (known || !is_namespace_relative(cgroup.path))
    {
        return Class::new("systemd", unit.actor_type, unit.kind);
    }
    match cgroup.status {
        Status::HostRoot => Class::new("host_root", "process_group", "process"),
        Status::UnknownPermanent => Class::PROCESS,
        Status::RetryLater => Class::new("unknown", "container", "pending"),
        Status::Known if cgroup.orchestrator == Orchestrator::Systemd => {
            Class::new("systemd", "systemd_unit", "systemd_unit")
        }
        Status::Known => Class::new("unknown", "container", "unknown_container"),
    }
}

fn container(orchestrator: Orchestrator) -> Option<Class> {
    let (name, actor_type) = match orchestrator {
        Orchestrator::Unknown | Orchestrator::Systemd => return None,
        Orchestrator::Docker => ("docker", "docker_container"),
        Orchestrator::Kubernetes => ("k8s", "k8s_container"),
        Orchestrator::Kvm => ("kvm", "vm"),
        Orchestrator::Lxc => ("lxc", "lxc_container"),
        Orchestrator::Podman => ("podman", "podman_container"),
        Orchestrator::Nspawn => ("nspawn", "nspawn_container"),
    };
    Some(Class::new(name, actor_type, actor_type))
}

/// The path goes up from the root of the reader's cgroup namespace.
fn is_namespace_relative(path: &str) -> bool {
    path.split('/').find(|part| !part.is_empty()) == Some("..")
}

/// The cgroup names a container by itself, so that it is not the session of a user even below `user.slice`, where
/// containers without root are.
pub(super) fn names_a_container<S: AsRef<str>>(cgroup: &Cgroup<'_, S>) -> bool {
    cgroup.status == Status::Known
        && (cgroup.label("k8s_container_name").is_some()
            || cgroup.label("container_name").is_some()
            || (container(cgroup.orchestrator).is_some() && !cgroup.name.is_empty()))
}

/// The user whose session a cgroup belongs to, when it is one.
pub(super) fn user_of_session(path: &str) -> Option<u32> {
    let in_slice =
        path.split('/').any(|part| part == "user.slice") || path.contains("user.slice_user-");
    if !in_slice {
        return None;
    }
    ["user-", "user@"]
        .iter()
        .find_map(|before| path.split(before).skip(1).find_map(leading_number))
}

fn leading_number(text: &str) -> Option<u32> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    text.get(..end)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn class(status: Status, orchestrator: Orchestrator, path: &str) -> (&str, &str, &str) {
        let cgroup = Cgroup::<&str> {
            status,
            orchestrator,
            path,
            name: "",
            labels: &[],
        };
        let class = classify(&cgroup, Unit::of(path));
        (class.orchestrator, class.actor_type, class.actor_kind)
    }

    #[test]
    fn units_come_from_the_innermost_name_with_an_ending() {
        let unit = |path| Unit::of(path).map(|unit| (unit.name, unit.kind));
        assert_eq!(
            unit("/system.slice/ssh.service"),
            Some(("ssh.service", "service"))
        );
        assert_eq!(
            unit("/system.slice/big.service/workers/7"),
            Some(("big.service", "service"))
        );
        assert_eq!(
            unit("/system.slice//dev-sda.device/"),
            Some(("dev-sda.device", "device"))
        );
        for other in ["", "/", "/docker/0123", "/a.servicex", "/a.conf"] {
            assert_eq!(unit(other), None, "{other}");
        }
    }

    #[test]
    fn a_known_container_is_one_whatever_its_path_says() {
        use Orchestrator::*;
        let scope = "/system.slice/docker-0123.scope";
        for (orchestrator, expected) in [
            (Docker, ("docker", "docker_container", "docker_container")),
            (Kubernetes, ("k8s", "k8s_container", "k8s_container")),
            (Kvm, ("kvm", "vm", "vm")),
            (Lxc, ("lxc", "lxc_container", "lxc_container")),
            (Podman, ("podman", "podman_container", "podman_container")),
            (Nspawn, ("nspawn", "nspawn_container", "nspawn_container")),
            (Systemd, ("systemd", "systemd_scope", "scope")),
            (Unknown, ("systemd", "systemd_scope", "scope")),
        ] {
            assert_eq!(class(Status::Known, orchestrator, scope), expected);
        }
        assert_eq!(
            class(Status::Known, Systemd, "/init"),
            ("systemd", "systemd_unit", "systemd_unit")
        );
        assert_eq!(
            class(Status::Known, Unknown, "/lost"),
            ("unknown", "container", "unknown_container")
        );
    }

    #[test]
    fn what_is_not_known_is_a_unit_a_process_or_pending() {
        use Orchestrator::Docker;
        let service = "/system.slice/ssh.service";
        for status in [
            Status::HostRoot,
            Status::UnknownPermanent,
            Status::RetryLater,
        ] {
            assert_eq!(
                class(status, Docker, service),
                ("systemd", "systemd_service", "service")
            );
        }
        let relative = "/../cri-containerd-0123.scope";
        assert_eq!(
            class(Status::RetryLater, Docker, relative),
            ("unknown", "container", "pending")
        );
        assert_eq!(
            class(Status::UnknownPermanent, Docker, relative),
            ("unknown", "process_group", "process")
        );
        assert_eq!(
            class(Status::HostRoot, Docker, "/"),
            ("host_root", "process_group", "process")
        );
    }

    #[test]
    fn sessions_name_their_user() {
        for (path, user) in [
            ("/user.slice/user-1000.slice/session-2.scope", Some(1000)),
            (
                "/user.slice/user-1000.slice/user@1001.service/app.slice",
                Some(1000),
            ),
            ("user.slice/user@42.service", Some(42)),
            ("/a/user.slice/user-x/user-7.slice", Some(7)),
            ("user.slice_user-1000.slice_session-2.scope", Some(1000)),
            ("/user.slice", None),
            ("/user.slice/user-99999999999.slice", None),
            ("/system.slice/user-1000.slice", None),
            ("/my-user.slice/user-1000.slice", None),
        ] {
            assert_eq!(user_of_session(path), user, "{path}");
        }
    }
}
