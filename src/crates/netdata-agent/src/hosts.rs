// SPDX-License-Identifier: GPL-3.0-or-later
//! The hosts that the Agent knows: itself, its children and its virtual nodes.
use crate::{
    Agent, Context, Contexts, Labels, Text,
    labels::Pairs,
    sys::{Bytes, hosts as sys},
    text::{borrowed, c_text},
    walk::Walk,
};
use std::{
    iter::FusedIterator,
    mem::MaybeUninit,
    ptr::{self, NonNull},
    rc::Rc,
};

impl Agent {
    /// All hosts, in the order in which the Agent got to know them.
    pub fn hosts(self) -> Hosts {
        Hosts(Walk::new())
    }

    /// The host with this machine GUID.
    pub fn host(self, guid: &[u8]) -> Option<HostEntry> {
        let guid = c_text(guid)?;
        // SAFETY: the GUID is not empty and ends with a NUL.
        let raw = unsafe { sys::rrdhost_find_and_acquire(guid.as_ptr()) };
        // SAFETY: the function gives a reference to its caller, or null.
        unsafe { HostEntry::from_raw(raw) }
    }

    /// The host with this id, which does not wait for its contexts, as [`HostEntry::pin`].
    pub fn host_with_id(self, id: &[u8; 16], whose: sys::IdOf) -> Result<Host, Unavailable> {
        // SAFETY: the id is valid for the call, and C gets a place to write to.
        Host::pinned(|host| unsafe { sys::nd_agent_host_pin_by_id(id, whose, host) })
    }

    /// The host that is the Agent itself.
    pub fn own_host(self) -> Host {
        // SAFETY: it stays as long as an `Agent` may be used.
        unsafe { Host::lent(sys::nd_agent_host_own()) }
    }
}

/// An iterator over the hosts of the Agent. It holds no lock between its steps, and it also meets the hosts that are
/// added in the meantime.
pub struct Hosts(Walk<HostEntry>);

impl Iterator for Hosts {
    type Item = HostEntry;

    fn next(&mut self) -> Option<HostEntry> {
        self.0.step(|last| {
            let after = last.map_or(ptr::null_mut(), HostEntry::as_ptr);
            // SAFETY: the walk holds the entry.
            let raw = unsafe { sys::nd_agent_host_entry_next(after) };
            // SAFETY: the function gives a reference to its caller, or null.
            unsafe { HostEntry::from_raw(raw) }
        })
    }
}

impl FusedIterator for Hosts {}

/// A host that the Agent knows. Its data needs [`open`](Self::open).
#[derive(Clone)]
pub struct HostEntry(Rc<Entry>);

/// Invariant: it owns one reference on an entry of the index of the hosts.
struct Entry(NonNull<sys::RRDHOST_ACQUIRED>);

impl Drop for Entry {
    fn drop(&mut self) {
        // SAFETY: this value owns the reference and gives it back once.
        unsafe { sys::rrdhost_acquired_release(self.0.as_ptr()) }
    }
}

/// Why a host cannot be opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unavailable {
    /// Something tries to remove it, or, for [`HostEntry::open`], its contexts are still loading. Try again later.
    Busy,
    /// The Agent does not have this host any more. When it was added again, only a new search finds it.
    Gone,
    /// The Agent could not load its contexts, and does not try again. Only [`HostEntry::open`] says it.
    LoadFailed,
}

impl HostEntry {
    /// # Safety
    /// The caller owns a reference on the entry and does not use it again, or `raw` is null.
    unsafe fn from_raw(raw: *mut sys::RRDHOST_ACQUIRED) -> Option<Self> {
        NonNull::new(raw).map(|raw| Self(Rc::new(Entry(raw))))
    }

    pub(crate) fn as_ptr(&self) -> *mut sys::RRDHOST_ACQUIRED {
        self.0.0.as_ptr()
    }

    /// The machine GUID.
    pub fn guid(&self) -> &[u8] {
        // SAFETY: this value holds the entry, and so the bytes.
        unsafe { borrowed(sys::nd_agent_host_entry_guid(self.as_ptr())) }
    }

    /// What people and Cloud know the host by, also of one that [`pin`](Self::pin) refuses. `None` when the host is gone.
    pub fn identity(&self) -> Option<HostIdentity> {
        let (mut name, mut cloud_id) = (ptr::null_mut(), [0; 16]);
        // SAFETY: this value holds the entry, and the others are places to write to.
        unsafe { sys::nd_agent_host_entry_identity(self.as_ptr(), &mut name, &mut cloud_id) }.then(
            || HostIdentity {
                // SAFETY: C has written it, and the reference is ours.
                name: unsafe { Text::from_raw(name) },
                cloud_id: known_id(cloud_id),
            },
        )
    }

    /// Opens the host for reading, once its contexts are loaded. It does not wait for the host: who gets
    /// [`Unavailable::Busy`] tries again.
    pub fn open(&self) -> Result<Host, Unavailable> {
        let host = self.pin()?;
        match host.has_contexts() {
            sys::HostContexts::Loaded => Ok(host),
            sys::HostContexts::Loading => Err(Unavailable::Busy),
            sys::HostContexts::Failed => Err(Unavailable::LoadFailed),
        }
    }

    /// The same without a look at the contexts: [`Host::contexts`] may not have all of them. It is for who needs only the host
    /// and its charts.
    pub fn pin(&self) -> Result<Host, Unavailable> {
        // SAFETY: this value holds the entry, and C gets a place to write to.
        Host::pinned(|host| unsafe { sys::nd_agent_host_pin(self.as_ptr(), host) })
    }
}

/// What people and Netdata Cloud know a host by, at one moment.
#[derive(Clone, Debug)]
pub struct HostIdentity {
    /// The hostname.
    pub name: Text,
    /// The id that Cloud has given to the host.
    pub cloud_id: Option<[u8; 16]>,
}

/// C has zeros for a host without an id.
fn known_id(id: [u8; 16]) -> Option<[u8; 16]> {
    (id != [0; 16]).then_some(id)
}

/// An open host. The Agent does not remove or archive it while a clone of this value, or anything that was found in the
/// host, is alive. So hold it for one request, and never store it.
///
/// It stays on its thread, because the lock behind it belongs to the thread:
/// ```compile_fail,E0277
/// fn send<T: Send>(_: T) {}
/// fn example(host: netdata_agent::Host) {
///     send(host);
/// }
/// ```
/// ```no_run
/// fn keep<T>(_: T) {}
/// fn example(host: netdata_agent::Host) {
///     keep(host);
/// }
/// ```
///
/// Other code cannot make one without `unsafe`, it comes from [`HostEntry::open`]:
/// ```compile_fail,E0423
/// fn example() -> netdata_agent::Host {
///     netdata_agent::Host(todo!())
/// }
/// ```
/// ```no_run
/// fn example(entry: netdata_agent::HostEntry) -> netdata_agent::Host {
///     entry.open().unwrap()
/// }
/// ```
#[derive(Clone)]
pub struct Host(Rc<Pin>);

/// Invariant: it owns one pin of the host, which this thread took, or somebody else keeps the host as long as this value.
struct Pin {
    host: NonNull<sys::RRDHOST>,
    is_own: bool,
}

impl Drop for Pin {
    fn drop(&mut self) {
        if self.is_own {
            // SAFETY: this value owns the pin and gives it back once. It is not `Send`, so the thread is the same. What was
            // found in the host owns a clone of the `Host`, so all of it is given back.
            unsafe { sys::nd_agent_host_unpin(self.host.as_ptr()) }
        }
    }
}

impl Host {
    /// `pin` is a function of C that writes the host only when it has pinned it.
    fn pinned(
        pin: impl FnOnce(*mut *mut sys::RRDHOST) -> MaybeUninit<sys::HostPin>,
    ) -> Result<Self, Unavailable> {
        let mut host = ptr::null_mut();
        let result = pin(&mut host);
        // SAFETY: C has written what it returns.
        match unsafe { sys::HostPin::known(result) } {
            Some(sys::HostPin::Pinned) => Ok(Self(Rc::new(Pin {
                // SAFETY: C has written the pointer of a host, and the pin is ours.
                host: unsafe { NonNull::new_unchecked(host) },
                is_own: true,
            }))),
            Some(sys::HostPin::Busy) => Err(Unavailable::Busy),
            Some(sys::HostPin::Gone) | None => Err(Unavailable::Gone),
        }
    }

    /// The way for a host that C gives to Rust for a call.
    ///
    /// # Safety
    /// `host` is one of the Agent, and it is not removed as long as this value, a clone of it, or anything that was found in the
    /// host is alive.
    pub unsafe fn lent(host: *mut sys::RRDHOST) -> Self {
        Self(Rc::new(Pin {
            // SAFETY: the caller promises that it is a host.
            host: unsafe { NonNull::new_unchecked(host) },
            is_own: false,
        }))
    }

    /// The host for C. It is kept as long as this value.
    pub fn as_ptr(&self) -> *mut sys::RRDHOST {
        self.0.host.as_ptr()
    }

    /// The machine GUID.
    pub fn guid(&self) -> &[u8] {
        // SAFETY: the host is kept, and so are the bytes.
        unsafe { borrowed(sys::nd_agent_host_guid(self.as_ptr())) }
    }

    /// The hostname that the host has now.
    pub fn name(&self) -> Text {
        // SAFETY: the host is kept, and the reference that C gives is ours.
        unsafe { Text::from_raw(sys::nd_agent_host_name(self.as_ptr())) }
    }

    /// The labels that the host has now.
    pub fn labels(&self) -> Labels {
        // SAFETY: the host is kept, and C gets the room that it is told of. It writes the labels as this wants them.
        unsafe {
            Pairs::read(|pairs, capacity| sys::nd_agent_host_labels(self.as_ptr(), pairs, capacity))
        }
    }

    /// The name that the host has in the registry.
    pub fn registry_name(&self) -> Text {
        // SAFETY: the host is kept, and the reference that C gives is ours.
        unsafe { Text::from_raw(sys::nd_agent_host_registry_name(self.as_ptr())) }
    }

    /// The id that Netdata Cloud has given to the host.
    pub fn cloud_id(&self) -> Option<[u8; 16]> {
        let mut id = [0; 16];
        // SAFETY: the host is kept, and `id` is a place to write to.
        unsafe { sys::nd_agent_host_cloud_id(self.as_ptr(), &mut id) };
        known_id(id)
    }

    /// The host is the Agent itself, and not a child or a virtual node.
    pub fn is_own(&self) -> bool {
        // SAFETY: nothing is asked of the caller.
        self.as_ptr() == unsafe { sys::nd_agent_host_own() }
    }

    /// Something collects for the host: a child that does not stream to the Agent has nothing.
    pub fn is_collected(&self) -> bool {
        // SAFETY: the host is kept.
        unsafe { sys::nd_agent_host_is_collected(self.as_ptr()) }
    }

    /// The host is collected, and has sent all of its past. This can wait for the network.
    pub fn is_online(&self) -> bool {
        // SAFETY: the host is kept.
        unsafe { sys::nd_agent_host_is_online(self.as_ptr()) }
    }

    /// The second since which the host is online. It says nothing about one that is not, and is 0 for a child
    /// that has gone. This can wait for the network.
    pub fn online_since(&self) -> i64 {
        // SAFETY: the host is kept.
        unsafe { sys::nd_agent_host_online_since(self.as_ptr()) }
    }

    /// Whether [`contexts`](Self::contexts) has all contexts: at the start they are read from the database.
    pub fn has_contexts(&self) -> sys::HostContexts {
        // SAFETY: the host is kept, and C has written what it returns.
        let contexts =
            unsafe { sys::HostContexts::known(sys::nd_agent_host_contexts(self.as_ptr())) };
        contexts.unwrap_or(sys::HostContexts::Failed)
    }

    /// The host has no charts in memory.
    pub fn is_archived(&self) -> bool {
        // SAFETY: the host is kept.
        unsafe { sys::nd_agent_host_is_archived(self.as_ptr()) }
    }

    /// The short name of the host's time zone, such as `EET`, and its seconds from UTC now.
    pub fn timezone(&self) -> (Text, i32) {
        let mut offset = 0;
        // SAFETY: the host is kept, `offset` is a place to write to, and the reference that C gives is ours.
        let name =
            unsafe { Text::from_raw(sys::nd_agent_host_timezone(self.as_ptr(), &mut offset)) };
        (name, offset)
    }

    /// The value of a variable that a collector has set for the host.
    pub fn variable(&self, name: &[u8]) -> Option<f64> {
        let mut value = 0.0;
        // SAFETY: the host is kept, the name is valid for the call, and `value` is a place to write to.
        unsafe { sys::nd_agent_host_variable(self.as_ptr(), Bytes::of(name), &mut value) }
            .then_some(value)
    }

    /// The contexts of the host, in the order in which they were added.
    pub fn contexts(&self) -> Contexts {
        Contexts::new(self.clone())
    }

    /// The context with this id, such as `system.cpu`.
    pub fn context(&self, id: &[u8]) -> Option<Context> {
        Context::find(self, &c_text(id)?)
    }
}
