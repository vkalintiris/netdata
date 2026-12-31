// SPDX-License-Identifier: GPL-3.0-or-later
//! The fields that `systemd-journald` adds to what it receives. A remote journal gets entries that have not been
//! through one, so they are added here.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use nd_text::uuid::{parse, unparse_lower_compact};
use nix::time::{ClockId, clock_gettime};

use crate::{complain, entry};

pub(super) struct Origin {
    /// The fields that are the same for every entry.
    fixed: Vec<u8>,
    /// How many fields are added to each entry. The times are not fields.
    pub(super) fields: usize,
}

/// The id in `path`, else a random one.
fn id_of(path: &str, name: &str) -> String {
    let read = std::fs::read_to_string(Path::new(path)).ok();
    if let Some(id) = read.and_then(|text| parse(text.trim())) {
        return unparse_lower_compact(&id);
    }
    complain!("WARNING: cannot read an id from '{path}'. Will generate a random {name}.");
    random_id()
}

fn random_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

impl Origin {
    pub(super) fn of_this_host(namespace: Option<&OsStr>) -> Self {
        let hostname = nix::unistd::gethostname().unwrap_or_else(|e| {
            complain!("WARNING: cannot get the hostname: {e}");
            "systemd-cat-native-unknown-hostname".into()
        });
        let mut fixed = Vec::new();
        let mut fields = 0;
        let mut add = |name: &str, value: &[u8]| {
            fields += 1;
            entry::push_field(&mut fixed, name.as_bytes(), value);
        };
        add(
            "_MACHINE_ID",
            id_of("/etc/machine-id", "_MACHINE_ID").as_bytes(),
        );
        add(
            "_BOOT_ID",
            id_of("/proc/sys/kernel/random/boot_id", "_BOOT_ID").as_bytes(),
        );
        add("_HOSTNAME", hostname.as_bytes());
        add("_TRANSPORT", b"stdout");
        add("_LINE_BREAK", b"nul");
        add("_STREAM_ID", random_id().as_bytes());
        add("_RUNTIME_SCOPE", b"system");
        if let Some(namespace) = namespace {
            add("_NAMESPACE", namespace.as_bytes());
        }
        if let Some(invocation) = std::env::var_os("INVOCATION_ID") {
            add("_SYSTEMD_INVOCATION_ID", invocation.as_bytes());
        }
        Self { fixed, fields }
    }

    /// Ends an entry of the export format: its times, the fields of its origin and an empty line.
    pub(super) fn close_entry(&mut self, out: &mut Vec<u8>) {
        let realtime = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_micros());
        let monotonic = clock_gettime(ClockId::CLOCK_MONOTONIC)
            .map_or(0, |t| t.tv_sec() * 1_000_000 + t.tv_nsec() / 1_000);
        entry::push_field(
            out,
            b"__REALTIME_TIMESTAMP",
            realtime.to_string().as_bytes(),
        );
        entry::push_field(
            out,
            b"__MONOTONIC_TIMESTAMP",
            monotonic.to_string().as_bytes(),
        );
        out.extend_from_slice(&self.fixed);
        out.push(b'\n');
    }
}
