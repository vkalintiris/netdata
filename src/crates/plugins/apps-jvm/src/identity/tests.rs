// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::report::{Container, Parent};

const HOST: &[u32] = &[100];

fn process<'a>(cgroup: &'a str, parent_command: &'a str, ppid: u32) -> Process<'a> {
    Process {
        pid: 100,
        ppid,
        start_ticks: 50,
        uid: 1000,
        state: 'S',
        command: "java",
        cgroup,
        rss_bytes: None,
        command_line: b"",
        namespace_pids: HOST,
        parent: Some(Parent {
            pid: ppid,
            start_ticks: 1,
            command: parent_command,
            cgroup,
            namespace_pids: HOST,
        }),
        container: None,
    }
}

#[test]
fn the_main_process_of_a_system_service() {
    let main = role(&process("/system.slice/shop.service", "systemd", 1), None);
    assert!(main.primary);
    assert_eq!(main.labels.service_name, "shop.service");
    assert_eq!(
        main.unit.as_deref(),
        Some(format!("s{}", hash("shop.service")).as_str())
    );

    let nested = "/system.slice/system-shop.slice/shop@1.service";
    assert!(role(&process(nested, "systemd", 1), None).primary);

    let child = role(&process("/system.slice/shop.service", "start.sh", 9), None);
    assert!(!child.primary && child.unit.is_some());

    for elsewhere in [
        "/user.slice/user-1000.slice/user@1000.service/app.slice/shop.service",
        "/system.slice/shop.service/inner.service",
        "/system.slice/session.scope",
    ] {
        let other = role(&process(elsewhere, "systemd", 1), None);
        assert_eq!(other.unit, None, "{elsewhere}");
    }
}

#[test]
fn the_main_process_of_a_container() {
    let id = "0123456789abcdef".repeat(4);
    let in_namespace = |mut p: Process<'static>, own: &'static [u32], parent: &'static [u32]| {
        p.namespace_pids = own;
        if let Some(q) = &mut p.parent {
            q.namespace_pids = parent;
        }
        p
    };
    for cgroup in [
        format!("/system.slice/docker-{id}.scope"),
        format!("/docker/{id}"),
    ] {
        let cgroup: &'static str = cgroup.leak();
        let mut shim = process(cgroup, "containerd-shim", 9);
        shim.container = Some(Container {
            name: "orders",
            image: "shop/orders:1.2",
        });
        let main = role(&in_namespace(shim, &[100, 1], HOST), None);
        assert!(main.primary);
        assert_eq!(main.labels.container_name, "orders");
        assert_eq!(main.labels.image, "shop/orders:1.2");
        assert!(!role(&in_namespace(shim, &[100, 7], HOST), None).primary);

        let below_init = in_namespace(process(cgroup, "docker-init", 9), &[100, 7], &[9, 1]);
        assert!(role(&below_init, None).primary);
        let below_shell = in_namespace(process(cgroup, "sh", 9), &[100, 7], &[9, 1]);
        assert!(!role(&below_shell, None).primary);
    }
}

#[test]
fn a_name_only_for_processes_outside_units_and_of_a_known_version() {
    let launch = Some(LaunchName {
        name: "Orders".into(),
        min_java: 9,
    });
    let alone = role(&process("/user.slice/x.scope", "bash", 9), launch.clone());
    assert_eq!(alone.labels(8).jvm_name, "");
    assert_eq!(alone.labels(11).jvm_name, "Orders");
    let service = role(&process("/system.slice/a.service", "systemd", 1), launch);
    assert_eq!(service.labels(21).jvm_name, "");
}

#[test]
fn unsafe_labels_are_left_out() {
    assert_eq!(label("a b", 80), "");
    assert_eq!(label("a'b", 80), "");
    assert_eq!(label("abcd", 3), "");
}
