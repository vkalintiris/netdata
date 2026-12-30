// SPDX-License-Identifier: GPL-3.0-or-later
//! Creating hosts and describing them again.

use std::sync::{
    Arc,
    atomic::{AtomicI64, AtomicU32, Ordering},
};

use arc_swap::{ArcSwap, ArcSwapOption};
use nd_base::{DbMode, Seconds};
use nd_system_info::{SystemField, SystemInfo};
use parking_lot::RwLock;
use uuid::Uuid;

use crate::{
    Connection, Host, HostFlags, HostInfo, HostPin, HostTier, Hosts, LabelSource, Labels, Slots,
    Variables,
    host::{Charts, life::By},
    lifetime::{Definition, Pins},
    points::Shared,
};

/// The longest round robin: one year of seconds.
const MAX_HISTORY: u32 = 86400 * 365;
const MIN_HISTORY: u32 = 5;
/// Samples in one page of memory, which mode `ram` allocates.
const PAGE_ENTRIES: u32 = 1024;

/// Who a host is and where its samples go. Texts that are empty get a default.
#[derive(Clone)]
pub struct HostSpec<'a> {
    pub machine_guid: &'a str,
    pub hostname: &'a str,
    /// The host name by default.
    pub registry_hostname: &'a str,
    pub os: &'a str,
    pub timezone: &'a str,
    pub abbreviated_timezone: &'a str,
    pub utc_offset: i32,
    pub program_name: &'a str,
    pub program_version: &'a str,
    pub update_every: u32,
    pub ephemeral: bool,
    pub system: Arc<SystemInfo>,
    /// The mode, the history and the tiers of a host stay as they are when it is described again, until it was archived.
    pub mode: DbMode,
    /// How many samples a memory engine keeps for each dimension.
    pub history: u32,
    /// Highest resolution first.
    pub tiers: Box<[HostTier]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostError {
    InvalidMachineGuid,
    /// [`Hosts::connect`] comes first. No host is made without the hooks.
    Unconnected,
    /// It is being archived, removed or loaded, it comes back or changes its owner, or the daemon stops. Try again later.
    Busy,
    /// A child or a plugin collects it already.
    Online,
    /// This daemon collects the host itself.
    Local,
    /// It is archived: define it again first.
    Archived,
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidMachineGuid => "the machine GUID is not valid",
            Self::Unconnected => "the engines of the daemon are not connected yet",
            Self::Busy => "the host is busy, try again later",
            Self::Online => "the host is collected already",
            Self::Local => "this daemon collects the host itself",
            Self::Archived => "the host is archived",
        })
    }
}
impl std::error::Error for HostError {}

/// A machine GUID with nothing before or after it, with all hyphens or none. `rrdhost_machine_guid_is_valid()` in C.
pub fn machine_guid(text: &str) -> Option<Uuid> {
    let is_canonical = text.len() == 36
        && text
            .bytes()
            .enumerate()
            .all(|(at, c)| (c == b'-') == matches!(at, 8 | 13 | 18 | 23));
    if !is_canonical && (text.len() != 32 || text.contains('-')) {
        return None;
    }
    nd_text::uuid::parse(text).map(Uuid::from_bytes)
}

/// How many samples a memory engine keeps for a wish of `entries`. `align_entries_to_pagesize()` in C.
fn align_history(mode: DbMode, entries: u32) -> u32 {
    match mode {
        DbMode::DbEngine => 0,
        DbMode::None => MIN_HISTORY,
        DbMode::Alloc => entries.clamp(MIN_HISTORY, MAX_HISTORY),
        DbMode::Ram => entries
            .clamp(MIN_HISTORY, MAX_HISTORY)
            .next_multiple_of(PAGE_ENTRIES),
    }
}

fn or<'a>(given: &'a str, default: &'a str) -> &'a str {
    if given.is_empty() { default } else { given }
}

impl HostSpec<'_> {
    pub(crate) fn info(&self) -> HostInfo {
        let hostname = or(self.hostname, "localhost");
        HostInfo {
            hostname: hostname.into(),
            registry_hostname: or(self.registry_hostname, hostname).into(),
            os: or(self.os, "unknown").into(),
            timezone: or(self.timezone, "unknown").into(),
            abbreviated_timezone: or(self.abbreviated_timezone, "UTC").into(),
            utc_offset: self.utc_offset,
            program_name: or(self.program_name, "unknown").into(),
            program_version: or(self.program_version, "unknown").into(),
            update_every: self.update_every.max(1),
            ephemeral: self.ephemeral,
            system: self.system.clone(),
        }
    }

    fn make(
        &self,
        hosts: &Arc<Hosts>,
        shared: &Arc<Shared>,
        guid: Uuid,
        flags: HostFlags,
    ) -> Arc<Host> {
        Arc::new(Host {
            machine_guid: guid,
            machine_guid_text: self.machine_guid.into(),
            hosts: Arc::downgrade(hosts),
            shared: shared.clone(),
            is_localhost: false,
            mode: self.mode,
            history: align_history(self.mode, self.history),
            tiers: self.tiers.clone(),
            variables: Variables::default(),
            connection: Connection::default(),
            last_connected: AtomicI64::new(0),
            last_disconnected: AtomicI64::new(0),
            connections: AtomicU32::new(0),
            shortest_interval: AtomicU32::new(u32::MAX),
            node_id: ArcSwapOption::empty(),
            slots: Slots::default(),
            info: ArcSwap::from_pointee(self.info()),
            labels: ArcSwap::default(),
            pins: Pins::default(),
            presence: Default::default(),
            charts: RwLock::new(Charts {
                closed: flags.contains(HostFlags::ARCHIVED),
                ..Charts::default()
            }),
            flags: AtomicU32::new(flags.bits()),
        })
    }
}

impl Hosts {
    /// The host this daemon runs on. Define it before all others. A second call gives the first one back.
    pub fn define_localhost(
        self: &Arc<Self>,
        spec: &HostSpec<'_>,
        now: Seconds,
    ) -> Result<Arc<Host>, HostError> {
        let guid = machine_guid(spec.machine_guid).ok_or(HostError::InvalidMachineGuid)?;
        if let Some(known) = self.localhost() {
            return Ok(known);
        }
        let flags =
            HostFlags::COLLECTOR_ONLINE | HostFlags::METADATA_INFO | HostFlags::METADATA_UPDATE;
        let mut made = spec.make(self, self.shared()?, guid, flags);
        if let Some(host) = Arc::get_mut(&mut made) {
            host.is_localhost = true;
        }
        made.last_connected.store(now, Ordering::Relaxed);
        made.connection.activate();
        let host = self.localhost.get_or_init(|| made.clone()).clone();
        if Arc::ptr_eq(&host, &made) {
            self.index.write().insert(guid, host.clone());
            host.hooks().host_changed(&host);
        }
        Ok(host)
    }

    /// Creates a host that a child is about to collect, or brings the known one up to date and back from the archive. The
    /// host stays while the pin lives: keep it until the host is attached.
    ///
    /// A host that somebody has is refused and stays as it is: [`HostError::Local`] for this daemon and virtual nodes,
    /// [`HostError::Online`] for one with a child, [`HostError::Busy`] while work for the last child is not over. When
    /// several define a host at once, it gets the description of the one that attaches with its pin.
    pub fn define_host(
        self: &Arc<Self>,
        spec: &HostSpec<'_>,
        now: Seconds,
    ) -> Result<HostPin, HostError> {
        self.find_or_create(spec, By::Child, now)
    }

    fn find_or_create(
        self: &Arc<Self>,
        spec: &HostSpec<'_>,
        by: By,
        now: Seconds,
    ) -> Result<HostPin, HostError> {
        let guid = machine_guid(spec.machine_guid).ok_or(HostError::InvalidMachineGuid)?;
        loop {
            if let Some(known) = self.by_guid(&guid) {
                if self.has_ended() {
                    return Err(HostError::Busy);
                }
                let mut pin = known.pin().ok_or(HostError::Busy)?;
                let flags = known.flags();
                if flags.contains(HostFlags::PENDING_CONTEXT_LOAD) {
                    return Err(HostError::Busy);
                }
                if flags.contains(HostFlags::ARCHIVED) && known.mode != spec.mode {
                    drop(pin);
                    self.make_room(&known)?;
                    continue;
                }
                let definition = known.redefine(self, spec, by, now)?;
                pin.definition = Some(Box::new(definition));
                return Ok(pin);
            }
            // Orphan until somebody attaches, so that the cleanup finds a host that nobody ever did.
            let flags = HostFlags::ORPHAN | HostFlags::METADATA_INFO | HostFlags::METADATA_UPDATE;
            let host = spec.make(self, self.shared()?, guid, flags);
            host.last_disconnected.store(now, Ordering::Relaxed);
            let mut pin = host.pin().ok_or(HostError::Busy)?;
            // As a new host counts them.
            pin.definition = Some(Box::new(Definition {
                number: 0,
                info: spec.info(),
            }));
            if self.insert(&host)? {
                tracing::info!(host = %host.info().hostname, guid = %host.machine_guid_text, "new host");
                host.hooks().host_changed(&host);
                return Ok(pin);
            }
        }
    }

    /// A host that the metadata database knows from before the daemon started. Its charts wait for somebody to collect it.
    /// Contexts clear [`HostFlags::PENDING_CONTEXT_LOAD`] when they loaded what it has; until then it cannot be
    /// collected. A host that is known already is given back as it is.
    pub fn define_archived_host(
        self: &Arc<Self>,
        spec: &HostSpec<'_>,
        labels: Labels,
        last_connected: Seconds,
        now: Seconds,
    ) -> Result<Arc<Host>, HostError> {
        let guid = machine_guid(spec.machine_guid).ok_or(HostError::InvalidMachineGuid)?;
        loop {
            if let Some(known) = self.by_guid(&guid) {
                return Ok(known);
            }
            let flags = HostFlags::PENDING_CONTEXT_LOAD | HostFlags::ARCHIVED | HostFlags::ORPHAN;
            let host = spec.make(self, self.shared()?, guid, flags);
            host.labels.store(Arc::new(labels.clone()));
            let known_connection = if last_connected == 0 {
                now
            } else {
                last_connected
            };
            host.last_connected
                .store(known_connection, Ordering::Relaxed);
            if spec.ephemeral {
                // Its time to live starts now.
                host.last_disconnected.store(now, Ordering::Relaxed);
            }
            if self.insert(&host)? {
                return Ok(host);
            }
        }
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.has_ended.load(Ordering::Acquire)
    }
    /// False when another one is there already.
    fn insert(&self, host: &Arc<Host>) -> Result<bool, HostError> {
        let mut index = self.index.write();
        if self.has_ended() {
            return Err(HostError::Busy);
        }
        let is_new = !index.contains_key(&host.machine_guid);
        if is_new {
            index.insert(host.machine_guid, host.clone());
        }
        Ok(is_new)
    }

    /// Takes an archived host out, because one with other storage must take its place.
    fn make_room(&self, host: &Arc<Host>) -> Result<(), HostError> {
        let removal = host.try_begin_removal().ok_or(HostError::Busy)?;
        if !host.flags().contains(HostFlags::ARCHIVED) {
            return Err(HostError::Busy);
        }
        self.forget(removal, true);
        Ok(())
    }

    /// Creates a virtual node, or brings the known one up to date, and lets the caller collect it. Everything that the labels
    /// do not say is that of this host. Give all labels: those of the definition before are gone. A host that a child does
    /// not give up in time is refused and stays as it is. Whoever collects the node
    /// ends that with [`Host::release_virtual`].
    pub fn define_virtual_node(
        self: &Arc<Self>,
        guid: &str,
        hostname: &str,
        labels: &Labels,
        now: Seconds,
    ) -> Result<Arc<Host>, HostError> {
        let local = self.localhost().ok_or(HostError::Busy)?;
        let info = local.info();
        let mut system = SystemInfo::default();
        system.hops = 1;
        for field in &nd_system_info::SYSTEM_FIELDS {
            if let Some(value) = field.label.and_then(|label| labels.get(label)) {
                system.set(field.field, Some(value));
            }
        }
        if let Some(name) = labels.get("_os_name") {
            system.set(SystemField::HostOsName, Some(name));
        } else if labels
            .get("_os")
            .is_some_and(|os| os.eq_ignore_ascii_case("windows"))
        {
            system.set(SystemField::HostOsName, Some("Microsoft Windows"));
        }
        let ephemeral = labels
            .get("_is_ephemeral")
            .is_some_and(|value| is_true(value));
        let spec = HostSpec {
            machine_guid: guid,
            hostname,
            registry_hostname: hostname,
            os: "Netdata Virtual Host 1.0",
            timezone: &info.timezone,
            abbreviated_timezone: &info.abbreviated_timezone,
            utc_offset: info.utc_offset,
            program_name: &info.program_name,
            program_version: &info.program_version,
            update_every: info.update_every,
            ephemeral,
            system: Arc::new(system),
            mode: local.mode,
            history: local.history,
            tiers: local.tiers.clone(),
        };
        let known = self.find_or_create(&spec, By::Plugin, now)?;
        known.claim_virtual(now)?;
        known.change_info(|info| info.ephemeral = ephemeral);
        known.change_labels(|own| {
            let mut wanted = labels.clone();
            wanted.set(
                "_collector_machine_guid",
                &local.machine_guid_text,
                LabelSource::AUTO,
            );
            let ephemeral = if ephemeral { "true" } else { "false" };
            wanted.set("_is_ephemeral", ephemeral, LabelSource::CONFIG);
            own.replace_subset(&wanted, |_, _| true);
        });
        Ok(Arc::clone(&known))
    }
}

/// How the configuration writes true.
fn is_true(value: &str) -> bool {
    ["yes", "true", "on", "auto", "on demand"]
        .iter()
        .any(|word| value.eq_ignore_ascii_case(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_guids_are_complete() {
        // the table of rrdhost-unittest.c
        for valid in [
            "11111111-2222-3333-4444-555555555555",
            "ABCDEFab-cdef-ABCD-efab-cdefABCDEFab",
            "11111111222233334444555555555555",
        ] {
            assert!(machine_guid(valid).is_some(), "{valid}");
        }
        for invalid in [
            "",
            "hello",
            "11111111-2222-3333-4444-55555555555",
            "11111111-2222-3333-4444-55555555555g",
            "0000-0000-0000-0000-0000-0000-00000000",
            "11111111-2222-3333-4444-5555555555555",
            "11111111-2222-3333-4444-555555555555x",
            "11111111222233334444555555555555xxxx",
            "11111111222233334444555555555555----",
            "000000-00-0000000000-0000-0000000000",
        ] {
            assert!(machine_guid(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn memory_engines_keep_whole_pages() {
        assert_eq!(align_history(DbMode::DbEngine, 3600), 0);
        assert_eq!(align_history(DbMode::None, 3600), 5);
        assert_eq!(align_history(DbMode::Alloc, 1), 5);
        assert_eq!(align_history(DbMode::Alloc, 3600), 3600);
        assert_eq!(align_history(DbMode::Alloc, u32::MAX), 31_536_000);
        assert_eq!(align_history(DbMode::Ram, 1), 1024);
        assert_eq!(align_history(DbMode::Ram, 1025), 2048);
    }
}
