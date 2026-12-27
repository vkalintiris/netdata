// SPDX-License-Identifier: GPL-3.0-or-later
//! The rules of an Agent, ready to be attached to charts.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::sync::Arc;

use super::{ChartId, Node};
use crate::configuration::Identified;
use crate::expression::Expression;
use crate::pattern::{LabelPattern, Pattern};
use crate::rule::Rule;

/// A rule that all its alerts share.
#[derive(Debug)]
pub struct Shared {
    pub(super) rule: Rule,
    /// As it was written.
    pub source: Arc<Identified>,
    pub(super) name: Arc<[u8]>,
    /// What the caller of [`Rules::add`] knows it by.
    pub number: usize,
    place: Place,
    host_labels: LabelPattern,
    chart_labels: LabelPattern,
}

/// The order in which a chart gets the rules: the names as they were first added, and of one name the rules for one chart first.
#[derive(Debug, Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Place {
    name: u64,
    template: bool,
    rule: usize,
}

#[derive(Debug, Clone)]
struct Named {
    place: u64,
    rules: Vec<Arc<Shared>>,
}

type Index = HashMap<Vec<u8>, Vec<Arc<Shared>>>;

#[derive(Debug, Clone, Default)]
pub struct Rules {
    /// The names that `netdata.conf` allows.
    allowed: Pattern,
    of_name: HashMap<Arc<[u8]>, Named>,
    next_place: u64,
    /// Each list is sorted by the place of its rules.
    of_context: Index,
    of_chart: Index,
}

impl Rules {
    /// No rules yet; `allowed` are the names that `netdata.conf` allows.
    pub fn new(allowed: Pattern) -> Self {
        Self {
            allowed,
            ..Self::default()
        }
    }

    /// Adds a valid rule after those of the same name. One that is off, by itself or with its alert, only gives its name a place.
    pub fn add(&mut self, number: usize, source: &Arc<Identified>, is_alert_on: bool) {
        let mut rule = source.definition.rule.clone();
        let name = match self.of_name.get_key_value(&rule.name[..]) {
            Some((name, _)) => name.clone(),
            None => rule.name.clone().into(),
        };
        let named = self.of_name.entry(name.clone()).or_insert_with(|| {
            self.next_place += 1;
            Named {
                place: self.next_place,
                rules: Vec::new(),
            }
        });
        // The check of a rule refuses one that is for nothing. Here it would be for each chart without a context.
        if !is_alert_on || !rule.enabled || rule.on.is_empty() || !self.allowed.accepts(&rule.name)
        {
            return;
        }
        // C gives each alert the text of an expression and parses it there. `$green` and `$red` are numbers with 7 digits in
        // it by then, and a text that this has broken is no expression.
        for expression in [&mut rule.calculation, &mut rule.warning, &mut rule.critical] {
            *expression = expression
                .take()
                .and_then(|parsed| Expression::parse(parsed.source()).ok());
        }
        let shared = Arc::new(Shared {
            name,
            number,
            place: Place {
                name: named.place,
                template: rule.template,
                rule: named.rules.len(),
            },
            host_labels: LabelPattern::new(&rule.host_labels),
            chart_labels: LabelPattern::new(&rule.chart_labels),
            rule,
            source: source.clone(),
        });
        named.rules.push(shared.clone());
        let index = if shared.rule.template {
            &mut self.of_context
        } else {
            &mut self.of_chart
        };
        let list = index.entry(shared.rule.on.clone()).or_default();
        list.insert(
            list.partition_point(|other| other.place < shared.place),
            shared,
        );
    }

    /// Takes out the rules of a name. The name keeps its place.
    pub fn take(&mut self, name: &[u8]) -> Vec<Arc<Shared>> {
        let Some(named) = self.of_name.get_mut(name) else {
            return Vec::new();
        };
        let taken = std::mem::take(&mut named.rules);
        for shared in &taken {
            let index = if shared.rule.template {
                &mut self.of_context
            } else {
                &mut self.of_chart
            };
            if let Some(list) = index.get_mut(&shared.rule.on) {
                list.retain(|other| !Arc::ptr_eq(other, shared));
                if list.is_empty() {
                    index.remove(&shared.rule.on);
                }
            }
        }
        taken
    }

    /// The name does not exist any more: if it is added again, it is the last. Its rules are taken out before.
    pub fn forget(&mut self, name: &[u8]) {
        self.of_name.remove(name);
    }

    /// The rules that fit a chart, some of them twice; with `name` only those of that name.
    pub fn matching(&self, name: Option<&[u8]>, id: ChartId, node: &impl Node) -> Vec<Arc<Shared>> {
        let chart = node.chart(id);
        let mut rules: Vec<&Arc<Shared>> = [
            self.of_context.get(&chart.context[..]),
            self.of_chart.get(&chart.id[..]),
            self.of_chart.get(&chart.name[..]),
        ]
        .into_iter()
        .flatten()
        .flatten()
        .collect();
        rules.sort_unstable_by_key(|shared| shared.place);

        let labels = OnceCell::new();
        let host_labels = OnceCell::new();
        rules
            .into_iter()
            .filter(|shared| name.is_none_or(|name| *shared.name == *name))
            .filter(|shared| {
                let of_chart = &shared.chart_labels;
                let of_host = &shared.host_labels;
                (of_chart.is_empty() || of_chart.accepts(labels.get_or_init(|| node.labels(id))))
                    && (of_host.is_empty()
                        || of_host.accepts(host_labels.get_or_init(|| node.host_labels())))
            })
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(name: &str, on: &str) -> Arc<Identified> {
        let rule = Rule {
            name: name.as_bytes().into(),
            on: on.as_bytes().into(),
            enabled: true,
            template: true,
            ..Rule::default()
        };
        Arc::new(rule.into())
    }

    #[test]
    fn a_name_that_was_forgotten_comes_last() {
        let mut rules = Rules::new(Pattern::default());
        for name in ["a", "b"] {
            rules.add(0, &rule(name, "x"), true);
        }
        let order = |rules: &Rules| -> Vec<Vec<u8>> {
            rules.of_context[&b"x"[..]]
                .iter()
                .map(|shared| shared.name.to_vec())
                .collect()
        };
        rules.take(b"a");
        rules.add(0, &rule("a", "x"), true);
        assert_eq!(order(&rules), [b"a", b"b"]);
        rules.take(b"a");
        rules.forget(b"a");
        rules.add(0, &rule("a", "x"), true);
        assert_eq!(order(&rules), [b"b", b"a"]);
    }

    #[test]
    fn a_rule_for_nothing_fits_nothing() {
        let mut rules = Rules::new(Pattern::default());
        rules.add(0, &rule("a", ""), true);
        assert!(rules.of_context.is_empty() && rules.of_chart.is_empty());
    }
}
