// SPDX-License-Identifier: GPL-3.0-or-later
//! The service `cgroups-snapshot`: every cgroup, for the plugin of eBPF.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Relaxed},
};

use netipc::{
    protocol::{CgroupsBuilder, CgroupsRequest, estimate_cgroups_max_items},
    service::raw::{DispatchError, DispatchHandler},
};

use super::store::Stores;
use crate::Setup;

/// systemd services have charts of their own, always.
const SYSTEMD_ENABLED: u32 = 1;

pub(super) fn handler(setup: Arc<Setup>, stores: Arc<Stores>) -> DispatchHandler {
    // said once for as long as it lasts: a client asks every few seconds
    let cut = AtomicBool::new(false);
    Arc::new(move |request, response| {
        CgroupsRequest::decode(request).map_err(|_| DispatchError::BadEnvelope)?;
        let fit = estimate_cgroups_max_items(response.len());
        if fit == 0 {
            return Err(DispatchError::Overflow);
        }
        let store = stores.last(&setup.shared.cgroups);
        let entries = store.entries();
        // room in the directory only for those there are
        let most = fit.min(u32::try_from(entries.len()).unwrap_or(u32::MAX).max(1));
        let generation = store.snapshot.generation;
        let mut builder = CgroupsBuilder::new(response, most, SYSTEMD_ENABLED, generation);
        let added = entries.iter().take_while(|entry| {
            let added = builder.add(
                entry.hash,
                entry.options,
                entry.enabled,
                &entry.name,
                &entry.procs,
            );
            added.is_ok()
        });
        let sent = added.count();
        let missing = entries.len() - sent;
        // C sends nothing then; the client is better served with what fits
        if !cut.swap(missing > 0, Relaxed) && missing > 0 {
            tracing::error!(
                "the snapshot of {} cgroups does not fit in a response: {missing} are left out",
                entries.len()
            );
        }
        Ok(builder.finish())
    })
}
