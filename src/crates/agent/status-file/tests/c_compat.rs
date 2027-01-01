//! Against the C daemon. The fixtures:
//! - `c-*.json` status files: written by a C daemon that was started, stopped by SIGTERM, killed and crashed by
//!   SIGSEGV; its identifiers are replaced by invented ones. `c-windows.json` is of its release 2.13.2 on Windows,
//!   stopped as a service.
//! - `c-classify.json`: changes to `c-running.json`, and what `daemon_status_file_check_crash()` posted for them,
//!   from a program linked with the C objects.
//! - `c-hardware.json`: invented DMI trees, and the `hw` and `product` objects that `fill_dmi_info()` of the same
//!   program made of them.

use std::fs;

use nd_status_file::*;
use nd_sys::Hardware;
use serde_json::Value;

const RUNNING: &str = include_str!("fixtures/c-running.json");

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

#[test]
fn files_of_c_are_read_and_written_with_the_same_members() {
    for text in [
        RUNNING,
        include_str!("fixtures/c-exited.json"),
        include_str!("fixtures/c-exited-again.json"),
        include_str!("fixtures/c-killed.json"),
        include_str!("fixtures/c-crashed.json"),
        include_str!("fixtures/c-windows.json"),
    ] {
        let status = Status::parse(text.as_bytes()).unwrap();
        assert_eq!(serde_json::to_value(&status).unwrap(), json(text));
    }
}

#[test]
fn old_names_are_read() {
    let old =
        br#"{"version":16,"agent":{"ND_restarts":4,"ND_status":"running","ND_profile":["parent"],
        "ND_exit_reason":["signal-abort"],"ND_node_id":"11111111-1111-4111-8111-111111111111",
        "ND_claim_id":null,"ND_install_type":"static","ND_db_mode":"dbengine","ND_db_tiers":3,
        "ND_kubernetes":true,"ND_sentry":true,"ND_timings":{"init":2,"exit":1}}}"#;
    let agent = Status::parse(old).unwrap().agent;
    assert_eq!(agent.restarts, 4);
    assert_eq!(agent.status, DaemonStatus::Running);
    assert!(agent.profile.parent && agent.kubernetes && agent.sentry_available);
    assert_eq!(agent.exit_reason, ExitReason::SIGABRT);
    assert_eq!(agent.node_id.0[0], 0x11);
    assert_eq!((agent.install_type.as_str(), agent.db_tiers), ("static", 3));
    assert_eq!((agent.timings.init, agent.timings.exit), (2, 1));
}

fn merge(target: &mut Value, patch: &Value) {
    match (target, patch) {
        (Value::Object(target), Value::Object(patch)) => {
            for (key, value) in patch {
                // these objects are either complete or empty
                if key == "memory" || key == "db" {
                    target.insert(key.clone(), value.clone());
                } else {
                    merge(target.entry(key.clone()).or_insert(Value::Null), value);
                }
            }
        }
        (target, patch) => *target = patch.clone(),
    }
}

#[test]
fn exits_are_classified_and_reported_as_c_does() {
    let current = Status::parse(RUNNING.as_bytes()).unwrap();
    for case in json(include_str!("fixtures/c-classify.json"))
        .as_array()
        .unwrap()
    {
        let mut last = json(RUNNING);
        merge(&mut last, &case["last"]);
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(STATUS_FILENAME), last.to_string()).unwrap();
        let locations = Locations {
            primary: dir.path().to_path_buf(),
            fallbacks: vec![],
            user: 0,
        };
        let identity = Identity {
            version: current.agent.version.clone(),
            install_type: String::new(),
            sentry_available: false,
            stack_traces: String::new(),
            boot_id: current.host.boot.id.0,
            machine_id: current.host.id.0,
            hardware: Hardware::unknown(),
        };
        let mut session = Session::start(locations, identity, HostId::default());
        let exit = session.check_last_exit();
        let report = session.report(&exit, ReportMode::All, false, 1, 0).unwrap();
        let body: Value = serde_json::from_slice(&report.body).unwrap();
        let expected = case["expected"].as_object().unwrap();
        for (name, value) in expected {
            assert_eq!(&body[name], value, "{name} of {}", case["last"]);
        }
    }
}

#[test]
fn a_run_of_c_on_windows_that_crashed_left_no_reason() {
    // it has no identifier of the boot, but the second in which the system started, and saves nothing when it crashes
    let boot = |second: u64| {
        let mut id = [0; 16];
        id[8..].copy_from_slice(&second.to_ne_bytes());
        id
    };
    let mut last = Status::parse(RUNNING.as_bytes()).unwrap();
    last.host.boot.id = Id(boot(1_800_000_000));
    let text = serde_json::to_string(&last)
        .unwrap()
        .replace("\"type\":\"linux\"", "\"type\":\"windows\"");
    for (now, cause) in [
        (1_800_000_002, "killed hard"),
        (1_800_000_900, "abnormal power off"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(STATUS_FILENAME), &text).unwrap();
        let locations = Locations {
            primary: dir.path().to_path_buf(),
            fallbacks: vec![],
            user: 0,
        };
        let identity = Identity {
            version: last.agent.version.clone(),
            install_type: String::new(),
            sentry_available: false,
            stack_traces: String::new(),
            boot_id: boot(now),
            machine_id: last.host.id.0,
            hardware: Hardware::unknown(),
        };
        let mut session = Session::start(locations, identity, HostId::default());
        assert_eq!(session.check_last_exit().exit.cause, cause);
        assert_eq!(session.status().agent.restarts, last.agent.restarts + 1);
        assert_eq!(session.status().agent.node_id, last.agent.node_id);
    }
}

// files describe the hardware of Linux only
#[cfg(target_os = "linux")]
#[test]
fn hardware_is_identified_as_c_does() {
    for case in json(include_str!("fixtures/c-hardware.json"))
        .as_array()
        .unwrap()
    {
        let root = tempfile::tempdir().unwrap();
        for (name, content) in case["files"].as_object().unwrap() {
            let path = root.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content.as_str().unwrap()).unwrap();
        }
        let text = |name: &str| case[name].as_str().unwrap();
        let status = identified(
            root.path(),
            SystemInfo {
                virtualization: text("virtualization"),
                cloud_provider: text("cloud_provider"),
                cloud_instance: text("cloud_instance"),
                ..SystemInfo::default()
            },
        );
        assert_eq!(serde_json::to_value(&status.hw).unwrap(), case["hw"]);
        assert_eq!(
            serde_json::to_value(&status.product).unwrap(),
            case["product"],
            "{}",
            case["files"]
        );
    }
}

#[cfg(target_os = "linux")]
fn identified(root: &std::path::Path, system_info: SystemInfo<'_>) -> Status {
    let locations = Locations {
        primary: root.to_path_buf(),
        fallbacks: vec![],
        user: 0,
    };
    let identity = Identity {
        version: String::new(),
        install_type: String::new(),
        sentry_available: false,
        stack_traces: String::new(),
        boot_id: [0; 16],
        machine_id: [0; 16],
        hardware: Hardware::at(nd_sys::HardwarePaths {
            sys: vec![root.join("sys")],
            dev: root.join("dev"),
            device_tree_model: root.join("model"),
        }),
    };
    let mut session = Session::start(locations, identity, HostId::default());
    session.update(
        None,
        &Runtime {
            system_info: Some(system_info),
            ..Runtime::default()
        },
    );
    session.status().clone()
}

// the numbers are those of Linux
#[cfg(target_os = "linux")]
#[test]
fn signal_codes_are_named_as_c_does() {
    // from signal_code() and SIGNAL_CODE_2str_h() of C
    for (signo, code, name) in [
        (11, 1, "SIGSEGV/SEGV_MAPERR"),
        (7, 2, "SIGBUS/BUS_ADRERR"),
        (8, 14, "SIGFPE/FPE_FLTUNK"),
        (8, 9, "SIGFPE/9"),
        (5, 1, "SIGTRAP/TRAP_BRKPT"),
        (29, -60, "SIGPOLL/SI_ASYNCNL"),
        (6, -6, "SIGABRT/SI_TKILL"),
        (11, 0, "SIGSEGV/SI_USER"),
        (34, 128, "34/SI_KERNEL"),
    ] {
        assert_eq!(SignalCode { signo, code }.to_string(), name);
    }
}
