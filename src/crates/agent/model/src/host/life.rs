// SPDX-License-Identifier: GPL-3.0-or-later
//! Who collects a host, and how it comes back from the archive.
//!
//! [`Host::presence`] guards all changes here. A removal is excluded by the pin that each of them needs.

use std::sync::{Arc, atomic::Ordering::Relaxed};

use nd_base::Seconds;

use crate::{Hooks, Host, HostError, HostFlags, HostPin, HostSpec};

impl HostPin {
    /// A child begins to feed the host. The id is that of [`Host::connection`]: work for this child acquires the connection
    /// with it, and [`Host::detach`] needs it. Only one child at a time, and never for a virtual node.
    pub fn attach(&self, now: Seconds) -> Result<u32, HostError> {
        if self.is_localhost {
            return Err(HostError::Local);
        }
        // A child that disconnects has it until the last work for it is done.
        let _presence = self.presence.try_lock().ok_or(HostError::Busy)?;
        let flags = self.flags();
        if flags.contains(HostFlags::VIRTUAL) {
            return Err(HostError::Local);
        }
        if flags.contains(HostFlags::ARCHIVED) {
            return Err(HostError::Archived);
        }
        let id = self.connection.activate().ok_or(HostError::Online)?;
        self.connections.fetch_add(1, Relaxed);
        self.shortest_interval.store(u32::MAX, Relaxed);
        self.came_online(now);
        Ok(id)
    }

    /// A plugin of this daemon begins to collect the host, or goes on. A child that feeds it is disconnected first.
    pub fn claim_virtual(&self, now: Seconds) -> Result<(), HostError> {
        if self.is_localhost {
            return Err(HostError::Local);
        }
        {
            let _presence = self.presence.lock();
            let flags = self.flags();
            if flags.contains(HostFlags::ARCHIVED) {
                return Err(HostError::Archived);
            }
            // First of all, so that no child connects any more.
            self.set_flags(HostFlags::VIRTUAL);
            if flags.contains(HostFlags::VIRTUAL) {
                return Ok(());
            }
            if self.connection.activate().is_some() {
                self.came_online(now);
                return Ok(());
            }
        }
        if let Some(hosts) = self.hosts.upgrade() {
            hosts.hooks.disconnect_child(self);
        }
        let _presence = self.presence.lock();
        if self.connection.activate().is_none() {
            self.clear_flags(HostFlags::VIRTUAL);
            return Err(HostError::Online);
        }
        self.came_online(now);
        Ok(())
    }

    fn came_online(&self, now: Seconds) {
        self.last_connected.store(now, Relaxed);
        self.last_disconnected.store(0, Relaxed);
        self.update_flags(HostFlags::COLLECTOR_ONLINE, HostFlags::ORPHAN);
    }
}

impl Host {
    /// The child of this connection is gone. Waits for the work that was started for it, so do not hold a
    /// [`crate::ConnectionGuard`]. False when the connection was over already.
    pub fn detach(&self, connection: u32, now: Seconds) -> bool {
        let _presence = self.presence.lock();
        if self.is_localhost || !self.connection.deactivate(connection) {
            return false;
        }
        self.last_disconnected.store(now, Relaxed);
        self.update_flags(HostFlags::ORPHAN, HostFlags::COLLECTOR_ONLINE);
        true
    }

    /// The plugin does not collect the virtual node any more. The node stays as it is and is not cleaned up, because the
    /// plugin may go on with [`HostPin::claim_virtual`] at any time.
    pub fn release_virtual(&self) {
        let _presence = self.presence.lock();
        if self.is_virtual() {
            self.connection.deactivate(self.connection.id());
            self.clear_flags(HostFlags::VIRTUAL | HostFlags::COLLECTOR_ONLINE);
        }
    }

    /// Brings a known host up to date, with a pin held.
    pub(crate) fn redefine(self: &Arc<Self>, spec: &HostSpec<'_>, now: Seconds, hooks: &dyn Hooks) {
        if self.mode != spec.mode || self.info().update_every != spec.update_every.max(1) {
            tracing::warn!(
                host = %self.info().hostname,
                "the host has another database mode or interval than before; it keeps the old one until it is archived"
            );
        }
        let is_revived = {
            let _presence = self.presence.lock();
            let was_archived = self.flags().contains(HostFlags::ARCHIVED);
            if was_archived {
                self.charts.write().closed = false;
                self.last_disconnected.store(now, Relaxed);
                self.clear_flags(HostFlags::ARCHIVED);
            }
            was_archived
        };
        if is_revived {
            tracing::info!(host = %self.info().hostname, "the host is back from the archive");
            hooks.host_revived(self);
        }
        let given = spec.info();
        self.change_info(|info| {
            let mut given = given.clone();
            // Labels say this later, and the interval of the charts does not change.
            given.ephemeral = info.ephemeral;
            given.update_every = info.update_every;
            *info = given;
        });
    }

    /// Ends collection and removes all charts. The caller has the right to remove the host, so nobody attaches.
    pub(crate) fn archive(self: &Arc<Self>, hooks: &dyn Hooks) {
        self.connection.deactivate(self.connection.id());
        hooks.host_archiving(self);
        let charts = {
            let mut charts = self.charts.write();
            charts.closed = true;
            charts.by_id.values().cloned().collect::<Vec<_>>()
        };
        // From the end, so that the index moves nothing.
        for chart in charts.iter().rev() {
            chart.remove();
        }
        self.variables.clear();
        self.update_flags(
            HostFlags::ARCHIVED | HostFlags::ORPHAN,
            HostFlags::VIRTUAL
                | HostFlags::COLLECTOR_ONLINE
                | HostFlags::PENDING_OBSOLETE_CHARTS
                | HostFlags::PENDING_OBSOLETE_DIMENSIONS,
        );
    }
}
