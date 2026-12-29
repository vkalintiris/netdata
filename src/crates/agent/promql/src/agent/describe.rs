// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-promql/src/agent/describe.rs at 5e09cda807.
//! The type, the title and the unit of the metrics.
use super::store::{Description, Scope};
use super::{
    errors,
    labels::{Names, can_be_alias},
    selection::{HostWalk, KnownHosts},
};
use crate::{
    catalogue::{Catalogue, Context as _, Instance as _, Metric as _},
    stop::Stop,
};
use netdata_promql_engine::storage::StorageError;
use std::rc::Rc;

/// Visits the descriptions of one metric, or of all metrics when `wanted` is empty. What had no data when the daemon
/// last looked at it has none.
pub(super) fn describe<C: Catalogue>(
    catalogue: &C,
    scope: Scope<'_>,
    wanted: &[u8],
    stop: &Stop<'_>,
    visit: &mut dyn FnMut(Description<'_>),
) -> Result<(), StorageError> {
    // An alias has no dot.
    let only = wanted.contains(&b'.').then_some(wanted);
    let mut hosts = HostWalk::new(catalogue, scope, Rc::<KnownHosts<C>>::default());
    while let Some(host) = hosts.next(stop)? {
        for context in host.contexts(only) {
            errors::check(stop)?;
            if context.seen_without_data() {
                continue;
            }
            let names = Names::<C>::new(context);
            let is_wanted = |name: &[u8]| wanted.is_empty() || wanted == name;
            let exact = Some(names.exact()).filter(|name| is_wanted(name));
            let can_match = wanted.is_empty() || can_be_alias(wanted, names.exact());
            let alias = can_match.then(|| names.alias()).flatten();
            let alias = alias.filter(|name| is_wanted(name));
            if exact.is_none() && alias.is_none() {
                continue;
            }
            // Most charts of a context have the same description, and once is enough.
            let mut last = None;
            for instance in names.instances() {
                errors::check(stop)?;
                if instance.seen_without_data() {
                    continue;
                }
                let (counter, gauge) = kinds::<C>(&instance, stop)?;
                if !counter && !gauge {
                    continue;
                }
                let info = instance.info();
                let description = (info.title, info.units, counter, gauge);
                if last.as_ref() == Some(&description) {
                    continue;
                }
                let (title, units, ..) = last.insert(description);
                let kinds = [(counter, "counter"), (gauge, "gauge")];
                let kinds = kinds.into_iter().filter(|(has, _)| *has);
                for name in exact.into_iter().chain(alias) {
                    for (_, kind) in kinds.clone() {
                        errors::check(stop)?;
                        visit(Description {
                            name,
                            kind: kind.as_bytes(),
                            help: title.as_bytes(),
                            unit: units.as_bytes(),
                        });
                    }
                }
            }
        }
    }
    Ok(())
}

/// Whether a chart has counters, and whether it has gauges.
fn kinds<C: Catalogue>(
    instance: &C::Instance,
    stop: &Stop<'_>,
) -> Result<(bool, bool), StorageError> {
    let (mut counter, mut gauge) = (false, false);
    for metric in instance.metrics() {
        errors::check(stop)?;
        if metric.seen_without_data() {
            continue;
        }
        let Some(is_counter) = metric.is_counter() else {
            continue;
        };
        counter |= is_counter;
        gauge |= !is_counter;
        if counter && gauge {
            break;
        }
    }
    Ok((counter, gauge))
}
