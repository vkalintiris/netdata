// SPDX-License-Identifier: GPL-3.0-or-later
//! The rules of an Agent, ready to be attached to charts.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::sync::Arc;

use super::{ChartId, Node};
use crate::expression::Expression;
use crate::pattern::{LabelPattern, Pattern};
use crate::rule::Rule;

/// A rule that all its alerts share.
#[derive(Debug)]
pub struct Shared {
    pub(super) rule: Rule,
    pub(super) hash: [u8; 16],
    pub(super) name: Arc<[u8]>,
    /// Its place in what [`Rules::new`] got.
    pub number: usize,
    host_labels: LabelPattern,
    chart_labels: LabelPattern,
}

/// In the order in which a chart gets them: names as they were first read, and of one name the rules for one chart first.
#[derive(Debug, Default)]
pub struct Rules {
    rules: Vec<Arc<Shared>>,
    of_context: HashMap<Vec<u8>, Vec<usize>>,
    of_chart: HashMap<Vec<u8>, Vec<usize>>,
}

impl Rules {
    /// `rules` in the order of their files, each one valid, with their identities; `names` are the alerts that `netdata.conf`
    /// allows.
    pub fn new(rules: impl IntoIterator<Item = (Rule, [u8; 16])>, names: &Pattern) -> Self {
        let mut order: HashMap<Arc<[u8]>, usize> = HashMap::new();
        let mut sorted = Vec::new();
        for (number, (mut rule, hash)) in rules.into_iter().enumerate() {
            let next = order.len();
            let (name, first) = match order.get_key_value(&rule.name[..]) {
                Some((name, first)) => (name.clone(), *first),
                None => {
                    let name: Arc<[u8]> = rule.name.clone().into();
                    order.insert(name.clone(), next);
                    (name, next)
                }
            };
            if !rule.enabled || !names.accepts(&rule.name) {
                continue;
            }
            // C gives each alert the text of an expression and parses it there. `$green` and `$red` are numbers with 7 digits in
            // it by then, and a text that this has broken is no expression.
            for expression in [&mut rule.calculation, &mut rule.warning, &mut rule.critical] {
                *expression = expression
                    .take()
                    .and_then(|parsed| Expression::parse(parsed.source()).ok());
            }
            let shared = Shared {
                hash,
                name,
                number,
                host_labels: LabelPattern::new(&rule.host_labels),
                chart_labels: LabelPattern::new(&rule.chart_labels),
                rule,
            };
            sorted.push(((first, shared.rule.template), Arc::new(shared)));
        }
        sorted.sort_by_key(|(place, _)| *place);

        let mut result = Self::default();
        for (place, (_, shared)) in sorted.into_iter().enumerate() {
            let index = if shared.rule.template {
                &mut result.of_context
            } else {
                &mut result.of_chart
            };
            index.entry(shared.rule.on.clone()).or_default().push(place);
            result.rules.push(shared);
        }
        result
    }

    /// The rules that fit a chart, some of them twice; with `name` only those of that name.
    pub(super) fn matching(
        &self,
        name: Option<&[u8]>,
        id: ChartId,
        node: &impl Node,
    ) -> Vec<Arc<Shared>> {
        let chart = node.chart(id);
        let mut places: Vec<usize> = [
            self.of_context.get(&chart.context[..]),
            self.of_chart.get(&chart.id[..]),
            self.of_chart.get(&chart.name[..]),
        ]
        .into_iter()
        .flatten()
        .flatten()
        .copied()
        .collect();
        places.sort_unstable();

        let labels = OnceCell::new();
        let host_labels = OnceCell::new();
        places
            .into_iter()
            .map(|place| &self.rules[place])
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
