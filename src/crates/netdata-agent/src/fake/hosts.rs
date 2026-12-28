// SPDX-License-Identifier: GPL-3.0-or-later
//! The functions of `sys::hosts`, and the hosts that a test sets up.
use super::{
    FakeChart, FakeContext, Shared, State, c_string, gives,
    objects::{Data, HostData, Kind, Place},
    opaque, with,
};
use crate::sys::{
    Bytes,
    hosts::{HostContexts, HostPin, IdOf, RRDHOST, RRDHOST_ACQUIRED},
    text::STRING,
};
use std::{
    ffi::{CStr, c_char},
    mem::MaybeUninit,
};

/// Whether a host can be pinned and opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostState {
    /// Yes.
    Ready,
    /// Not now: something tries to remove it.
    Busy,
    /// It can be pinned, but its contexts are loading.
    Loading,
    /// It can be pinned, but its contexts could not be loaded.
    LoadFailed,
}

/// A host of the fake Agent.
#[derive(Clone, Copy)]
pub struct FakeHost {
    entry: Place,
    host: Place,
}

impl FakeHost {
    pub(super) fn find_or_add(guid: &str) -> Self {
        with(|state| {
            let entry = state.find(None, Kind::Entry, &c_string(guid));
            let entry = entry.unwrap_or_else(|| {
                let host = Data::Host(HostData {
                    name: None,
                    registry_name: None,
                    labels: Vec::new(),
                    state: HostState::Ready,
                    database_id: None,
                    cloud_id: None,
                    connected: None,
                    variables: Vec::new(),
                });
                let host = state.add(None, guid, host);
                state.add(None, guid, Data::Entry { host })
            });
            let Data::Entry { host } = state.object(entry).data else {
                unreachable!("the index has only entries");
            };
            Self {
                entry: Place::new(state, entry),
                host: Place::new(state, host),
            }
        })
    }

    /// The context with this id. It is added when the host does not have it.
    pub fn context(self, id: &str) -> FakeContext {
        let data = |_: &mut State| Data::Context;
        FakeContext(Place::find_or_add(Some(self.host), Kind::Context, id, data))
    }

    /// The chart with this id. It is added when the host does not have it: named like its id, with no other text, no label and
    /// no dimension, and never collected.
    pub fn chart(self, id: &str) -> FakeChart {
        FakeChart::find_or_add(self.host, id)
    }

    /// Changes the hostname, which is empty at first.
    pub fn set_name(self, text: &str) -> Self {
        let text = with(|state| state.share(text));
        self.change(|host| host.name = text)
    }

    /// Changes the name in the registry, which is empty at first.
    pub fn set_registry_name(self, text: &str) -> Self {
        let text = with(|state| state.share(text));
        self.change(|host| host.registry_name = text)
    }

    /// Replaces all labels.
    pub fn set_labels(self, pairs: &[(&str, &str)]) -> Self {
        let pairs = share_labels(pairs);
        self.change(|host| host.labels = pairs)
    }

    /// Changes whether the host can be opened. This does not touch who has it open.
    pub fn set_state(self, new: HostState) -> Self {
        self.change(|host| host.state = new)
    }

    /// Changes the id in the database of the Agent.
    pub fn set_database_id(self, id: [u8; 16]) -> Self {
        self.change(|host| host.database_id = Some(id))
    }

    /// Changes the id that Cloud has given.
    pub fn set_cloud_id(self, id: [u8; 16]) -> Self {
        self.change(|host| host.cloud_id = Some(id))
    }

    /// The host is collected since this second, and sends no past any more.
    pub fn set_connected(self, second: i64) -> Self {
        self.change(|host| host.connected = Some(second))
    }

    /// Sets a variable of the host, which has none with this name yet.
    pub fn add_variable(self, name: &str, value: f64) -> Self {
        self.change(|host| host.variables.push((name.as_bytes().into(), value)))
    }

    /// Removes the host, unless somebody has it open: then nothing happens and the result is false.
    pub fn remove(self) -> bool {
        with(|state| {
            let (entry, host) = (self.entry.address(state), self.host.address(state));
            let free = state.object(host).held == 0 && !state.object(host).kept;
            if free {
                state.free(host);
                state.delete(entry);
            }
            free
        })
    }

    fn change(self, change: impl FnOnce(&mut HostData)) -> Self {
        self.host.change(|object| {
            let Data::Host(host) = &mut object.data else {
                unreachable!("this is a host");
            };
            change(host);
        });
        self
    }
}

pub(super) fn share_labels(pairs: &[(&str, &str)]) -> Vec<(Shared, Shared)> {
    let share = |&(name, value): &(&str, &str)| {
        assert!(!name.is_empty(), "a label has a name");
        with(|state| (state.share(name), state.share(value)))
    };
    pairs.iter().map(share).collect()
}

impl State {
    /// Writes labels as C does it, and returns how many there are.
    ///
    /// # Safety
    /// `pairs` has room for `capacity` labels.
    pub(super) unsafe fn copy_labels(
        &mut self,
        labels: &[(Shared, Shared)],
        pairs: *mut *mut STRING,
        capacity: usize,
    ) -> usize {
        if labels.len() <= capacity {
            for (at, text) in labels
                .iter()
                .flat_map(|pair| [&pair.0, &pair.1])
                .enumerate()
            {
                let text = self.give(text);
                // SAFETY: there is room for two texts of each label.
                unsafe { pairs.add(at).write(text) };
            }
        }
        labels.len()
    }
}

/// Pins a host, if nobody tries to remove it.
///
/// # Safety
/// `pinned` is a place to write to.
unsafe fn pin(state: &mut State, address: usize, pinned: *mut *mut RRDHOST) -> HostPin {
    let object = state.object(address);
    let Data::Host(host) = &object.data else {
        unreachable!("this is a host");
    };
    if host.state == HostState::Busy {
        return HostPin::Busy;
    }
    object.held += 1;
    // SAFETY: the caller promises it.
    unsafe { pinned.write(opaque(Some(address))) };
    HostPin::Pinned
}

/// Reads a host that Rust may use, or gives the empty value.
fn read<R: Default>(function: &str, host: *const RRDHOST, read: impl FnOnce(&HostData) -> R) -> R {
    with(|state| {
        if !state.usable(function, Kind::Host, host) {
            return R::default();
        }
        let Data::Host(host) = &state.object(host.addr()).data else {
            unreachable!("this is a host");
        };
        read(host)
    })
}

agent_functions! { hosts:
    fn rrdhost_find_and_acquire(machine_guid: *const c_char) -> *mut RRDHOST_ACQUIRED {
        // SAFETY: the caller gives a text with a NUL at the end.
        let guid = unsafe { CStr::from_ptr(machine_guid) };
        with(|state| {
            if guid.is_empty() {
                state.fault("rrdhost_find_and_acquire gets an empty GUID");
            }
            let entry = state.find(None, Kind::Entry, &guid.into());
            entry.inspect(|entry| state.object(*entry).held += 1)
        })
        .map_or(opaque(None), |entry| opaque(Some(entry)))
    }

    fn rrdhost_acquired_release(entry: *mut RRDHOST_ACQUIRED) {
        with(|state| state.release("rrdhost_acquired_release", Kind::Entry, entry));
    }

    fn nd_agent_host_entry_next(after: *mut RRDHOST_ACQUIRED) -> *mut RRDHOST_ACQUIRED {
        opaque(with(|state| state.next("nd_agent_host_entry_next", None, Kind::Entry, after)))
    }

    fn nd_agent_host_entry_guid(entry: *const RRDHOST_ACQUIRED) -> *const c_char {
        with(|state| state.id("nd_agent_host_entry_guid", Kind::Entry, entry))
    }

    fn nd_agent_host_entry_identity(
        entry: *mut RRDHOST_ACQUIRED,
        name: *mut *mut STRING,
        cloud_id: *mut [u8; 16],
    ) -> bool {
        with(|state| {
            if !state.usable("nd_agent_host_entry_identity", Kind::Entry, entry) {
                return false;
            }
            let entry = state.object(entry.addr());
            let Data::Entry { host: address } = entry.data else {
                unreachable!("this is an entry");
            };
            if entry.deleted {
                return false;
            }
            let Data::Host(host) = &state.object(address).data else {
                unreachable!("an entry has a host");
            };
            let (text, id) = (host.name.clone(), host.cloud_id.unwrap_or_default());
            // SAFETY: the caller gives two places to write to.
            unsafe {
                name.write(state.give(&text));
                cloud_id.write(id);
            }
            true
        })
    }

    fn nd_agent_host_pin(entry: *mut RRDHOST_ACQUIRED, host: *mut *mut RRDHOST) -> MaybeUninit<HostPin> {
        gives(with(|state| {
            if !state.usable("nd_agent_host_pin", Kind::Entry, entry) {
                return HostPin::Gone;
            }
            let entry = state.object(entry.addr());
            let Data::Entry { host: address } = entry.data else {
                unreachable!("this is an entry");
            };
            if entry.deleted {
                return HostPin::Gone;
            }
            // SAFETY: the caller gives a place to write to.
            unsafe { pin(state, address, host) }
        }))
    }

    fn nd_agent_host_pin_by_id(
        id: *const [u8; 16],
        whose: IdOf,
        host: *mut *mut RRDHOST,
    ) -> MaybeUninit<HostPin> {
        // SAFETY: the caller gives an id.
        let id = Some(unsafe { *id });
        gives(with(|state| {
            let mut result = HostPin::Gone;
            for entry in state.hosts.clone() {
                let Data::Entry { host: address } = state.object(entry).data else {
                    unreachable!("the index has only entries");
                };
                // the host of a deleted entry is freed
                let Some(object) = state.objects.get(&address) else {
                    continue;
                };
                let Data::Host(data) = &object.data else {
                    unreachable!("an entry has a host");
                };
                let own = match whose {
                    IdOf::Database => data.database_id,
                    IdOf::Cloud => data.cloud_id,
                };
                if own == id {
                    // SAFETY: the caller gives a place to write to.
                    result = unsafe { pin(state, address, host) };
                    if result == HostPin::Pinned {
                        break;
                    }
                }
            }
            result
        }))
    }

    fn nd_agent_host_own() -> *mut RRDHOST {
        // the first question adds it
        let host = FakeHost::find_or_add("own");
        host.host.change(|object| object.kept = true);
        opaque(Some(with(|state| host.host.address(state))))
    }

    fn nd_agent_host_unpin(host: *mut RRDHOST) {
        with(|state| {
            state.release("nd_agent_host_unpin", Kind::Host, host);
            let object = state.objects.get(&host.addr());
            if object.is_some_and(|object| object.held == 0) && state.has_series(host.addr()) {
                state.fault("nd_agent_host_unpin comes before a series of the host is closed");
            }
        });
    }

    fn nd_agent_host_guid(host: *const RRDHOST) -> *const c_char {
        with(|state| state.id("nd_agent_host_guid", Kind::Host, host))
    }

    fn nd_agent_host_name(host: *mut RRDHOST) -> *mut STRING {
        let name = read("nd_agent_host_name", host, |host| host.name.clone());
        with(|state| state.give(&name))
    }

    fn nd_agent_host_labels(
        host: *mut RRDHOST,
        pairs: *mut *mut STRING,
        capacity: usize,
    ) -> usize {
        let labels = read("nd_agent_host_labels", host, |host| host.labels.clone());
        // SAFETY: the caller gives the room.
        with(|state| unsafe { state.copy_labels(&labels, pairs, capacity) })
    }

    fn nd_agent_host_registry_name(host: *mut RRDHOST) -> *mut STRING {
        let name = read("nd_agent_host_registry_name", host, |host| host.registry_name.clone());
        with(|state| state.give(&name))
    }

    fn nd_agent_host_contexts(host: *const RRDHOST) -> MaybeUninit<HostContexts> {
        let state = read("nd_agent_host_contexts", host, |host| Some(host.state));
        gives(match state {
            Some(HostState::Ready | HostState::Busy) => HostContexts::Loaded,
            Some(HostState::Loading) => HostContexts::Loading,
            Some(HostState::LoadFailed) | None => HostContexts::Failed,
        })
    }

    fn nd_agent_host_is_collected(host: *const RRDHOST) -> bool {
        read("nd_agent_host_is_collected", host, |host| host.connected.is_some())
    }

    fn nd_agent_host_is_online(host: *mut RRDHOST) -> bool {
        read("nd_agent_host_is_online", host, |host| host.connected.is_some())
    }

    fn nd_agent_host_online_since(host: *mut RRDHOST) -> i64 {
        read("nd_agent_host_online_since", host, |host| host.connected.unwrap_or(0))
    }

    fn nd_agent_host_cloud_id(host: *const RRDHOST, id: *mut [u8; 16]) {
        let own = read("nd_agent_host_cloud_id", host, |host| host.cloud_id.unwrap_or_default());
        // SAFETY: the caller gives a place to write to.
        unsafe { id.write(own) };
    }

    fn nd_agent_host_variable(host: *mut RRDHOST, name: Bytes, value: *mut f64) -> bool {
        // SAFETY: the bytes are valid for the call.
        let name = unsafe { name.get() };
        let found = read("nd_agent_host_variable", host, |host| {
            host.variables.iter().find(|(its, _)| **its == *name).map(|(_, value)| *value)
        });
        // SAFETY: the caller gives a place to write to.
        found.map(|found| unsafe { value.write(found) }).is_some()
    }
}
