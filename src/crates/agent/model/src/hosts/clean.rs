// SPDX-License-Identifier: GPL-3.0-or-later
//! The periodic cleanup, and the end of hosts.

use std::sync::Arc;

use nd_base::Seconds;

use crate::{Host, HostError, HostFlags, HostRemoval, Hosts};

/// What one cleanup did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CleanupReport {
    pub charts: usize,
    pub dimensions: usize,
    pub hosts_archived: usize,
    pub hosts_deleted: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    Stay,
    Archive,
    Delete,
}

impl Hosts {
    /// Removes what has been obsolete, disconnected or empty for as long as [`crate::Settings`] say. The daemon calls it
    /// every 10 seconds or so, from one thread. It does not wait for locked charts, but [`crate::Hooks::host_archiving`] may
    /// wait.
    pub fn clean_up(&self, now: Seconds) -> CleanupReport {
        let mut report = CleanupReport::default();
        for host in self.all() {
            self.clean_charts(&host, now, &mut report);
            self.retire_charts_of_disconnected(&host, now);
            self.retire_host(&host, now, &mut report);
        }
        report
    }

    fn clean_charts(&self, host: &Arc<Host>, now: Seconds, report: &mut CleanupReport) {
        let pending = HostFlags::PENDING_OBSOLETE_CHARTS | HostFlags::PENDING_OBSOLETE_DIMENSIONS;
        // Cleared before looking: whoever makes something obsolete meanwhile sets them again.
        if !host.clear_flags(pending).intersects(pending) {
            return;
        }
        let after = self.settings.cleanup_obsolete_charts_after;
        let mut left = HostFlags::empty();
        for chart in host.charts() {
            let done = chart.clean_up(host, now, after, &*self.hooks);
            report.charts += usize::from(done.chart);
            report.dimensions += done.dimensions;
            left.set(
                HostFlags::PENDING_OBSOLETE_CHARTS,
                left.contains(HostFlags::PENDING_OBSOLETE_CHARTS) || done.charts_left,
            );
            left.set(
                HostFlags::PENDING_OBSOLETE_DIMENSIONS,
                left.contains(HostFlags::PENDING_OBSOLETE_DIMENSIONS) || done.dimensions_left,
            );
        }
        host.set_flags(left);
    }

    /// Nobody collects them, so they get old like charts that a collector gave up.
    fn retire_charts_of_disconnected(&self, host: &Arc<Host>, now: Seconds) {
        let after = self.settings.cleanup_obsolete_charts_after;
        if !is_disconnected_for(host, after, now) {
            return;
        }
        // A child that connects meanwhile is told to try again.
        let Some(right) = host.try_begin_removal() else {
            return;
        };
        if is_disconnected_for(&right, after, now) {
            for chart in right.charts() {
                chart.set_obsolete(now);
            }
        }
    }

    fn fate(&self, host: &Host, now: Seconds) -> Fate {
        let flags = host.flags();
        if !flags.contains(HostFlags::ORPHAN)
            || flags.contains(HostFlags::PENDING_CONTEXT_LOAD)
            || !is_disconnected_for(host, self.settings.cleanup_orphan_hosts_after, now)
        {
            return Fate::Stay;
        }
        let data = self.hooks.host_data(host);
        if data.receiving.now > 0 || data.sending.now > 0 {
            return Fate::Stay;
        }
        let keep_ephemeral = self.settings.cleanup_ephemeral_hosts_after;
        let is_expired = keep_ephemeral != 0
            && host.info().ephemeral
            && is_disconnected_for(host, keep_ephemeral, now);
        let is_archived = flags.contains(HostFlags::ARCHIVED);
        if is_expired || (is_archived && data.retention.is_none()) {
            Fate::Delete
        } else if is_archived {
            Fate::Stay
        } else {
            Fate::Archive
        }
    }

    fn retire_host(&self, host: &Arc<Host>, now: Seconds, report: &mut CleanupReport) {
        if self.fate(host, now) == Fate::Stay {
            return;
        }
        let Some(right) = host.try_begin_removal() else {
            return;
        };
        // It may have come to life since.
        match self.fate(&right, now) {
            Fate::Stay => {}
            Fate::Archive => {
                right.archive(&*self.hooks);
                tracing::info!(host = %right.info().hostname, "the host is archived");
                report.hosts_archived += 1;
            }
            Fate::Delete => {
                self.forget(right, false);
                report.hosts_deleted += 1;
            }
        }
    }

    /// Deletes a host that is not online, whatever its age, because a user asked for it.
    pub fn remove_host(&self, host: &Arc<Host>) -> Result<(), HostError> {
        if host.is_localhost {
            return Err(HostError::Local);
        }
        if host.is_online() {
            return Err(HostError::Online);
        }
        let right = host.try_begin_removal().ok_or(HostError::Busy)?;
        if right.is_online() {
            return Err(HostError::Online);
        }
        self.forget(right, false);
        Ok(())
    }

    /// The end of a host.
    pub(super) fn forget(&self, host: HostRemoval, replaced: bool) {
        if !host.flags().contains(HostFlags::ARCHIVED) {
            host.archive(&*self.hooks);
        }
        tracing::info!(host = %host.info().hostname, replaced, "the host is removed");
        self.hooks.host_removed(&host, replaced);
        self.index.write().shift_remove(&host.machine_guid);
        host.finish();
    }
}

/// Virtual nodes that nobody collects do not count: their plugin may go on.
fn is_disconnected_for(host: &Host, after: Seconds, now: Seconds) -> bool {
    let since = host.last_disconnected();
    !host.is_online() && since != 0 && since.saturating_add(after) < now
}
