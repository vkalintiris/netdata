// SPDX-License-Identifier: GPL-3.0-or-later
//! Names out of the labels of a container or pod.

use super::Cgroup;

/// The names of a container, empty when there is no such label.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Names<'a> {
    pub pod: &'a str,
    pub namespace: &'a str,
    pub workload: &'a str,
    pub image: &'a str,
    /// The name that the container has where it was made, or else that of the cgroup.
    pub container: &'a str,
}

impl<'a> Names<'a> {
    pub fn of<S: AsRef<str>>(cgroup: &Cgroup<'a, S>) -> Self {
        let label = |name| cgroup.label(name).unwrap_or_default();
        let container = cgroup
            .label("k8s_container_name")
            .or_else(|| cgroup.label("container_name"));
        Self {
            pod: label("k8s_pod_name"),
            namespace: label("k8s_namespace"),
            workload: workload(cgroup).unwrap_or_default(),
            image: label("image"),
            container: container.unwrap_or(cgroup.name),
        }
    }
}

/// What runs the pod. Without a label with its name, it is the name of the pod without what Kubernetes added.
fn workload<'a, S: AsRef<str>>(cgroup: &Cgroup<'a, S>) -> Option<&'a str> {
    if let Some(name) = cgroup.label("k8s_controller_name") {
        return Some(name);
    }
    let pod = cgroup.label("k8s_pod_name")?;
    match cgroup.label("k8s_controller_kind") {
        // web-7d4b9c5f6-x2x4z: the hash of the template, then a random word
        Some("ReplicaSet") => without(without(pod, is_token)?, is_token),
        Some("DaemonSet") => without(pod, is_token),
        Some("StatefulSet") => without(pod, is_number),
        // the kind is not known: a word with a digit in it was hardly chosen by a person
        _ => without(pod, is_hash)
            .map(|name| without(name, is_hash).unwrap_or(name))
            .or_else(|| without(pod, is_number)),
    }
}

/// The name without its last part after a dash, if that is such a part.
fn without(name: &str, part: fn(&str) -> bool) -> Option<&str> {
    let (before, last) = name.rsplit_once('-')?;
    (!before.is_empty() && part(last)).then_some(before)
}

fn is_token(part: &str) -> bool {
    (5..=16).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn is_hash(part: &str) -> bool {
    is_token(part) && part.bytes().any(|byte| byte.is_ascii_digit())
}

fn is_number(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::super::{Orchestrator, Status};
    use super::*;

    fn cgroup<'a>(labels: &'a [(&'a str, &'a str)]) -> Cgroup<'a, &'a str> {
        Cgroup {
            status: Status::Known,
            orchestrator: Orchestrator::Kubernetes,
            path: "",
            name: "cgroup_name",
            labels,
        }
    }

    #[test]
    fn workloads_are_pods_without_the_parts_that_kubernetes_adds() {
        for (pod, kind, expected) in [
            ("web-7d4b9c5f6-x2x4z", "ReplicaSet", "web"),
            ("web-abcdefgh-klmno", "ReplicaSet", "web"),
            ("web-x2x4z", "ReplicaSet", ""),
            ("agent-abcde", "DaemonSet", "agent"),
            ("agent-abc", "DaemonSet", ""),
            ("db-12", "StatefulSet", "db"),
            ("db-main", "StatefulSet", ""),
            ("web-7d4b9c5f6-x2x4z", "", "web"),
            ("agent-x2x4z", "", "agent"),
            ("web-api-x2x4z", "", "web-api"),
            ("db-0", "", "db"),
            ("standalone", "", ""),
            ("my-server", "", ""),
            ("-12345", "", ""),
            ("job-x2x4z", "Job", "job"),
        ] {
            let labels = [("k8s_pod_name", pod), ("k8s_controller_kind", kind)];
            let cgroup = cgroup(&labels);
            let names = Names::of(&cgroup);
            assert_eq!(names.workload, expected, "{pod} of {kind}");
            assert_eq!(names.pod, pod);
        }
        let named = cgroup(&[
            ("k8s_controller_name", "front"),
            ("k8s_pod_name", "web-7d4b9c5f6-x2x4z"),
        ]);
        assert_eq!(Names::of(&named).workload, "front");
    }

    #[test]
    fn the_name_of_the_container_is_the_most_specific() {
        let name = |labels: &[(&str, &str)]| Names::of(&cgroup(labels)).container.to_owned();
        assert_eq!(
            name(&[("container_name", "b"), ("k8s_container_name", "a")]),
            "a"
        );
        assert_eq!(
            name(&[("container_name", "b"), ("k8s_container_name", "")]),
            "b"
        );
        assert_eq!(name(&[("image", "i")]), "cgroup_name");
    }
}
