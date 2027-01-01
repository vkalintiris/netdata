// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use BuildSlot as S;

fn build() -> BuildInfo {
    let directories = Directories {
        user_config: "/etc/netdata".into(),
        ..Directories::default()
    };
    BuildInfo::new(BuildInputs {
        version: "v2.0.0".into(),
        configure: "cargo build".into(),
        sqlite_version: "3.50.0".into(),
        directories,
    })
}

fn json(info: &BuildInfo, system: &SystemInfo) -> serde_json::Value {
    serde_json::from_slice(&info.to_json_document(system)).unwrap()
}

#[test]
fn the_table_is_in_the_order_of_the_slots() {
    for (at, entry) in TABLE.iter().enumerate() {
        assert_eq!(entry.slot as usize, at);
    }
}

/// The keys of `netdata -W buildinfojson` of the C build, less those this build drops, and two of its own: `tls` and
/// `cryptography`.
#[test]
fn categories_and_keys_are_those_of_c() {
    let expected = [
        ("package", "version type arch distro configure"),
        (
            "directories",
            "user_config stock_config stock_data ephemeral_db permanent_db plugins web logs locks home",
        ),
        (
            "os",
            "kernel kernel_version os id id_like version version_id detection",
        ),
        (
            "hw",
            "cpu_cores cpu_frequency ram disk cpu_architecture virtualization virtualization_detection",
        ),
        (
            "container",
            "container container_detection orchestrator os os_id os_id_like version version_id detection",
        ),
        (
            "features",
            "built-for cloud health streaming back-filling replication stream-compression contexts tiering ml allocator",
        ),
        ("databases", "sqlite dbengine alloc ram none"),
        ("connectivity", "aclk static native-https tls-host-verify"),
        (
            "libs",
            "lz4 zstd zlib brotli protobuf tls cryptography stacktraces",
        ),
        (
            "plugins",
            "apps cgroups cgroup-network proc tc diskspace statsd timex idlejitter charts.d debugfs cups ebpf freeipmi network-viewer systemd-journal nfacct perf slabinfo xen xen-vbd-error",
        ),
        (
            "exporters",
            "mongodb openmetrics prom-remote-write graphite graphite:http json json:http opentsdb opentsdb:http allmetrics shell",
        ),
        ("debug-n-devel", "dev-mode"),
        ("runtime", "profile parent child mem-total mem-available"),
    ];
    let document = json(&build(), &SystemInfo::default());
    let object = document.as_object().unwrap();
    assert_eq!(object.len(), expected.len());
    for (category, keys) in expected {
        let found = object[category].as_object().unwrap();
        let mut keys: Vec<&str> = keys.split(' ').collect();
        if category == "plugins" {
            keys.extend(match nd_sys::BUILT_FOR {
                "FreeBSD" => &["freebsd"][..],
                "MacOS" => &["macos", "macos-logs"],
                "Windows" => &["windows", "windows-events"],
                _ => &[],
            });
        }
        for key in &keys {
            assert!(found.contains_key(*key), "{category}.{key}");
        }
        assert_eq!(found.len(), keys.len(), "{category}");
    }
}

// the types of the values, and the texts for this system, are those C prints
#[test]
fn values_come_from_the_build_the_system_and_the_runtime() {
    let mut system = SystemInfo::default();
    system.set_by_name("NETDATA_SYSTEM_TOTAL_RAM", "1024");
    system.set_by_name("NETDATA_HOST_IS_K8S_NODE", "true");
    let mut info = build();
    info.set_enabled(S::PluginApps, true);
    info.set_install_type(&InstallType::default());

    let before = json(&info, &system);
    assert_eq!(before["runtime"]["mem-total"], false);
    info.set_runtime(&Runtime {
        profile: "parent".into(),
        stream_parent: true,
        stream_child: false,
        memory: Some(SystemMemory {
            total_bytes: 2048,
            available_bytes: 1000,
        }),
    });
    let after = json(&info, &system);

    assert_eq!(after["package"]["type"], "unknown");
    assert_eq!(after["hw"]["ram"], "1024");
    assert_eq!(after["os"]["kernel"], "");
    assert_eq!(after["container"]["orchestrator"], "kubernetes");
    assert_eq!(after["features"]["tiering"], "5");
    assert_eq!(after["features"]["cloud"], true);
    assert_eq!(after["plugins"]["apps"], true);
    assert_eq!(after["plugins"]["perf"], false);
    assert_eq!(after["runtime"]["mem-total"], "2048");
    assert_eq!(after["runtime"]["parent"], true);

    let console = info.to_console(&system);
    assert!(
        console.starts_with("Packaging:\n    Netdata Version ___"),
        "{console}"
    );
    for line in [
        "tiering (multiple dbs with different metrics resolution) ___ : YES (5)",
        "Profile ____________________________________________________ : parent",
        "apps (monitor processes) ___________________________________ : YES",
    ] {
        let line = line.replacen('t', "T", usize::from(line.starts_with("tiering")));
        assert!(console.contains(&line), "{line}\n{console}");
    }

    let features = info.features();
    let features: Vec<_> = features.split('|').collect();
    for name in [
        "Netdata Cloud",
        "dbengine",
        "apps",
        "StreamParent",
        "allocator",
    ] {
        assert!(features.contains(&name), "{name}");
    }
    assert!(!features.contains(&"StreamChild") && !features.contains(&"perf"));
}

#[test]
fn the_plugins_are_those_of_the_system_and_of_the_directories() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(format!("apps.plugin{EXE_SUFFIX}")), "").unwrap();
    let mut info = build();
    info.set_installed_plugins([dir.path()].into_iter());
    let plugins = &json(&info, &SystemInfo::default())["plugins"];
    assert_eq!(plugins["apps"], true);
    assert_eq!(plugins["network-viewer"], false);
    assert_eq!(plugins["timex"], !cfg!(windows));
    assert_eq!(plugins["proc"], cfg!(target_os = "linux"));
    if cfg!(target_os = "macos") {
        assert_eq!(plugins["macos"], true);
        assert_eq!(plugins["macos-logs"], false);
    }
    if cfg!(windows) {
        assert_eq!(plugins["windows"], true);
        assert_eq!(plugins["windows-events"], false);
    }
}

#[cfg(windows)]
#[test]
fn there_is_one_install_type_whatever_the_file_says() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".install-type"), "INSTALL_TYPE='custom'\n").unwrap();
    let found = InstallType::read(dir.path());
    assert_eq!(found.install_type.as_deref(), Some("netdata_installer.exe"));
}

#[cfg(not(windows))]
#[test]
fn the_install_type_file_is_read() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(InstallType::read(dir.path()), InstallType::default());
    std::fs::write(
        dir.path().join(".install-type"),
        "INSTALL_TYPE='kickstart-static'\nPREBUILT_ARCH='x86_64' \nOTHER='x'\n",
    )
    .unwrap();
    let found = InstallType::read(dir.path());
    assert_eq!(found.install_type.as_deref(), Some("kickstart-static"));
    assert_eq!(found.prebuilt_arch.as_deref(), Some("x86_64"));
    assert_eq!(found.prebuilt_dist, None);

    let mut system = SystemInfo::default();
    system.set_install_type(&found);
    assert_eq!(system.get(SystemField::PrebuiltArch), Some("x86_64"));
}
