// SPDX-License-Identifier: GPL-3.0-or-later
//! What the table of processes shows about the cgroup of a process.

use cgroup_rules::{Called, Cgroup, Options, Orchestrator, Status};

use super::{Answer, Cgroups, is_host_root};

/// Empty texts are not known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description<'a> {
    pub status: &'static str,
    pub path: &'a str,
    pub name: &'a str,
    /// The best short name: of the unit, the container, the cgroup, or else of the process.
    pub called: &'a str,
    pub rules: cgroup_rules::Description<'a>,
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
            path: "",
            name: "",
            called: process,
            rules: cgroup_rules::Description::UNKNOWN,
        };
    };

    let cgroup = known(cgroups, path);
    let rules = cgroup.describe(Options::default());
    let called = match rules.called {
        // these are in no container and no service, also those in `init.scope`
        _ if cgroup.status == Status::HostRoot => process,
        Called::Unit(name) | Called::Container(name) => name,
        Called::Pending => "[pending]",
        Called::User(_) | Called::Process => process,
    };
    Description {
        status: cgroup.status.as_str(),
        path,
        name: cgroup.name,
        called,
        rules,
    }
}

fn known<'a>(cgroups: &'a Cgroups, path: &'a str) -> Cgroup<'a, Box<str>> {
    let mut cgroup = Cgroup {
        status: Status::HostRoot,
        orchestrator: Orchestrator::Unknown,
        path,
        name: "",
        labels: &[],
    };
    if is_host_root(path) {
        return cgroup;
    }
    match cgroups.answer(path) {
        Answer::Known(container) => {
            cgroup.status = Status::Known;
            cgroup.orchestrator = Orchestrator::of_protocol(container.orchestrator);
            cgroup.name = &container.name;
            cgroup.labels = &container.labels;
        }
        Answer::Never => cgroup.status = Status::UnknownPermanent,
        Answer::Later => cgroup.status = Status::RetryLater,
    }
    cgroup
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use netipc::protocol::{ORCHESTRATOR_DOCKER, ORCHESTRATOR_SYSTEMD};

    use super::*;
    use crate::cgroups::{Answered, Container, Outcome};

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
        assert_eq!((found.called, found.name), ("web", "docker-web"));
        assert_eq!(
            (found.rules.image, found.rules.actor_type),
            ("nginx:1", "docker_container")
        );
    }

    #[test]
    fn a_unit_wins_over_the_name_of_the_cgroup() {
        let known = container(ORCHESTRATOR_SYSTEMD, "cron", &[]);
        let (cgroups, path) = with("/system.slice/cron.service", Answer::Known(Arc::new(known)));
        let found = describe(&cgroups, Some(&path), "cron");
        assert_eq!(
            (found.called, found.rules.unit_kind),
            ("cron.service", "service")
        );
    }

    #[test]
    fn what_is_not_known_yet_is_pending() {
        let (cgroups, path) = with("/docker/1", Answer::Later);
        let found = describe(&cgroups, Some(&path), "nginx");
        assert_eq!((found.called, found.status), ("[pending]", "retry_later"));
        let (cgroups, path) = with("/docker/1", Answer::Never);
        assert_eq!(describe(&cgroups, Some(&path), "nginx").called, "nginx");
    }

    #[test]
    fn processes_of_the_host_have_their_own_name() {
        let cgroups = Cgroups::default();
        let found = describe(&cgroups, Some("/init.scope"), "systemd");
        assert_eq!((found.status, found.called), ("host_root", "systemd"));
        let found = describe(&cgroups, None, "");
        assert_eq!(
            (found.status, found.called, found.path),
            ("unknown", "[unknown]", "")
        );
    }
}
