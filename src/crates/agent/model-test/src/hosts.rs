// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Arc;

use nd_base::{DbMode, Seconds};
use nd_memdb::{MemTier, MemoryMode};
use nd_model::{Host, HostSpec, HostTier, Hosts, Settings, collect::Now};

/// The machine GUID of the host that [`localhost`] makes.
pub const LOCAL: &str = "11111111-1111-1111-1111-111111111111";

const HISTORY: u32 = 3600;

/// A host that keeps an hour of samples in memory. What a test wants otherwise it writes before `..host_spec(guid, name)`.
pub fn host_spec<'a>(guid: &'a str, hostname: &'a str) -> HostSpec<'a> {
    HostSpec {
        machine_guid: guid,
        hostname,
        registry_hostname: hostname,
        os: "linux",
        timezone: "UTC",
        abbreviated_timezone: "UTC",
        utc_offset: 0,
        program_name: "netdata",
        program_version: "v2",
        update_every: 1,
        ephemeral: false,
        system: Arc::default(),
        mode: DbMode::Alloc,
        history: HISTORY,
        tiers: memory(HISTORY),
    }
}

/// One tier, an engine of its own in memory for so many samples of each dimension. [`HostSpec::history`] must say the same.
pub fn memory(history: u32) -> Box<[HostTier]> {
    Box::new([HostTier {
        engine: Arc::new(MemTier::new(MemoryMode::Alloc, history, 1)),
        grouping: 1,
    }])
}

/// A daemon that knows only itself, and has nothing above the model. The hosts must live as long as the host is used.
pub fn localhost(now: Seconds) -> (Arc<Hosts>, Arc<Host>) {
    let hosts = Hosts::new(Settings::default(), Arc::new(()));
    let host = hosts.define_localhost(&host_spec(LOCAL, "here"), now);
    (hosts, host.unwrap())
}

/// Both clocks of the machine at this second.
pub fn clock(at: Seconds) -> Now {
    Now {
        wall: at.cast_unsigned() * 1_000_000,
        since_boot: at,
    }
}
