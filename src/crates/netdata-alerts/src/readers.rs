// SPDX-License-Identifier: GPL-3.0-or-later
//! The alerts as the last run left them, for the threads that show them. A run can take long, and nobody waits for it here.
use crate::{
    entry, interface as c, prometheus,
    published::{One, Published},
};
use netdata_alert_rules::settings::Level;
use std::{
    collections::HashMap,
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
};
use twox_hash::XxHash64;

#[derive(Default)]
struct Shelf {
    all: Published,
    /// What the dashboard shows of each node.
    nodes: HashMap<String, Node>,
}

#[derive(Default)]
struct Node {
    alerts: Vec<Arc<One>>,
    counts: c::Counts,
}

/// Held only to take or to change the pointer.
static SHELF: Mutex<Option<Arc<Shelf>>> = Mutex::new(None);

fn exchange(new: Option<Arc<Shelf>>) {
    let old = {
        let mut shelf = SHELF.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::replace(&mut *shelf, new)
    };
    drop(old);
}

fn shelf() -> Option<Arc<Shelf>> {
    let shelf = SHELF.lock().unwrap_or_else(PoisonError::into_inner);
    shelf.clone()
}

/// There are no alerts any more.
pub(crate) fn clear() {
    exchange(None);
}

pub(crate) fn publish(all: Published) {
    let mut nodes: HashMap<String, Node> = HashMap::new();
    for one in all.alerts().filter(|one| one.is_on_dashboard()) {
        let node = nodes.entry(one.shown.place.node.clone()).or_default();
        node.alerts.push(one.clone());
    }
    for node in nodes.values_mut() {
        node.counts = count(&node.alerts);
    }
    exchange(Some(Arc::new(Shelf { all, nodes })));
}

fn count(alerts: &[Arc<One>]) -> c::Counts {
    let mut counts = c::Counts::default();
    let (mut definitions, mut transitions) = (Vec::new(), Vec::new());
    for one in alerts {
        let One { alert, shown, .. } = &**one;
        *match alert.told {
            Level::Clear => &mut counts.clear,
            Level::Warning => &mut counts.warning,
            Level::Critical => &mut counts.critical,
        } += 1;
        definitions.extend(alert.id.to_le_bytes());
        definitions.extend(shown.origin.definition.as_bytes());
        transitions.extend(shown.transition_uuid.as_bytes());
    }
    // Numbers that JavaScript can read, also as a sum over many nodes.
    let hash = |bytes: &[u8]| (XxHash64::oneshot(0, bytes) >> 32) as u32;
    counts.alerts_hash = hash(&definitions);
    counts.transitions_hash = hash(&transitions);
    counts
}

pub(crate) fn counts(node: &str) -> c::Counts {
    let shelf = shelf();
    let node = shelf.as_ref().and_then(|shelf| shelf.nodes.get(node));
    node.map_or_else(c::Counts::default, |node| node.counts)
}

/// # Safety
/// `visit` must take the context.
pub(crate) unsafe fn visit(node: &str, visit: c::AlertVisitor, context: *mut c_void) {
    let shelf = shelf();
    let node = shelf.as_ref().and_then(|shelf| shelf.nodes.get(node));
    for one in node.iter().flat_map(|node| &node.alerts) {
        // SAFETY: the texts live until the call returns; the caller promises the rest.
        unsafe { visit(context, &for_c(one)) }
    }
}

/// An answer of the API of Prometheus: the HTTP status and the JSON.
pub(crate) fn respond(
    endpoint: &prometheus::Endpoint,
    node: Option<&str>,
    query: &str,
) -> (u16, String) {
    let shelf = shelf();
    let nothing = Published::default();
    let all = shelf.as_ref().map_or(&nothing, |shelf| &shelf.all);
    prometheus::respond(all, endpoint, node, query)
}

/// The texts in it are those of `one`.
fn for_c(one: &One) -> c::Alert {
    let One { alert, shown, .. } = one;
    let texts = (&alert.labels, &alert.annotations);
    c::Alert {
        about: entry::about(&shown.place, texts, &alert.unit, one.notify.as_deref()),
        number: alert.id,
        summary_text: c::Bytes::of(&one.summary_text),
        level: entry::level(alert.told),
        value: alert.value.unwrap_or(f64::NAN),
        value_ms: alert.value_ms.or(shown.changed_ms).unwrap_or_default(),
        lacks_data: alert.no_data_since_ms.is_some(),
        transition_uuid: shown.transition_uuid.into_bytes(),
        transition_id: shown.transition.unwrap_or_default(),
        changed_ms: shown.changed_ms.unwrap_or_default(),
        changed_value: shown.value.unwrap_or(f64::NAN),
        definition: shown.origin.definition.into_bytes(),
        path: c::Bytes::of(&shown.origin.path),
        line: shown.origin.line,
    }
}
