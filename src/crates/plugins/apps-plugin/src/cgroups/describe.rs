// SPDX-License-Identifier: GPL-3.0-or-later
//! What the table of processes shows about the cgroup of a process.

use std::borrow::Cow;

use super::{
    Answer, Cgroups, Container, is_host_root,
    kind::{Kind, Knowledge, classify, unit},
};

/// Empty texts are not known.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Description<'a> {
    pub status: &'static str,
    pub path: &'a str,
    pub name: &'a str,
    /// The best short name: of the unit, the container, the cgroup, or else of the process.
    pub container: &'a str,
    pub orchestrator: &'static str,
    pub pod: &'a str,
    pub namespace: &'a str,
    pub workload: Cow<'a, str>,
    pub container_name: &'a str,
    pub image: &'a str,
    pub unit: &'a str,
    pub unit_kind: &'static str,
    pub actor_kind: &'static str,
    pub actor_type: &'static str,
}

/// `process` is the name of the process.
pub fn describe<'a>(
    cgroups: &'a Cgroups,
    path: Option<&'a str>,
    process: &'a str,
) -> Description<'a> {
    let process = if process.is_empty() {
        "[unknown]"
    } else {
        process
    };
    let Some(path) = path else {
        return Description {
            status: "unknown",
            container: process,
            orchestrator: "unknown",
            actor_kind: "process",
            actor_type: "process_group",
            ..Description::default()
        };
    };

    let answer = cgroups.answer(path);
    let (status, knowledge) = match answer {
        _ if is_host_root(path) => ("host_root", Knowledge::HostRoot),
        Answer::Known(container) => ("known", Knowledge::Known(container.orchestrator)),
        Answer::Never => ("unknown_permanent", Knowledge::Never),
        Answer::Later => ("retry_later", Knowledge::Later),
    };
    let Kind {
        orchestrator,
        actor_kind,
        actor_type,
    } = classify(knowledge, path);
    let unit = unit(path);
    let mut description = Description {
        status,
        path,
        container: process,
        orchestrator,
        unit: unit.map_or("", |unit| unit.name),
        unit_kind: unit.map_or("", |unit| unit.kind),
        actor_kind,
        actor_type,
        ..Description::default()
    };

    if let (Knowledge::Known(_), Answer::Known(container)) = (knowledge, answer) {
        let label = |key| container.label(key).filter(|value| !value.is_empty());
        description.name = &container.name;
        description.pod = label("k8s_pod_name").unwrap_or_default();
        description.namespace = label("k8s_namespace").unwrap_or_default();
        description.workload = workload(container);
        description.image = label("image").unwrap_or_default();
        description.container_name = label("k8s_container_name")
            .or_else(|| label("container_name"))
            .unwrap_or(&container.name);
    }
    if knowledge == Knowledge::HostRoot {
        return description;
    }
    if actor_type.starts_with("systemd_") && !description.unit.is_empty() {
        description.container = description.unit;
    } else if !description.container_name.is_empty() {
        description.container = description.container_name;
    } else if knowledge == Knowledge::Later {
        description.container = "[pending]";
    }
    description
}

/// The end of a name after its last dash.
fn without_suffix(name: &str, is_suffix: fn(&str) -> bool) -> Option<&str> {
    let (name, suffix) = name.rsplit_once('-')?;
    (!name.is_empty() && is_suffix(suffix)).then_some(name)
}

fn is_random(suffix: &str) -> bool {
    (5..=16).contains(&suffix.len()) && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// Without a digit it could be a word of the name.
fn is_surely_random(suffix: &str) -> bool {
    is_random(suffix) && suffix.bytes().any(|byte| byte.is_ascii_digit())
}

fn is_number(suffix: &str) -> bool {
    !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
}

/// The name of what made a pod. Kubernetes adds random letters or a number to it for the name of the pod, and for a
/// deployment twice.
fn workload(container: &Container) -> Cow<'_, str> {
    let label = |key| container.label(key).filter(|value| !value.is_empty());
    if let Some(controller) = label("k8s_controller_name") {
        return controller.into();
    }
    let Some(pod) = label("k8s_pod_name") else {
        return "".into();
    };
    let twice =
        |is_suffix| without_suffix(pod, is_suffix).and_then(|name| without_suffix(name, is_suffix));
    match label("k8s_controller_kind") {
        Some("ReplicaSet") => twice(is_random),
        Some("DaemonSet") => without_suffix(pod, is_random),
        Some("StatefulSet") => without_suffix(pod, is_number),
        _ => twice(is_surely_random)
            .or_else(|| without_suffix(pod, is_surely_random))
            .or_else(|| without_suffix(pod, is_number)),
    }
    .unwrap_or_default()
    .into()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use netipc::protocol::{ORCHESTRATOR_DOCKER, ORCHESTRATOR_K8S, ORCHESTRATOR_SYSTEMD};

    use super::*;
    use crate::cgroups::{Answered, Outcome};

    fn container(orchestrator: u16, name: &str, labels: &[(&str, &str)]) -> Container {
        Container {
            orchestrator,
            name: name.into(),
            labels: labels
                .iter()
                .map(|(key, value)| ((*key).into(), (*value).into()))
                .collect(),
        }
    }

    fn with(path: &str, answer: Answer) -> (Cgroups, Arc<str>) {
        let mut cgroups = Cgroups::default();
        let path = cgroups.path(path);
        cgroups.questions();
        let outcome = Outcome::Answers(1, vec![answer]);
        cgroups.answered(Answered {
            paths: vec![path.clone()],
            outcome,
        });
        (cgroups, path)
    }

    fn workload_of(labels: &[(&str, &str)]) -> String {
        workload(&container(ORCHESTRATOR_K8S, "", labels)).into_owned()
    }

    #[test]
    fn a_container_has_its_own_name() {
        let known = container(
            ORCHESTRATOR_DOCKER,
            "docker-web",
            &[("image", "nginx:1"), ("container_name", "web")],
        );
        let (cgroups, path) = with("/docker/1", Answer::Known(Arc::new(known)));
        let found = describe(&cgroups, Some(&path), "nginx");
        assert_eq!(found.status, "known");
        assert_eq!((found.container, found.name), ("web", "docker-web"));
        assert_eq!(
            (found.image, found.actor_type),
            ("nginx:1", "docker_container")
        );
    }

    #[test]
    fn a_unit_wins_over_the_name_of_the_cgroup() {
        let known = container(ORCHESTRATOR_SYSTEMD, "cron", &[]);
        let (cgroups, path) = with("/system.slice/cron.service", Answer::Known(Arc::new(known)));
        let found = describe(&cgroups, Some(&path), "cron");
        assert_eq!(
            (found.container, found.unit_kind),
            ("cron.service", "service")
        );
    }

    #[test]
    fn what_is_not_known_yet_is_pending() {
        let (cgroups, path) = with("/docker/1", Answer::Later);
        let found = describe(&cgroups, Some(&path), "nginx");
        assert_eq!(
            (found.container, found.status),
            ("[pending]", "retry_later")
        );
        let (cgroups, path) = with("/docker/1", Answer::Never);
        assert_eq!(describe(&cgroups, Some(&path), "nginx").container, "nginx");
    }

    #[test]
    fn processes_of_the_host_have_their_own_name() {
        let cgroups = Cgroups::default();
        let found = describe(&cgroups, Some("/init.scope"), "systemd");
        assert_eq!((found.status, found.container), ("host_root", "systemd"));
        let found = describe(&cgroups, None, "");
        assert_eq!(
            (found.status, found.container, found.path),
            ("unknown", "[unknown]", "")
        );
    }

    #[test]
    fn a_workload_is_the_pod_without_what_kubernetes_adds() {
        let pod = |name| ("k8s_pod_name", name);
        let kind = |name| ("k8s_controller_kind", name);
        assert_eq!(
            workload_of(&[("k8s_controller_name", "web"), pod("x-1")]),
            "web"
        );
        assert_eq!(
            workload_of(&[pod("web-abcde-fghij"), kind("ReplicaSet")]),
            "web"
        );
        assert_eq!(
            workload_of(&[pod("agent-abcde"), kind("DaemonSet")]),
            "agent"
        );
        assert_eq!(workload_of(&[pod("db-0"), kind("StatefulSet")]), "db");
        assert_eq!(workload_of(&[pod("web-6d4b75cb6d-x7z2q")]), "web");
        assert_eq!(workload_of(&[pod("agent-x7z2q")]), "agent");
        assert_eq!(workload_of(&[pod("db-12")]), "db");
        assert_eq!(workload_of(&[pod("web-server")]), "");
        assert_eq!(workload_of(&[]), "");
    }
}
