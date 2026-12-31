// SPDX-License-Identifier: GPL-3.0-or-later
//! The service `cgroups-lookup`: what the cgroups of some paths are, for the plugin of applications.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

use netipc::{
    protocol::{
        CGROUP_LOOKUP_KNOWN as KNOWN, CGROUP_LOOKUP_UNKNOWN_PERMANENT as PERMANENT,
        CGROUP_LOOKUP_UNKNOWN_RETRY_LATER as RETRY_LATER, CgroupsLookupBuilder,
        CgroupsLookupRequestView, NipcError,
    },
    service::raw::{DispatchHandler, cgroups_lookup_dispatch},
};

use super::{
    resolve::{self, Resolver},
    store::{Store, Stores},
};
use crate::{Setup, modules::linux::cgroups::Cgroup, modules::linux::cgroups::Registry};

/// What a path turned out to be.
enum Answer<'a> {
    Known(&'a Cgroup),
    /// Ask again. `scan`: a scan may find it, so one is due.
    Later {
        scan: bool,
    },
    /// No scan will ever find it.
    Never,
}

fn answer<'a>(
    path: &[u8],
    store: &'a Store,
    registry: &Registry,
    resolver: &mut Resolver,
    setup: &Setup,
) -> Answer<'a> {
    let relative = resolve::is_namespace_relative(path);
    if store.snapshot.generation == 0 {
        return Answer::Later { scan: !relative };
    }
    let mut found = store.find(path);
    if found.is_none() && relative {
        found = resolver.resolve(store, &setup.host_prefix, path);
    }
    match found {
        Some(cgroup) if cgroup.is_known() => Answer::Known(cgroup),
        // discovery is at it already
        Some(_) => Answer::Later { scan: false },
        None if relative => Answer::Later { scan: false },
        None if std::str::from_utf8(path).is_ok_and(|path| registry.can_be_found(path)) => {
            Answer::Later { scan: true }
        }
        None => Answer::Never,
    }
}

fn add(
    builder: &mut CgroupsLookupBuilder<'_>,
    path: &[u8],
    answer: &Answer<'_>,
) -> Result<(), NipcError> {
    let status = match answer {
        Answer::Known(cgroup) => {
            let labels: Vec<(&[u8], &[u8])> = cgroup
                .labels
                .iter()
                .map(|label| (label.name.as_bytes(), label.value.as_bytes()))
                .collect();
            let orchestrator = cgroup.orchestrator as u16;
            return builder.add(KNOWN, orchestrator, path, cgroup.name.as_bytes(), &labels);
        }
        Answer::Later { .. } => RETRY_LATER,
        Answer::Never => PERMANENT,
    };
    builder.add(status, 0, path, b"", &[])
}

/// False when the request cannot be answered: the builder knows why.
fn fill(
    request: &CgroupsLookupRequestView<'_>,
    builder: &mut CgroupsLookupBuilder<'_>,
    setup: &Setup,
    stores: &Stores,
    resolver: &Mutex<Resolver>,
) -> bool {
    let registry = &setup.shared.cgroups;
    let store = stores.last(registry);
    builder.set_generation(store.snapshot.generation);
    let mut scan = false;
    for index in 0..request.item_count {
        let Ok(path) = request.item(index) else {
            return false;
        };
        let path = path.as_bytes();
        let found = {
            let mut resolver = resolver.lock().unwrap_or_else(PoisonError::into_inner);
            answer(path, &store, registry, &mut resolver, setup)
        };
        scan |= matches!(found, Answer::Later { scan: true });
        if add(builder, path, &found).is_err() {
            return false;
        }
    }
    // coalesced by the registry when one is pending
    if scan && builder.error().is_none() {
        let sent = registry.request_scan();
        registry.lookups.asked_for_scan(sent);
    }
    true
}

pub(super) fn handler(setup: Arc<Setup>, stores: Arc<Stores>) -> DispatchHandler {
    let resolver = Mutex::new(Resolver::default());
    let counted = setup.clone();
    let dispatch = cgroups_lookup_dispatch(Arc::new(move |request, builder| {
        fill(request, builder, &setup, &stores, &resolver)
    }));
    Arc::new(move |request, response| {
        let start = Instant::now();
        let answered = dispatch(request, response);
        let lookups = &counted.shared.cgroups.lookups;
        lookups.answered(answered.is_ok(), start.elapsed());
        answered
    })
}
