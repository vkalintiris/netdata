// SPDX-License-Identifier: GPL-3.0-or-later
//! Two gates of a host. [`Pins`] decide between those who bring it to life and those who remove it. [`Connection`] tells
//! work that was started for one data collection from work for the next one.

use std::sync::{
    Arc,
    atomic::{AtomicI32, Ordering},
};

use parking_lot::{Condvar, Mutex};

use crate::Host;

/// How many hold the host; negative while it is being removed, and for ever once it was.
#[derive(Debug, Default)]
pub(crate) struct Pins(AtomicI32);

const REMOVING: i32 = i32::MIN;

/// While it lives, nobody removes the host. A receiver, a virtual node or a loader holds one from the lookup until the host
/// is live, and requests hold one while they work on the host. It is no lock and may be held across an `await`.
pub struct HostPin(Arc<Host>);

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
                Ok(_) => return Some(HostPin(self.clone())),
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
        &self.0
    }
}
impl Drop for HostPin {
    fn drop(&mut self) {
        self.0.pins.0.fetch_sub(1, Ordering::Release);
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
    holders: usize,
}

/// The data collection of a host: one for each time that a child, a virtual node or this daemon starts to feed it.
#[derive(Debug, Default)]
pub struct Connection {
    state: Mutex<ConnectionState>,
    released: Condvar,
}

/// While it lives, [`Connection::deactivate`] waits.
pub struct ConnectionGuard<'a>(&'a Connection);

impl Connection {
    /// Changes with every activation and every deactivation.
    pub fn id(&self) -> u32 {
        self.state.lock().id
    }
    /// False when it was active already. The id changes in any case.
    pub fn activate(&self) -> bool {
        let mut state = self.state.lock();
        state.id = state.id.wrapping_add(1);
        !std::mem::replace(&mut state.active, true)
    }
    /// Refuses new holders and waits for those there are.
    pub fn deactivate(&self) {
        let mut state = self.state.lock();
        state.id = state.id.wrapping_add(1);
        state.active = false;
        self.released
            .wait_while(&mut state, |state| state.holders > 0);
    }
    /// None when the connection of `id` is over. Do not call [`Self::deactivate`] while holding the guard.
    pub fn acquire(&self, id: u32) -> Option<ConnectionGuard<'_>> {
        let mut state = self.state.lock();
        if !state.active || state.id != id {
            return None;
        }
        state.holders += 1;
        Some(ConnectionGuard(self))
    }
}

impl Drop for ConnectionGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        state.holders -= 1;
        if state.holders == 0 {
            self.0.released.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_connection_ends_when_its_holders_are_done() {
        let connection = Connection::default();
        assert!(connection.acquire(connection.id()).is_none());
        assert!(connection.activate());
        assert!(!connection.activate());
        let id = connection.id();
        let guard = connection.acquire(id).unwrap();
        assert!(connection.acquire(id.wrapping_sub(1)).is_none());
        std::thread::scope(|scope| {
            let end = scope.spawn(|| connection.deactivate());
            std::thread::sleep(Duration::from_millis(50));
            assert!(!end.is_finished());
            assert!(connection.acquire(id).is_none());
            drop(guard);
        });
        assert_ne!(connection.id(), id);
    }
}
