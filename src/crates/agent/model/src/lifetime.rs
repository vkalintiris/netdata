// SPDX-License-Identifier: GPL-3.0-or-later
//! Two gates of a host. [`Pins`] decide between those who bring it to life and those who remove it. [`Connection`] gives each
//! data collection an id, so that the end of one that is over already changes nothing.

use std::sync::{
    Arc,
    atomic::{AtomicI32, Ordering},
};

use parking_lot::Mutex;

use crate::{Host, HostInfo};

/// How many hold the host; negative while it is being removed, and for ever once it was.
#[derive(Debug, Default)]
pub(crate) struct Pins(AtomicI32);

const REMOVING: i32 = i32::MIN;

/// While it lives, nobody removes the host. A receiver, a virtual node or a loader holds one from the lookup until the host
/// is live, and requests hold one while they work on the host. It is no lock and may be held across an `await`.
pub struct HostPin {
    host: Arc<Host>,
    pub(crate) definition: Option<Box<Definition>>,
}

/// How whoever got the pin from [`crate::Hosts::define_host`] described the host. Another one may describe it before the
/// first is attached, and then the description of the owner must win.
pub(crate) struct Definition {
    pub number: u64,
    pub info: HostInfo,
}

/// The right to remove a host. Dropping it gives the host back; [`HostRemoval::finish`] makes the removal final.
pub struct HostRemoval(Arc<Host>);

impl Host {
    /// None when the host is being removed or was removed: look it up again, and create it when it is gone.
    pub fn pin(self: &Arc<Self>) -> Option<HostPin> {
        let mut pins = self.pins.0.load(Ordering::Relaxed);
        while pins >= 0 {
            match self.pins.0.compare_exchange_weak(
                pins,
                pins + 1,
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    return Some(HostPin {
                        host: self.clone(),
                        definition: None,
                    });
                }
                Err(now) => pins = now,
            }
        }
        None
    }
    /// None when somebody holds the host. The caller must check again that the host can go: it may have come to life since
    /// it was chosen.
    pub fn try_begin_removal(self: &Arc<Self>) -> Option<HostRemoval> {
        self.pins
            .0
            .compare_exchange(0, REMOVING, Ordering::Acquire, Ordering::Relaxed)
            .ok()?;
        Some(HostRemoval(self.clone()))
    }
}

impl std::ops::Deref for HostPin {
    type Target = Arc<Host>;
    fn deref(&self) -> &Arc<Host> {
        &self.host
    }
}
impl Drop for HostPin {
    fn drop(&mut self) {
        self.host.pins.0.fetch_sub(1, Ordering::Release);
    }
}
impl std::ops::Deref for HostRemoval {
    type Target = Arc<Host>;
    fn deref(&self) -> &Arc<Host> {
        &self.0
    }
}
impl HostRemoval {
    /// After the host left the index. Nobody can pin it any more.
    pub fn finish(self) {
        self.0.pins.0.store(REMOVING + 1, Ordering::Release);
    }
}
impl Drop for HostRemoval {
    fn drop(&mut self) {
        // Fails after `finish`.
        let _ = self
            .0
            .pins
            .0
            .compare_exchange(REMOVING, 0, Ordering::Release, Ordering::Relaxed);
    }
}

#[derive(Debug, Default)]
struct ConnectionState {
    id: u32,
    active: bool,
}

/// The data collection of a host: one for each time that a child, a virtual node or this daemon starts to feed it.
#[derive(Debug, Default)]
pub struct Connection {
    state: Mutex<ConnectionState>,
}

impl Connection {
    /// Changes with every activation and every deactivation.
    pub fn id(&self) -> u32 {
        self.state.lock().id
    }
    /// The id of the new connection. None while one is active.
    pub fn activate(&self) -> Option<u32> {
        let mut state = self.state.lock();
        if state.active {
            return None;
        }
        state.id = state.id.wrapping_add(1);
        state.active = true;
        Some(state.id)
    }
    pub(crate) fn is_active(&self) -> bool {
        self.state.lock().active
    }
    /// False when the connection of `id` is over already.
    pub fn deactivate(&self, id: u32) -> bool {
        let mut state = self.state.lock();
        if !state.active || state.id != id {
            return false;
        }
        state.id = state.id.wrapping_add(1);
        state.active = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_connection_has_an_id_of_its_own() {
        let connection = Connection::default();
        let id = connection.activate().unwrap();
        assert!(connection.activate().is_none());
        assert!(!connection.deactivate(id.wrapping_sub(1)));
        assert!(connection.deactivate(id));
        assert!(!connection.deactivate(id));
        assert!(connection.activate().is_some());
        assert_ne!(connection.id(), id);
    }
}
