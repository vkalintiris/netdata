// SPDX-License-Identifier: GPL-3.0-or-later
//! The fields that `systemd-journald` adds to what it receives. A remote journal gets entries that have not been
//! through one, so they are added here.

use std::ffi::OsStr;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{complain, entry, system};

pub(super) struct Origin {
    /// The fields that are the same for every entry.
    fixed: Vec<u8>,
    /// How many fields are added to each entry. The times are not fields.
    pub(super) fields: usize,
}

/// The id of the machine or of its start, else a random one.
fn id_or_random(id: Option<String>, from: &str, name: &str) -> String {
    id.unwrap_or_else(|| {
        complain!("WARNING: cannot read an id from {from}. Will generate a random {name}.");
        random_id()
    })
}

fn random_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

impl Origin {
    pub(super) fn of_this_host(namespace: Option<&OsStr>) -> Self {
        let hostname = system::hostname().unwrap_or_else(|e| {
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
            id_or_random(system::machine_id(), system::MACHINE_ID_FROM, "_MACHINE_ID").as_bytes(),
        );
        add(
            "_BOOT_ID",
            id_or_random(system::boot_id(), system::BOOT_ID_FROM, "_BOOT_ID").as_bytes(),
        );
        add("_HOSTNAME", hostname.as_encoded_bytes());
        add("_TRANSPORT", b"stdout");
        add("_LINE_BREAK", b"nul");
        add("_STREAM_ID", random_id().as_bytes());
        add("_RUNTIME_SCOPE", b"system");
        if let Some(namespace) = namespace {
            add("_NAMESPACE", namespace.as_encoded_bytes());
        }
        if let Some(invocation) = std::env::var_os("INVOCATION_ID") {
            add("_SYSTEMD_INVOCATION_ID", invocation.as_encoded_bytes());
        }
        Self { fixed, fields }
    }

    /// Ends an entry of the export format: its times, the fields of its origin and an empty line.
    pub(super) fn close_entry(&mut self, out: &mut Vec<u8>) {
        let realtime = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_micros());
        let monotonic = system::monotonic_us();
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
