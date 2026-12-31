// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::report::{Container, Parent};

const HOST: Namespace = Namespace {
    depth: 1,
    inner_pid: 100,
};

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
        parent: Some(Parent {
            pid: ppid,
            start_ticks: 1,
            command: parent_command,
            cgroup,
        }),
        container: None,
    }
}

#[test]
fn the_main_process_of_a_system_service() {
    let main = role(
        &process("/system.slice/shop.service", "systemd", 1),
        HOST,
        HOST,
        None,
    );
    assert!(main.primary);
    assert_eq!(main.labels.service_name, "shop.service");
    assert_eq!(
        main.unit.as_deref(),
        Some(format!("s{}", hash("shop.service")).as_str())
    );

    let nested = "/system.slice/system-shop.slice/shop@1.service";
    assert!(role(&process(nested, "systemd", 1), HOST, HOST, None).primary);

    let child = role(
        &process("/system.slice/shop.service", "start.sh", 9),
        HOST,
        HOST,
        None,
    );
    assert!(!child.primary && child.unit.is_some());

    for elsewhere in [
        "/user.slice/user-1000.slice/user@1000.service/app.slice/shop.service",
        "/system.slice/shop.service/inner.service",
        "/system.slice/session.scope",
    ] {
        let other = role(&process(elsewhere, "systemd", 1), HOST, HOST, None);
        assert_eq!(other.unit, None, "{elsewhere}");
    }
}

#[test]
fn the_main_process_of_a_container() {
    let id = "0123456789abcdef".repeat(4);
    let first = Namespace {
        depth: 2,
        inner_pid: 1,
    };
    let second = Namespace {
        depth: 2,
        inner_pid: 7,
    };
    for cgroup in [
        format!("/system.slice/docker-{id}.scope"),
        format!("/docker/{id}"),
    ] {
        let mut shim = process(&cgroup, "containerd-shim", 9);
        shim.container = Some(Container {
            name: "orders",
            image: "shop/orders:1.2",
        });
        let main = role(&shim, first, HOST, None);
        assert!(main.primary);
        assert_eq!(main.labels.container_name, "orders");
        assert_eq!(main.labels.image, "shop/orders:1.2");
        assert!(!role(&shim, second, HOST, None).primary);
        assert!(role(&process(&cgroup, "docker-init", 9), second, first, None).primary);
        assert!(!role(&process(&cgroup, "sh", 9), second, first, None).primary);
    }
}

#[test]
fn a_name_only_for_processes_outside_units_and_of_a_known_version() {
    let launch = Some(LaunchName {
        name: "Orders".into(),
        min_java: 9,
    });
    let alone = role(
        &process("/user.slice/x.scope", "bash", 9),
        HOST,
        HOST,
        launch.clone(),
    );
    assert_eq!(alone.labels(8).jvm_name, "");
    assert_eq!(alone.labels(11).jvm_name, "Orders");
    let service = role(
        &process("/system.slice/a.service", "systemd", 1),
        HOST,
        HOST,
        launch,
    );
    assert_eq!(service.labels(21).jvm_name, "");
}

#[test]
fn unsafe_labels_are_left_out() {
    assert_eq!(label("a b", 80), "");
    assert_eq!(label("a'b", 80), "");
    assert_eq!(label("abcd", 3), "");
}
