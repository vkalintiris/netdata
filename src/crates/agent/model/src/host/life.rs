// SPDX-License-Identifier: GPL-3.0-or-later
//! Who collects a host, and how it comes back from the archive.
//!
//! All changes here are made under the lock of [`Host::presence`], but nothing that may wait: work of an old connection,
//! hooks and charts. A change that needs them marks the host with a [`Step`], works without the lock, and settles the
//! change under it. Meanwhile others are told that the host is busy. A removal is excluded by the pin that whoever brings a
//! host to life needs.

use std::{
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};

use nd_base::Seconds;
use parking_lot::MutexGuard;

use crate::{
    ChartFlags, Host, HostError, HostFlags, HostInfo, HostPin, HostSpec, Hosts,
    lifetime::Definition,
};

/// How long a child that connects waits for charts that somebody has locked, all together.
const WAIT_FOR_CHARTS: Duration = Duration::from_millis(100);

/// What [`Host::presence`] guards, besides the flags of the host and its connection.
#[derive(Default)]
pub(crate) struct Presence {
    /// A child connects or leaves, a virtual node is released, or the host comes back from the archive.
    changing: bool,
    /// A plugin waits until the child of the host is gone. Nobody else can take the host.
    claiming: bool,
    /// How often the host was described, and which of the descriptions it has.
    defined: u64,
    described: u64,
}

/// Holds one of the marks of [`Presence`].
#[must_use]
pub(crate) struct Step<'a> {
    host: &'a Host,
    mark: fn(&mut Presence) -> &mut bool,
    settled: bool,
}

impl<'a> Step<'a> {
    fn begin(
        host: &'a Host,
        presence: &mut Presence,
        mark: fn(&mut Presence) -> &mut bool,
    ) -> Self {
        *mark(presence) = true;
        Self {
            host,
            mark,
            settled: false,
        }
    }
    /// Takes the mark away. The caller makes its change before it gives the lock back.
    fn settle(mut self) -> MutexGuard<'a, Presence> {
        self.settled = true;
        let mut presence = self.host.presence.lock();
        *(self.mark)(&mut presence) = false;
        presence
    }
}

/// When the change was given up, or a hook panicked.
impl Drop for Step<'_> {
    fn drop(&mut self) {
        if !self.settled {
            *(self.mark)(&mut self.host.presence.lock()) = false;
        }
    }
}

/// Who describes a known host.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum By {
    /// It may connect.
    Child,
    /// It claims the host next, and only then the description counts: until then a child may have the host.
    Plugin,
}

impl HostPin {
    /// A child begins to feed the host. The id is that of [`Host::connection`]: work for this child acquires the connection
    /// with it, and [`Host::detach`] needs it. Only one child at a time, and never for a virtual node.
    ///
    /// The charts of the host become obsolete, because the child may not have them any more: those that it defines come
    /// back. It does not wait for work of the child before: then the host is busy.
    pub fn attach(&self, now: Seconds) -> Result<u32, HostError> {
        let step = {
            let mut presence = self.presence.lock();
            self.check_free(&presence)?;
            if self.flags().contains(HostFlags::ARCHIVED) {
                return Err(HostError::Archived);
            }
            Step::begin(self, &mut presence, |presence| &mut presence.changing)
        };
        let until = Instant::now() + WAIT_FOR_CHARTS;
        for chart in self.charts() {
            chart.end_receiver_replication(ChartFlags::empty());
            if !chart.try_set_obsolete(now, until) {
                return Err(HostError::Busy);
            }
        }
        let (id, is_described) = {
            let mut presence = step.settle();
            if presence.claiming {
                return Err(HostError::Local);
            }
            let id = self.connection.activate().ok_or(HostError::Online)?;
            self.connections.fetch_add(1, Relaxed);
            self.shortest_interval.store(u32::MAX, Relaxed);
            self.came_online(HostFlags::COLLECTOR_ONLINE, now);
            (id, self.apply_definition(&mut presence))
        };
        if is_described {
            self.described(HostFlags::METADATA_INFO);
        }
        Ok(id)
    }

    /// A plugin of this daemon begins to collect the host, or goes on. A child that feeds it is disconnected first; then the
    /// host becomes virtual. Busy while another plugin does the same, or work for the child is not over.
    pub fn claim_virtual(&self, now: Seconds) -> Result<(), HostError> {
        if self.is_localhost {
            return Err(HostError::Local);
        }
        let step = {
            let mut presence = self.presence.lock();
            let flags = self.flags();
            if presence.claiming {
                return Err(HostError::Busy);
            }
            if presence.changing && flags.intersects(HostFlags::VIRTUAL | HostFlags::ARCHIVED) {
                return Err(HostError::Busy);
            }
            if flags.contains(HostFlags::ARCHIVED) {
                return Err(HostError::Archived);
            }
            if flags.contains(HostFlags::VIRTUAL) {
                self.tell_description(presence);
                return Ok(());
            }
            if !presence.changing && self.connection.activate().is_some() {
                self.became_virtual(presence, now);
                return Ok(());
            }
            Step::begin(self, &mut presence, |presence| &mut presence.claiming)
        };
        if let Some(hosts) = self.hosts.upgrade() {
            hosts.hooks.disconnect_child(self);
        }
        let presence = step.settle();
        if presence.changing {
            return Err(HostError::Busy);
        }
        if self.connection.activate().is_none() {
            return Err(HostError::Online);
        }
        self.became_virtual(presence, now);
        Ok(())
    }

    fn became_virtual(&self, presence: MutexGuard<'_, Presence>, now: Seconds) {
        self.came_online(HostFlags::VIRTUAL | HostFlags::COLLECTOR_ONLINE, now);
        self.tell_description(presence);
    }
    fn tell_description(&self, mut presence: MutexGuard<'_, Presence>) {
        let is_described = self.apply_definition(&mut presence);
        drop(presence);
        if is_described {
            self.described(HostFlags::METADATA_INFO);
        }
    }
    /// The owner of the host says who it is, unless its description is there already. True when it changed.
    fn apply_definition(&self, presence: &mut Presence) -> bool {
        let Some(own) = &self.definition else {
            return false;
        };
        if own.number == presence.described {
            return false;
        }
        presence.described = own.number;
        self.take_description(&own.info)
    }
}

impl Host {
    /// Whether a child could have the host now.
    fn check_free(&self, presence: &Presence) -> Result<(), HostError> {
        if self.is_localhost || presence.claiming || self.is_virtual() {
            Err(HostError::Local)
        } else if presence.changing {
            Err(HostError::Busy)
        } else if self.connection.is_active() {
            Err(HostError::Online)
        } else {
            Ok(())
        }
    }

    /// Nobody can take the host while the step lives. None when somebody changes it already, or `may` says no.
    pub(crate) fn begin_change(&self, may: impl FnOnce() -> bool) -> Option<Step<'_>> {
        let mut presence = self.presence.lock();
        (!presence.changing && !presence.claiming && may())
            .then(|| Step::begin(self, &mut presence, |presence| &mut presence.changing))
    }

    fn came_online(&self, how: HostFlags, now: Seconds) {
        self.last_connected.store(now, Relaxed);
        self.last_disconnected.store(0, Relaxed);
        // The time of the connection is in the row of the host, and the next start judges by it which ephemeral hosts are
        // expired: it is stored also when the description is as before.
        let to_store = HostFlags::METADATA_INFO | HostFlags::METADATA_UPDATE;
        self.update_flags(how | to_store, HostFlags::ORPHAN);
    }

    /// The child of this connection is gone. Waits for the work that was started for it, so do not hold a
    /// [`crate::ConnectionGuard`]. Until that is done the host is online, but busy for others. False when the connection was
    /// over already.
    pub fn detach(&self, connection: u32, now: Seconds) -> bool {
        let step = {
            let mut presence = self.presence.lock();
            if self.is_localhost || self.is_virtual() || !self.connection.end(connection) {
                return false;
            }
            Step::begin(self, &mut presence, |presence| &mut presence.changing)
        };
        self.connection.wait_for_holders();
        for chart in self.charts() {
            chart.end_receiver_replication(ChartFlags::empty());
        }
        let _presence = step.settle();
        self.last_disconnected.store(now, Relaxed);
        self.update_flags(HostFlags::ORPHAN, HostFlags::COLLECTOR_ONLINE);
        true
    }

    /// The plugin does not collect the virtual node any more. The node stays as it is and is not cleaned up, because the
    /// plugin may go on with [`HostPin::claim_virtual`] at any time. Waits like [`Self::detach`]. Nothing happens when the
    /// host is not virtual, also while a plugin still claims it.
    pub fn release_virtual(&self) {
        let step = {
            let mut presence = self.presence.lock();
            if presence.changing || !self.is_virtual() {
                return;
            }
            self.connection.end(self.connection.id());
            Step::begin(self, &mut presence, |presence| &mut presence.changing)
        };
        self.connection.wait_for_holders();
        let _presence = step.settle();
        self.clear_flags(HostFlags::VIRTUAL | HostFlags::COLLECTOR_ONLINE);
    }

    /// Brings a known host up to date, with a pin held, unless somebody else has it. Returns what the pin needs to know.
    pub(crate) fn redefine(
        self: &Arc<Self>,
        hosts: &Hosts,
        spec: &HostSpec<'_>,
        by: By,
        now: Seconds,
    ) -> Result<Definition, HostError> {
        if self.is_localhost {
            return Err(HostError::Local);
        }
        let info = spec.info();
        let number;
        let is_changed;
        let step = {
            let mut presence = self.presence.lock();
            let is_archived = self.flags().contains(HostFlags::ARCHIVED);
            if by == By::Child {
                self.check_free(&presence)?;
            } else if is_archived && presence.changing {
                return Err(HostError::Busy);
            }
            presence.defined += 1;
            number = presence.defined;
            is_changed = if by == By::Child || is_archived {
                presence.described = number;
                self.take_description(&info)
            } else {
                false
            };
            is_archived.then(|| Step::begin(self, &mut presence, |presence| &mut presence.changing))
        };
        if self.mode != spec.mode || self.info().update_every != spec.update_every.max(1) {
            tracing::warn!(
                host = %self.info().hostname,
                "the host has another database mode or interval than before; it keeps the old one until it is archived"
            );
        }
        if let Some(step) = step {
            tracing::info!(host = %self.info().hostname, "the host is back from the archive");
            hosts.hooks.host_revived(self);
            let _presence = step.settle();
            let mut charts = self.charts.write();
            charts.closed = hosts.has_ended();
            drop(charts);
            self.last_disconnected.store(now, Relaxed);
            self.clear_flags(HostFlags::ARCHIVED);
        }
        if is_changed {
            self.described(HostFlags::METADATA_INFO);
        }
        Ok(Definition { number, info })
    }

    fn take_description(&self, given: &HostInfo) -> bool {
        self.replace_info(|info| {
            let mut given = given.clone();
            // Labels say this later, and the interval of the charts does not change.
            given.ephemeral = info.ephemeral;
            given.update_every = info.update_every;
            *info = given;
        })
    }

    /// Ends collection and removes all charts. The caller has the right to remove the host, so nobody attaches.
    pub(crate) fn archive(self: &Arc<Self>, hooks: &dyn crate::Hooks) {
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
    /// Archiving waits for them, so it does not begin while there are some.
    pub(crate) fn has_locked_charts(&self) -> bool {
        let charts = self.charts();
        charts.iter().any(|chart| chart.collection.is_locked())
    }
}
