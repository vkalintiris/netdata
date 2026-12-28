// SPDX-License-Identifier: GPL-3.0-or-later
//! Hosts: `src/database/rrdhost-rust.c`, and two functions of `src/database/rrdhost.c`.
//!
//! A host that comes as `RRDHOST` is pinned by the caller, or its caller keeps it for the call. The caller of the functions here
//! may hold the lock of an alert engine: none of them waits for one.
use super::*;
use text::STRING;

agent_types! {
    /// A host. It is used only while somebody keeps it.
    RRDHOST = struct rrdhost;
    /// An entry of the index of the hosts. It keeps the entry, not the host: the host can go away.
    RRDHOST_ACQUIRED = struct rrdhost_acquired;
}

/// What `nd_agent_host_pin` and `nd_agent_host_pin_by_id` did.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostPin {
    /// The host is pinned.
    Pinned,
    /// Ask again later: something tries to remove the host. The attempt may fail, so this does not say that the host goes
    /// away.
    Busy,
    /// The host is removed. The index has no entry for this GUID or id, or another one than this.
    Gone,
}

given_by_c!(HostPin: Pinned, Busy, Gone);

/// Whether the contexts of a host are in memory: at the start they are read from the database.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostContexts {
    /// All of them are there.
    Loaded,
    /// Not yet all of them.
    Loading,
    /// They could not be loaded, and nobody tries again.
    Failed,
}

given_by_c!(HostContexts: Loaded, Loading, Failed);

/// Who has given an id to a host.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IdOf {
    /// The database of the Agent knows it by this one, which is made from its GUID.
    Database,
    /// Netdata Cloud.
    Cloud,
}

unsafe extern "C" {
    /// Looks up a host in the index. Returns null when the index does not have it. The caller owns the entry and gives
    /// it back with `rrdhost_acquired_release`.
    ///
    /// `machine_guid` is not empty. Takes the lock of the index inside.
    pub fn rrdhost_find_and_acquire(machine_guid: *const c_char) -> *mut RRDHOST_ACQUIRED;

    /// Gives back an entry. The pin of its host does not depend on it, so the order of the two is free.
    ///
    /// May take the lock of the index inside.
    pub fn rrdhost_acquired_release(entry: *mut RRDHOST_ACQUIRED);

    /// The next entry of the index after `after`, in the order in which the hosts were added, or null at the end. A
    /// null `after` gives the first entry. The caller owns the result and gives it back with
    /// `rrdhost_acquired_release`.
    ///
    /// The caller holds `after` and keeps it. The step also works when that host was removed in the meantime, and it
    /// skips the entries of removed hosts. Takes the lock of the index's list inside.
    pub fn nd_agent_host_entry_next(after: *mut RRDHOST_ACQUIRED) -> *mut RRDHOST_ACQUIRED;

    /// The GUID of the host, also when the host is gone. The bytes stay where they are, and unchanged, as long as the
    /// caller holds the entry. Takes no lock.
    pub fn nd_agent_host_entry_guid(entry: *const RRDHOST_ACQUIRED) -> *const c_char;

    /// Writes the name of the host of an entry, and the id that Cloud has given to the host, zeros without one. Returns false,
    /// and writes nothing, when the host is removed. The caller owns the reference on the name and gives it back with
    /// `string_freez`.
    ///
    /// The host needs no pin, so it also works while something tries to remove the host. Waits for `rrd_rdlock()`, and takes the
    /// lock of the host's names inside it.
    pub fn nd_agent_host_entry_identity(
        entry: *mut RRDHOST_ACQUIRED,
        name: *mut *mut STRING,
        cloud_id: *mut [u8; 16],
    ) -> bool;

    /// Pins the host of an entry: until `nd_agent_host_unpin` the host is not removed. Writes `host` only for `PINNED`,
    /// and only then there is something to give back.
    ///
    /// The value of the entry can point to a host that is freed. So this looks up the GUID again under `rrd_rdlock()`,
    /// and compares the entries, not the addresses of the hosts, before it touches the host.
    ///
    /// Waits for `rrd_rdlock()`, but not for a removal. The caller keeps the entry. One thread may pin a host several times,
    /// and unpins it as often.
    pub fn nd_agent_host_pin(
        entry: *mut RRDHOST_ACQUIRED,
        host: *mut *mut RRDHOST,
    ) -> MaybeUninit<HostPin>;

    /// The same for the host with this id. The id of a host from its GUID is the same in whatever way that is written.
    ///
    /// When several hosts have the id, it pins the first one that is not busy. Waits for `rrd_rdlock()`.
    pub fn nd_agent_host_pin_by_id(
        id: *const [u8; 16],
        whose: IdOf,
        host: *mut *mut RRDHOST,
    ) -> MaybeUninit<HostPin>;

    /// The Agent itself. It needs no pin: it is there from before the threads of the Agent start until after they end.
    /// Takes no lock.
    pub fn nd_agent_host_own() -> *mut RRDHOST;

    /// Gives back one pin, on the thread that took it. Takes no lock, and never waits.
    pub fn nd_agent_host_unpin(host: *mut RRDHOST);

    /// The GUID of a pinned host. The bytes stay where they are, and unchanged, as long as the host is pinned. Takes no
    /// lock.
    pub fn nd_agent_host_guid(host: *const RRDHOST) -> *const c_char;

    /// The name that a pinned host has now. The caller owns the reference and gives it back with `string_freez`.
    ///
    /// Takes the lock of the host's names inside (`rrdhost_update_lock`).
    pub fn nd_agent_host_name(host: *mut RRDHOST) -> *mut STRING;

    /// Copies references to the labels of a pinned host, and returns how many labels it has.
    ///
    /// `pairs` has room for `capacity` labels, which are 2 * `capacity` pointers: the name of the first label, its
    /// value, the name of the second label, and so on. It may be any pointer when `capacity` is 0.
    /// - The result is not larger than `capacity`: that many labels are written. The caller owns one reference on each
    ///   name and each value, and gives it back with `string_freez`.
    /// - The result is larger: the caller owns nothing and does not read `pairs`. What was taken on the way is given
    ///   back before the return. The caller asks again with more room; the number can have changed by then.
    ///
    /// All labels are of one moment. Their order means nothing. No name is empty, and none comes twice. A host without
    /// a set of labels has 0. Takes the lock of the labels inside, once.
    pub fn nd_agent_host_labels(
        host: *mut RRDHOST,
        pairs: *mut *mut STRING,
        capacity: usize,
    ) -> usize;

    /// The name that a host has in the registry. The caller owns the reference and gives it back with `string_freez`.
    ///
    /// Takes the lock of the host's names inside.
    pub fn nd_agent_host_registry_name(host: *mut RRDHOST) -> *mut STRING;

    /// Whether the contexts of a host are loaded. Who walks them earlier finds some of them. Takes no lock.
    pub fn nd_agent_host_contexts(host: *const RRDHOST) -> MaybeUninit<HostContexts>;

    /// Something collects for the host: it is the Agent itself, a virtual node, or a child that is connected. Takes no lock.
    pub fn nd_agent_host_is_collected(host: *const RRDHOST) -> bool;

    /// The host is collected, and has sent all of its past. Takes the lock of the host's receiver inside, which can wait for the
    /// network.
    pub fn nd_agent_host_is_online(host: *mut RRDHOST) -> bool;

    /// The second since which the host is online: for a child the time when it connected, for others the start of the Agent.
    /// Says nothing about one that is not online, and is 0 for a child that has gone. Takes the same lock.
    pub fn nd_agent_host_online_since(host: *mut RRDHOST) -> i64;

    /// Writes the id that Cloud has given to the host, zeros without one. Takes no lock.
    pub fn nd_agent_host_cloud_id(host: *const RRDHOST, id: *mut [u8; 16]);

    /// Whether the host is archived: it has no charts in memory. Takes no lock.
    pub fn nd_agent_host_is_archived(host: *const RRDHOST) -> bool;

    /// The short name of the host's time zone, and its seconds from UTC now. The caller owns the reference and gives it back with
    /// `string_freez`. Takes the lock of the host's names inside.
    pub fn nd_agent_host_timezone(host: *mut RRDHOST, utc_offset: *mut i32) -> *mut STRING;

    /// Writes the value of a variable that a collector has set for the host. Returns false, and writes nothing, if there is
    /// none. Takes the lock of the variables inside.
    pub fn nd_agent_host_variable(host: *mut RRDHOST, name: Bytes, value: *mut f64) -> bool;
}
