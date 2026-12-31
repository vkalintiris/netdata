// SPDX-License-Identifier: GPL-3.0-or-later
//! What the cgroup of a process says about it: which container, service or user it belongs to, and what that is called.
//!
//! `apps.plugin` and `network-viewer.plugin` show the same process, so both follow these rules. `classify` decides what
//! kind of thing the cgroup is, `labels` reads names out of the labels of containers and pods.
//!
//! The words here are read by dashboards, and names become the identity of actors in topologies: change none.

#![forbid(unsafe_code)]

mod classify;
mod labels;

pub use classify::Unit;
use classify::{Class, classify, names_a_container, user_of_session};
use labels::Names;

/// What is known of the cgroup of a process. `S` is any kind of text.
#[derive(Clone, Copy, Debug)]
pub struct Cgroup<'a, S> {
    pub status: Status,
    pub orchestrator: Orchestrator,
    /// Empty when it is not known. It starts with `/..` when the reader is in a cgroup namespace of its own.
    pub path: &'a str,
    /// The name that Netdata gives to the cgroup, such as that of the container.
    pub name: &'a str,
    pub labels: &'a [(S, S)],
}

/// How much is known of a cgroup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Known,
    /// The root: the process is in no group.
    HostRoot,
    /// It will not become known.
    UnknownPermanent,
    /// It is new; ask again.
    RetryLater,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Known => "known",
            Self::HostRoot => "host_root",
            Self::UnknownPermanent => "unknown_permanent",
            Self::RetryLater => "retry_later",
        }
    }
}

/// Who made the cgroup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Orchestrator {
    Unknown,
    Systemd,
    Docker,
    Kubernetes,
    Kvm,
    Lxc,
    Podman,
    Nspawn,
}

impl Orchestrator {
    /// By its number in the protocol of the lookup services, `ORCHESTRATOR_*` of the crate `netipc`.
    pub fn of_protocol(number: u16) -> Self {
        match number {
            1 => Self::Systemd,
            2 => Self::Docker,
            3 => Self::Kubernetes,
            4 => Self::Kvm,
            5 => Self::Lxc,
            6 => Self::Podman,
            7 => Self::Nspawn,
            _ => Self::Unknown,
        }
    }
}

/// What the cgroup is called.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Called<'a> {
    /// It is the session of this user.
    User(u32),
    Unit(&'a str),
    Container(&'a str),
    /// It will have a name later.
    Pending,
    /// It has none. The process stands for itself.
    Process,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// The processes of a user session are one group, whatever units they are in.
    pub user_sessions: bool,
}

/// What a cgroup says. Empty texts are not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Description<'a> {
    pub orchestrator: &'static str,
    pub actor_type: &'static str,
    pub actor_kind: &'static str,
    pub unit: &'a str,
    pub unit_kind: &'static str,
    pub pod: &'a str,
    pub namespace: &'a str,
    pub workload: &'a str,
    pub image: &'a str,
    /// The name of the container in any runtime.
    pub container: &'a str,
    pub called: Called<'a>,
}

impl Description<'_> {
    /// Of a process whose cgroup is not known.
    pub const UNKNOWN: Self = Self::new(Class::PROCESS);

    const fn new(class: Class) -> Self {
        Self {
            orchestrator: class.orchestrator,
            actor_type: class.actor_type,
            actor_kind: class.actor_kind,
            unit: "",
            unit_kind: "",
            pod: "",
            namespace: "",
            workload: "",
            image: "",
            container: "",
            called: Called::Process,
        }
    }
}

impl<'a, S: AsRef<str>> Cgroup<'a, S> {
    /// The value of a label that is there and not empty.
    fn label(&self, name: &str) -> Option<&'a str> {
        let (_, value) = self.labels.iter().find(|(key, _)| key.as_ref() == name)?;
        Some(value.as_ref()).filter(|value| !value.is_empty())
    }

    pub fn describe(&self, options: Options) -> Description<'a> {
        let unit = Unit::of(self.path);
        let user = user_of_session(self.path)
            .filter(|_| options.user_sessions && !names_a_container(self));
        let class = match user {
            Some(_) => Class::USER,
            None => classify(self, unit),
        };
        let mut found = Description::new(class);
        if let Some(unit) = unit {
            found.unit = unit.name;
            found.unit_kind = unit.kind;
        }
        if self.status == Status::Known {
            let names = Names::of(self);
            found.pod = names.pod;
            found.namespace = names.namespace;
            found.workload = names.workload;
            found.image = names.image;
            found.container = names.container;
        }
        found.called = match (user, unit) {
            (Some(user), _) => Called::User(user),
            (None, Some(unit)) if class.is_systemd_unit() => Called::Unit(unit.name),
            _ if !found.container.is_empty() => Called::Container(found.container),
            _ if self.status == Status::RetryLater => Called::Pending,
            _ => Called::Process,
        };
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSIONS: Options = Options {
        user_sessions: true,
    };

    fn cgroup<'a>(
        status: Status,
        orchestrator: Orchestrator,
        path: &'a str,
        name: &'a str,
    ) -> Cgroup<'a, &'static str> {
        Cgroup {
            status,
            orchestrator,
            path,
            name,
            labels: &[],
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn orchestrators_have_the_numbers_of_the_protocol() {
        use netipc::protocol::*;
        for (number, orchestrator) in [
            (ORCHESTRATOR_UNKNOWN, Orchestrator::Unknown),
            (ORCHESTRATOR_SYSTEMD, Orchestrator::Systemd),
            (ORCHESTRATOR_DOCKER, Orchestrator::Docker),
            (ORCHESTRATOR_K8S, Orchestrator::Kubernetes),
            (ORCHESTRATOR_KVM, Orchestrator::Kvm),
            (ORCHESTRATOR_LXC, Orchestrator::Lxc),
            (ORCHESTRATOR_PODMAN, Orchestrator::Podman),
            (ORCHESTRATOR_NSPAWN, Orchestrator::Nspawn),
        ] {
            assert_eq!(Orchestrator::of_protocol(number), orchestrator);
        }
    }

    #[test]
    fn containers_and_services_have_their_names() {
        use Orchestrator::*;
        let scope = "/system.slice/docker-01.scope";
        let service = "/system.slice/ssh.service";
        for (status, orchestrator, path, name, called) in [
            (
                Status::Known,
                Docker,
                scope,
                "web",
                Called::Container("web"),
            ),
            (
                Status::Known,
                Systemd,
                service,
                "ssh",
                Called::Unit("ssh.service"),
            ),
            (Status::Known, Unknown, "/x", "", Called::Process),
            (
                Status::RetryLater,
                Unknown,
                "/docker/1",
                "",
                Called::Pending,
            ),
            (
                Status::UnknownPermanent,
                Unknown,
                "/docker/1",
                "",
                Called::Process,
            ),
            (Status::HostRoot, Unknown, "/", "", Called::Process),
        ] {
            let found = cgroup(status, orchestrator, path, name).describe(SESSIONS);
            assert_eq!(found.called, called, "{path}");
        }
    }

    #[test]
    fn sessions_are_those_of_a_user() {
        let path = "/user.slice/user-1000.slice/session-2.scope";
        for status in [
            Status::Known,
            Status::RetryLater,
            Status::UnknownPermanent,
            Status::HostRoot,
        ] {
            let session = cgroup(status, Orchestrator::Systemd, path, "session-2");
            let found = session.describe(SESSIONS);
            assert_eq!(
                (found.actor_type, found.called),
                ("user", Called::User(1000))
            );
            assert_eq!(found.unit, "session-2.scope");
            // who does not ask for them gets the unit
            let found = session.describe(Options::default());
            assert_eq!(found.called, Called::Unit("session-2.scope"));
        }
        // a container without root lives there too
        let podman = cgroup(Status::Known, Orchestrator::Podman, path, "web");
        assert_eq!(podman.describe(SESSIONS).called, Called::Container("web"));
    }
}
