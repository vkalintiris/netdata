// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/readers.rs at 5e09cda807. Changed: the shelf is a value, and the texts are `String`s.
//! The alerts as the last run left them, for the threads that show them. A run can take long, and nobody waits for it here.
use crate::{
    Sums,
    definition::text_of,
    log::{or_other, status_of},
    post::words,
    published::{One, Published},
};
use netdata_alert_rules::settings::Level;
use netdata_health_engine::{answers::list, time::rfc3339};
use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};
use twox_hash::XxHash64;
use uuid::Uuid;

#[derive(Default)]
struct Show {
    all: Arc<Published>,
    /// What the dashboard shows of each node.
    nodes: HashMap<Uuid, Node>,
}

#[derive(Default)]
struct Node {
    alerts: Vec<Arc<One>>,
    sums: Sums,
}

/// What the threads that show alerts read.
#[derive(Default)]
pub(crate) struct Shelf {
    /// Held only to take or to change the pointer.
    show: Mutex<Arc<Show>>,
}

impl Shelf {
    fn exchange(&self, new: Arc<Show>) {
        let old = {
            let mut show = self.show.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::replace(&mut *show, new)
        };
        drop(old);
    }

    fn show(&self) -> Arc<Show> {
        let show = self.show.lock().unwrap_or_else(PoisonError::into_inner);
        show.clone()
    }

    /// There are no alerts any more.
    pub(crate) fn clear(&self) {
        self.exchange(Arc::default());
    }

    /// The rules and alerts of the last run.
    pub(crate) fn published(&self) -> Arc<Published> {
        self.show().all.clone()
    }

    pub(crate) fn publish(&self, all: Arc<Published>) {
        let mut nodes: HashMap<Uuid, Node> = HashMap::new();
        for one in all.alerts().filter(|one| one.is_on_dashboard()) {
            let Ok(node) = Uuid::parse_str(&one.shown.place.node) else {
                continue;
            };
            nodes.entry(node).or_default().alerts.push(one.clone());
        }
        for node in nodes.values_mut() {
            node.sums = sums_of(&node.alerts);
        }
        self.exchange(Arc::new(Show { all, nodes }));
    }

    pub(crate) fn sums(&self, node: &[u8; 16]) -> Sums {
        let show = self.show();
        let node = show.nodes.get(&Uuid::from_bytes(*node));
        node.map_or_else(Sums::default, |node| node.sums)
    }

    /// Gives the alerts of a node to `visit`, as the dashboard shows them.
    pub(crate) fn alerts(&self, node: &[u8; 16], visit: &mut dyn FnMut(&list::Alert<'_>)) {
        let show = self.show();
        let node = show.nodes.get(&Uuid::from_bytes(*node));
        for one in node.iter().flat_map(|node| &node.alerts) {
            let info = info(one);
            visit(&shown(one, &info));
        }
    }
}

fn sums_of(alerts: &[Arc<One>]) -> Sums {
    let mut sums = Sums::default();
    let (mut definitions, mut transitions) = (Vec::new(), Vec::new());
    for one in alerts {
        let One { alert, shown, .. } = &**one;
        *match alert.told {
            Level::Clear => &mut sums.clear,
            Level::Warning => &mut sums.warning,
            Level::Critical => &mut sums.critical,
        } += 1;
        definitions.extend(alert.id.to_le_bytes());
        definitions.extend(shown.origin.definition.as_bytes());
        transitions.extend(shown.transition_uuid.as_bytes());
    }
    // Numbers that JavaScript can read, also as a sum over many nodes.
    let hash = |bytes: &[u8]| (XxHash64::oneshot(0, bytes) >> 32) as u32;
    sums.alerts = hash(&definitions);
    sums.transitions = hash(&transitions);
    sums
}

fn shown<'a>(one: &'a One, info: &'a [u8]) -> list::Alert<'a> {
    let One { alert, shown, .. } = one;
    let label = |name| or_other(text_of(&alert.labels, name)).as_bytes();
    let seconds = |ms: Option<i64>| ms.unwrap_or_default() / 1000;
    let known = |value: Option<f64>| value.filter(|value| value.is_finite());
    list::Alert {
        number: alert.id.into(),
        name: text_of(&alert.labels, "alertname").as_bytes(),
        common_summary: one.summary_text.as_bytes(),
        summary: text_of(&alert.annotations, "summary").as_bytes(),
        info,
        units: alert.unit.as_bytes(),
        class: label("class"),
        component: label("component"),
        kind: label("type"),
        recipient: one.recipient.as_bytes(),
        source: one.source.as_bytes(),
        definition: shown.origin.definition.into_bytes(),
        context: shown.place.context.as_bytes(),
        chart: shown.place.chart.as_bytes(),
        chart_name: shown.place.chart_name.as_bytes(),
        family: b"",
        module: b"",
        status: status_of(alert.told) as i32,
        value: known(alert.value.filter(|_| alert.no_data_since_ms.is_none())),
        updated: seconds(alert.value_ms.or(shown.changed_ms)),
        last_id: shown.transition.unwrap_or_default() as u64,
        last_uuid: shown.transition_uuid.into_bytes(),
        changed: seconds(shown.changed_ms),
        changed_value: known(shown.value),
    }
}

/// The dashboard and Netdata Cloud have no status for missing data, so the text says it.
pub(crate) fn info(one: &One) -> Cow<'_, [u8]> {
    let One { alert, shown, .. } = one;
    let info = text_of(&alert.annotations, "description").as_bytes();
    if alert.no_data_since_ms.is_none() {
        return info.into();
    }
    let mut text = b"No data".to_vec();
    if let Some(value) = alert.value.filter(|value| !value.is_nan()) {
        let since = alert.value_ms.or(shown.changed_ms).unwrap_or_default() / 1000;
        // without the seconds
        let since = rfc3339(since)[..16].replace('T', " ");
        text.extend(format!(" since {since} UTC, last value ").as_bytes());
        text.extend(words(value, alert.unit.as_bytes()));
    }
    text.extend_from_slice(if info.is_empty() { b"." } else { b". " });
    text.extend_from_slice(info);
    text.into()
}
