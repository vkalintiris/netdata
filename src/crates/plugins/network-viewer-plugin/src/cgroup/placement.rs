// SPDX-License-Identifier: GPL-3.0-or-later
//! The fields that tables and topologies show about where a process runs.

use nd_text::fields::FieldOptions;

use super::{
    Cgroup, Status,
    classify::{Class, Unit, classify, names_a_container, user_of_session},
    labels::Names,
};
use crate::{
    names::Users,
    table::{HIDDEN, VISIBLE},
};

/// Where a process runs. Fields that are empty are not known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    pub cgroup_status: &'static str,
    pub cgroup_path: String,
    pub cgroup_name: String,
    /// What to call the group: a container, a service, a user, or else the process itself. Never empty.
    pub container_name: String,
    pub orchestrator: &'static str,
    pub pod: String,
    pub namespace: String,
    pub workload: String,
    /// The name of the container in any runtime, not only in Docker: the field kept its first name.
    pub docker_container_name: String,
    pub image: String,
    pub unit_name: String,
    pub unit_kind: &'static str,
    pub actor_kind: &'static str,
    /// The type of the actor when a topology groups by [`Placement::container_name`].
    pub actor_type: &'static str,
}

/// One field of a [`Placement`], for tables and topologies.
pub struct PlacementField {
    /// Its name in topologies.
    pub id: &'static str,
    /// Its name in tables, and how they show it.
    pub column: &'static str,
    pub name: &'static str,
    pub options: FieldOptions,
    /// Empty when it is not known.
    pub get: fn(&Placement) -> &str,
}

const fn field(
    id: &'static str,
    column: &'static str,
    name: &'static str,
    options: FieldOptions,
    get: fn(&Placement) -> &str,
) -> PlacementField {
    PlacementField {
        id,
        column,
        name,
        options,
        get,
    }
}

const HIDDEN_WIDE: FieldOptions = FieldOptions {
    full_width: true,
    ..HIDDEN
};

/// All fields. Tables, topologies, their labels and what a person can search by are made of this list.
#[rustfmt::skip]
pub static FIELDS: [PlacementField; 13] = [
    field("cgroup_status", "CgroupStatus", "Cgroup Status", HIDDEN, |it| it.cgroup_status),
    field("cgroup_path", "CgroupPath", "Cgroup Path", HIDDEN_WIDE, |it| &it.cgroup_path),
    field("cgroup_name", "CgroupName", "Cgroup Name", HIDDEN, |it| &it.cgroup_name),
    field("container_name", "ContainerName", "Container / Service Name", VISIBLE, |it| &it.container_name),
    field("orchestrator", "Orchestrator", "Orchestrator", VISIBLE, |it| it.orchestrator),
    field("k8s_pod_name", "K8sPodName", "Kubernetes Pod", HIDDEN, |it| &it.pod),
    field("k8s_namespace", "K8sNamespace", "Kubernetes Namespace", HIDDEN, |it| &it.namespace),
    field("k8s_workload", "K8sWorkload", "Kubernetes Workload", HIDDEN, |it| &it.workload),
    field("docker_container_name", "DockerContainerName", "Container Name", HIDDEN, |it| &it.docker_container_name),
    field("docker_image", "DockerImage", "Container Image", HIDDEN_WIDE, |it| &it.image),
    field("systemd_unit_name", "SystemdUnitName", "Systemd Unit", HIDDEN, |it| &it.unit_name),
    field("systemd_unit_kind", "SystemdUnitKind", "Systemd Unit Kind", HIDDEN, |it| it.unit_kind),
    field("actor_kind", "ActorKind", "Actor Kind", HIDDEN, |it| it.actor_kind),
];

impl Placement {
    /// Of a process that is known by its name only.
    fn unknown(process: &str) -> Self {
        Self {
            cgroup_status: "unknown",
            cgroup_path: String::new(),
            cgroup_name: String::new(),
            container_name: process.into(),
            orchestrator: Class::PROCESS.orchestrator,
            pod: String::new(),
            namespace: String::new(),
            workload: String::new(),
            docker_container_name: String::new(),
            image: String::new(),
            unit_name: String::new(),
            unit_kind: "",
            actor_kind: Class::PROCESS.actor_kind,
            actor_type: Class::PROCESS.actor_type,
        }
    }

    /// `process` is the name to show for the process, and `uid` its user.
    pub fn of(process: &str, uid: Option<u32>, cgroup: Option<&Cgroup>, users: &Users) -> Self {
        let mut found = Self::unknown(process);
        let Some(cgroup) = cgroup else { return found };
        found.cgroup_status = cgroup.status.as_str();
        found.cgroup_path = cgroup.path.clone();
        found.cgroup_name = cgroup.name.clone();
        if cgroup.status == Status::RetryLater && cgroup.path.is_empty() {
            return found;
        }

        let unit = Unit::of(&cgroup.path);
        if let Some(unit) = unit {
            found.unit_name = unit.name.into();
            found.unit_kind = unit.kind;
        }
        let user = user_of_session(&cgroup.path)
            .filter(|_| !names_a_container(cgroup))
            .map(|of_path| users.name(uid.unwrap_or(of_path)));
        let class = match user {
            Some(_) => Class::USER,
            None => classify(cgroup, unit),
        };
        found.orchestrator = class.orchestrator;
        found.actor_type = class.actor_type;
        found.actor_kind = class.actor_kind;

        if cgroup.status == Status::Known {
            let names = Names::of(cgroup);
            found.pod = names.pod;
            found.namespace = names.namespace;
            found.workload = names.workload;
            found.image = names.image;
            found.docker_container_name = names.container;
        }
        let name = match (user, unit) {
            (Some(user), _) => Some(user.to_string()),
            (None, Some(unit)) if class.is_systemd_unit() => Some(unit.name.into()),
            _ => Some(found.docker_container_name.clone()).filter(|name| !name.is_empty()),
        };
        if let Some(name) = name {
            found.container_name = name;
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::super::Orchestrator;
    use super::*;

    fn placement(uid: Option<u32>, cgroup: &Cgroup) -> Placement {
        Placement::of(
            "proc",
            uid,
            Some(cgroup),
            &Users::of(&[(1000, "someone"), (1001, "other")]),
        )
    }

    fn cgroup(status: Status, orchestrator: Orchestrator, path: &str, name: &str) -> Cgroup {
        Cgroup {
            status,
            orchestrator,
            path: path.into(),
            name: name.into(),
            labels: Vec::new(),
        }
    }

    /// The type, the kind and the name that a cgroup gives to an actor.
    fn actor(uid: Option<u32>, cgroup: &Cgroup) -> (&'static str, &'static str, String) {
        let found = placement(uid, cgroup);
        (found.actor_type, found.actor_kind, found.container_name)
    }

    #[test]
    fn without_a_cgroup_the_process_stands_for_itself() {
        let found = Placement::of("proc", Some(1000), None, &Users::of(&[]));
        assert_eq!(
            (
                found.actor_type,
                found.cgroup_status,
                &*found.container_name
            ),
            ("process_group", "unknown", "proc")
        );
        // a new cgroup without a path is not more than that
        let new = cgroup(Status::RetryLater, Orchestrator::Unknown, "", "");
        assert_eq!(
            actor(None, &new),
            ("process_group", "process", "proc".into())
        );
        assert_eq!(placement(None, &new).cgroup_status, "retry_later");
    }

    #[test]
    fn containers_and_services_have_their_names() {
        let docker = cgroup(
            Status::Known,
            Orchestrator::Docker,
            "/system.slice/docker-01.scope",
            "web",
        );
        assert_eq!(
            actor(Some(1000), &docker),
            ("docker_container", "docker_container", "web".into())
        );
        let service = cgroup(
            Status::Known,
            Orchestrator::Systemd,
            "/system.slice/ssh.service",
            "ssh",
        );
        assert_eq!(
            actor(Some(0), &service),
            ("systemd_service", "service", "ssh.service".into())
        );
        let nameless = cgroup(Status::Known, Orchestrator::Unknown, "/x", "");
        assert_eq!(
            actor(None, &nameless),
            ("container", "unknown_container", "proc".into())
        );
    }

    #[test]
    fn sessions_have_the_name_of_the_user() {
        let path = "/user.slice/user-1000.slice/session-2.scope";
        for status in [
            Status::Known,
            Status::RetryLater,
            Status::UnknownPermanent,
            Status::HostRoot,
        ] {
            let session = cgroup(status, Orchestrator::Systemd, path, "session-2");
            assert_eq!(actor(None, &session), ("user", "user", "someone".into()));
            assert_eq!(
                actor(Some(1001), &session),
                ("user", "user", "other".into())
            );
            assert_eq!(placement(None, &session).unit_name, "session-2.scope");
        }
        // a container without root lives there too
        let podman = cgroup(Status::Known, Orchestrator::Podman, path, "web");
        assert_eq!(
            actor(None, &podman),
            ("podman_container", "podman_container", "web".into())
        );
    }

    #[test]
    fn a_path_from_outside_of_the_namespace_waits_for_its_name() {
        let relative = cgroup(
            Status::RetryLater,
            Orchestrator::Unknown,
            "/../cri-containerd-01.scope",
            "",
        );
        assert_eq!(
            actor(None, &relative),
            ("container", "pending", "proc".into())
        );
    }
}
