// SPDX-License-Identifier: GPL-3.0-or-later
//! The service `cgroups-snapshot`: every cgroup, for the plugin of eBPF.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering::Relaxed},
};

use netipc::{
    protocol::{CgroupsBuilder, CgroupsRequest, estimate_cgroups_max_items},
    service::raw::{DispatchError, DispatchHandler},
};

use super::store::Stores;
use crate::Setup;

/// systemd services have charts of their own, always.
const SYSTEMD_ENABLED: u32 = 1;

/// Which scan was last said something about, so that a client that asks each second does not fill the log.
struct Once(AtomicU64);

impl Once {
    fn first(&self, generation: u64) -> bool {
        self.0.swap(generation, Relaxed) != generation
    }
}

pub(super) fn handler(setup: Arc<Setup>, stores: Arc<Stores>) -> DispatchHandler {
    let too_large = Once(AtomicU64::new(u64::MAX));
    Arc::new(move |request, response| {
        CgroupsRequest::decode(request).map_err(|_| DispatchError::BadEnvelope)?;
        let most = estimate_cgroups_max_items(response.len());
        if most == 0 {
            return Err(DispatchError::Overflow);
        }
        let store = stores.last(&setup.shared.cgroups);
        let generation = store.snapshot.generation;
        let mut builder = CgroupsBuilder::new(response, most, SYSTEMD_ENABLED, generation);
        for (count, entry) in store.entries().iter().enumerate() {
            let added = builder.add(
                entry.hash,
                entry.options,
                entry.enabled,
                &entry.name,
                &entry.procs,
            );
            if added.is_err() {
                if too_large.first(generation) {
                    tracing::error!(
                        "the snapshot of {} cgroups does not fit in a response, only {count} do; \
                         clients get none",
                        store.entries().len()
                    );
                }
                return Err(DispatchError::Overflow);
            }
        }
        Ok(builder.finish())
    })
}
