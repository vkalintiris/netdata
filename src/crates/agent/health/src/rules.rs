// SPDX-License-Identifier: GPL-3.0-or-later
//! The rules that the alerts of all hosts share.

use std::collections::HashMap;
use std::sync::Arc;

use nd_model::Labels;
use nd_query::{Options, TimeGrouping};
use nd_text::pattern::{PrefixMode, SimplePattern};
use netdata_health_engine::answers::v1::Printed;
use netdata_health_engine::configuration::{Alert, Configuration, Identified};
use netdata_health_engine::engine::Rules;
use netdata_health_engine::pattern::Pattern;

use crate::Health;
use crate::health::lock;

/// What a lookup compares its names with. Queries do not know these two: who asks chooses the dimensions.
pub(crate) const MATCH_IDS: Options = Options::from_bits_retain(1 << 17);
pub(crate) const MATCH_NAMES: Options = Options::from_bits_retain(1 << 18);

/// The rules in use, with what was made of them.
#[derive(Clone, Default)]
pub(crate) struct RuleSet {
    pub(crate) rules: Rules,
    /// By the number of the rule.
    pub(crate) configs: HashMap<usize, Arc<Config>>,
    next_number: usize,
}

impl RuleSet {
    /// `allowed` are the names that `netdata.conf` allows.
    pub(crate) fn of(allowed: Pattern, configuration: &Configuration) -> Self {
        let mut set = Self {
            rules: Rules::new(allowed),
            ..Self::default()
        };
        for (_, alert) in configuration.alerts() {
            set.add_all(alert);
        }
        set
    }

    /// The same, with other rules for one name. Without an alert the name does not exist any more: if it gets rules again, it is
    /// the last.
    pub(crate) fn with(&self, name: &[u8], alert: Option<&Alert>) -> Self {
        let mut set = self.clone();
        for shared in set.rules.take(name) {
            set.configs.remove(&shared.number);
        }
        match alert {
            Some(alert) => set.add_all(alert),
            None => set.rules.forget(name),
        }
        set
    }

    /// Whether a label that differs is one that a rule in use asks for in `host labels`.
    pub(crate) fn use_changed(&self, old: &Labels, new: &Labels) -> bool {
        let differs = |a: &Labels, b: &Labels| {
            a.iter().any(|label| {
                b.get(&label.name) != Some(&label.value)
                    && self.configs.values().any(|config| {
                        asks_for(&config.rule.definition.rule.host_labels, &label.name)
                    })
            })
        };
        differs(old, new) || differs(new, old)
    }

    /// Those that are switched off only give the name a place.
    fn add_all(&mut self, alert: &Alert) {
        for rule in alert.rules() {
            let number = self.next_number;
            self.next_number += 1;
            if alert.is_on && rule.definition.rule.enabled {
                self.configs.insert(number, Arc::new(Config::new(rule)));
            }
            self.rules.add(number, rule, alert.is_on);
        }
    }
}

/// Whether the outcome of `host labels` can depend on this label. A name with a sign of patterns counts as any name.
fn asks_for(host_labels: &[u8], label: &str) -> bool {
    let mut parts = host_labels.split(|&c| c == b'=');
    // behind the last `=` there is no name
    parts.next_back();
    parts.any(|part| {
        let words = part.trim_ascii_end().rsplit(|&c| c == b' ');
        let name = words.into_iter().next().unwrap_or_default();
        name == label.as_bytes() || name.iter().any(|c| b"*!\\".contains(c))
    })
}

impl Health {
    pub(crate) fn rules(&self) -> Arc<RuleSet> {
        lock(&self.rules).clone()
    }

    /// The alerts that exist stay: they are made anew after this.
    pub(crate) fn put_in_use(&self, set: RuleSet) {
        let old = std::mem::replace(&mut *lock(&self.rules), Arc::new(set));
        // not under the lock: it may free all rules
        drop(old);
    }
}

/// A rule, and what was made of it for all its alerts.
pub(crate) struct Config {
    pub(crate) rule: Arc<Identified>,
    /// For the API.
    pub(crate) printed: Printed,
    /// `None` for all dimensions.
    pub(crate) dimensions: Option<SimplePattern>,
    pub(crate) grouping: TimeGrouping,
    pub(crate) condition: String,
    pub(crate) options: Options,
}

impl Config {
    fn new(rule: &Arc<Identified>) -> Self {
        let lookup = &rule.definition.lookup;
        let dimensions = String::from_utf8_lossy(&lookup.dimensions);
        Self {
            rule: rule.clone(),
            printed: Printed::of(&rule.definition.rule),
            dimensions: SimplePattern::from_config(&dimensions, PrefixMode::Exact, true),
            grouping: TimeGrouping::from_name(lookup.group.name()).unwrap_or(TimeGrouping::Average),
            condition: String::from_utf8_lossy(&lookup.condition_of_query()).into_owned(),
            options: Options::from_bits_retain(lookup.options.0),
        }
    }
}

#[cfg(test)]
mod groupings;

#[cfg(test)]
mod tests {
    use super::asks_for;

    #[test]
    fn names_of_labels_that_a_rule_asks_for() {
        for (text, label, expected) in [
            ("", "_os", false),
            ("_os", "_os", false),
            ("_os=linux", "_os", true),
            ("_os=linux", "linux", false),
            ("_os=linux", "_is_parent", false),
            ("_os = linux freebsd  room  = a*", "room", true),
            ("_os = linux freebsd room=a*", "freebsd", false),
            ("_hostname=!*", "_hostname", true),
            ("_hostname=!*", "_os", false),
            ("a=b=c", "b", true),
            ("ro*=a", "_os", true),
            ("ro\\om=a", "room", true),
        ] {
            assert_eq!(
                asks_for(text.as_bytes(), label),
                expected,
                "{text}: {label}"
            );
        }
    }
}
