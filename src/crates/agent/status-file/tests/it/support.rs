// SPDX-License-Identifier: GPL-3.0-or-later
//! A session in a temporary directory. The primary location is `lib` in it, and the fallback `cache`.

use std::fs;
use std::path::Path;

use nd_status_file::*;
use nd_sys::Hardware;

pub const NOW: u64 = 1_800_000_000_000_000;

pub fn locations(root: &Path) -> Locations {
    for dir in ["lib", "cache"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    Locations {
        primary: root.join("lib"),
        fallbacks: vec![root.join("cache")],
        user: 0,
    }
}

/// No DMI, so that the machine of the test does not show.
pub fn identity() -> Identity {
    Identity {
        version: "v2".into(),
        install_type: "custom".into(),
        sentry_available: false,
        stack_traces: "libbacktrace".into(),
        boot_id: [7; 16],
        machine_id: [8; 16],
        hardware: Hardware::unknown(),
    }
}

pub fn start(root: &Path) -> Session {
    let host = HostId {
        id: [9; 16],
        since_ut: NOW,
    };
    Session::start(locations(root), identity(), host)
}

pub fn at(now_ut: u64) -> Runtime<'static> {
    Runtime {
        now_ut,
        invocation: [3; 16],
        ..Runtime::default()
    }
}

pub fn saved(root: &Path) -> Status {
    Status::parse(&fs::read(root.join("lib").join(STATUS_FILENAME)).unwrap()).unwrap()
}
