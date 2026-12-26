// SPDX-License-Identifier: GPL-3.0-or-later
//! The alerts as the last run left them, for the threads that show them. A run can take long, and nobody waits for it here.
use crate::{entry, interface as c, transition::Shown};
use netdata_alert_rules::{
    engine::{Alert, Described, Engine},
    settings::Level,
};
use std::{
    collections::HashMap,
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
};
use twox_hash::XxHash64;

/// Held only to take or to change the pointer.
static NODES: Mutex<Option<Arc<HashMap<String, Node>>>> = Mutex::new(None);

struct Node {
    alerts: Vec<One>,
    counts: c::Counts,
}

struct One {
    alert: Alert,
    shown: Shown,
    /// See `c::Alert`.
    summary_text: String,
    notify: Option<String>,
}

fn exchange(new: Option<Arc<HashMap<String, Node>>>) {
    let old = {
        let mut nodes = NODES.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::replace(&mut *nodes, new)
    };
    drop(old);
}

/// There are no alerts any more.
pub(crate) fn clear() {
    exchange(None);
}

pub(crate) fn publish(engine: &Engine, all_shown: &HashMap<u32, Shown>) {
    let mut nodes: HashMap<String, Node> = HashMap::new();
    for Described { rule, alert, .. } in engine.described_alerts() {
        // One that never ran, or an ordinary one that is not raised, is no alert yet for these readers.
        let Some(shown) = all_shown.get(&alert.id) else {
            continue;
        };
        if shown.transition.is_none() || (alert.told == Level::Clear && !rule.settings.has_levels())
        {
            continue;
        }
        let node = nodes
            .entry(shown.place.node.clone())
            .or_insert_with(|| Node {
                alerts: Vec::new(),
                counts: c::Counts::default(),
            });
        node.alerts.push(One {
            alert: alert.clone(),
            shown: shown.clone(),
            summary_text: entry::summary(&rule.annotation_texts, &rule.name).to_owned(),
            notify: engine.settings(rule, alert).notify.clone(),
        });
    }
    for node in nodes.values_mut() {
        node.counts = count(&node.alerts);
    }
    exchange((!nodes.is_empty()).then(|| Arc::new(nodes)));
}

fn count(alerts: &[One]) -> c::Counts {
    let mut counts = c::Counts::default();
    let (mut definitions, mut transitions) = (Vec::new(), Vec::new());
    for One { alert, shown, .. } in alerts {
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

fn nodes() -> Option<Arc<HashMap<String, Node>>> {
    let nodes = NODES.lock().unwrap_or_else(PoisonError::into_inner);
    nodes.clone()
}

pub(crate) fn counts(node: &str) -> c::Counts {
    let nodes = nodes();
    let node = nodes.as_ref().and_then(|nodes| nodes.get(node));
    node.map_or_else(c::Counts::default, |node| node.counts)
}

/// # Safety
/// `visit` must take the context.
pub(crate) unsafe fn visit(node: &str, visit: c::AlertVisitor, context: *mut c_void) {
    let nodes = nodes();
    let node = nodes.as_ref().and_then(|nodes| nodes.get(node));
    for one in node.iter().flat_map(|node| &node.alerts) {
        // SAFETY: the texts live until the call returns; the caller promises the rest.
        unsafe { visit(context, &for_c(one)) }
    }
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
