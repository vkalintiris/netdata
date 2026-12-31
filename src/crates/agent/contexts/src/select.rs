// SPDX-License-Identifier: GPL-3.0-or-later
//! What a query asks for ([`Selection`]), and the hosts, contexts, instances and metrics of the catalogue that match it.

use std::sync::Arc;

use nd_base::Seconds;
use nd_model::Labels;
use nd_text::pattern::{
    PatternMatch::{self, Negative, NotMatched, Positive},
    PrefixMode, Separators, SimplePattern, WEB_SEPARATORS,
};

use crate::{
    Catalogue, Context, Host, Instance, LiveChart, Metric, OpenHost, Span, Stored, Window,
};

/// A condition for an instance.
pub type InstanceTest<L> = dyn Fn(&Instance<L>) -> bool;

/// What a query wants. An absent pattern matches everything.
///
/// What is out of scope does not exist for the query. What is in scope but not selected is left out of the result, yet it is
/// reported: such metrics come with [`Chosen::Excluded`].
pub struct Selection<'a, L: LiveChart> {
    /// Match the hostname, the machine GUID or the node id. Without a scope, `nodes` is the scope too.
    pub scope_nodes: Option<SimplePattern>,
    pub nodes: Option<SimplePattern>,
    /// Without a scope, `contexts` is the scope too.
    pub scope_contexts: Option<SimplePattern>,
    pub contexts: Option<SimplePattern>,
    /// Match the id or the name, alone or followed by `@` and the machine GUID, the hostname or the node id.
    pub scope_instances: Option<SimplePattern>,
    pub instances: Option<SimplePattern>,
    pub scope_labels: Option<LabelFilter>,
    pub labels: Option<LabelFilter>,
    /// Only charts that have a label whose name matches.
    pub label_keys: Option<SimplePattern>,
    pub scope_dimensions: Option<SimplePattern>,
    pub dimensions: Option<SimplePattern>,
    /// Which texts of instances and dimensions the patterns are matched against. Neither means both.
    pub match_ids: bool,
    pub match_names: bool,
    pub window: Window,
    /// The result needs the dimensions that were not selected too, as percentages of a total do.
    pub all_dimensions: bool,
    /// Look at one host only.
    pub host: Option<Arc<Host<L>>>,
    /// Another condition for instances, such as the state of their alerts.
    pub instance: Option<&'a InstanceTest<L>>,
    /// Asked now and then: true ends the search.
    pub stop: Option<&'a dyn Fn() -> bool>,
}

impl<L: LiveChart> Selection<'_, L> {
    pub fn new(window: Window) -> Self {
        Self {
            scope_nodes: None,
            nodes: None,
            scope_contexts: None,
            contexts: None,
            scope_instances: None,
            instances: None,
            scope_labels: None,
            labels: None,
            label_keys: None,
            scope_dimensions: None,
            dimensions: None,
            match_ids: true,
            match_names: true,
            window,
            all_dimensions: false,
            host: None,
            instance: None,
            stop: None,
        }
    }
}

/// Conditions on labels, as in `labels=` of a query: words `name:value`, with wildcards and `!`. Words for the same name are
/// alternatives of which the first that matches decides; those for different names must all hold. A word without a value is
/// ignored: [`Selection::label_keys`] is for names.
#[derive(Clone, Debug)]
pub struct LabelFilter(Vec<LabelCondition>);

#[derive(Clone, Debug)]
struct LabelCondition {
    words: SimplePattern,
    /// All its words are negative, so it holds unless one matches.
    excludes: bool,
}

impl LabelFilter {
    /// None when there is no condition.
    pub fn parse(text: &str) -> Option<Self> {
        let mut by_name: Vec<(&str, String, bool)> = Vec::new();
        for word in words(text) {
            let (negative, positive_word) = match word.strip_prefix('!') {
                Some(rest) => (true, rest),
                None => (false, word),
            };
            let name = positive_word.split(':').next().unwrap_or(positive_word);
            // C drops such a word: a name alone is no condition.
            if !positive_word.contains(':') {
                continue;
            }
            match by_name.iter_mut().find(|(known, ..)| *known == name) {
                Some((_, list, excludes)) => {
                    list.push('|');
                    list.push_str(word);
                    *excludes &= negative;
                }
                None => by_name.push((name, word.to_owned(), negative)),
            }
        }
        let conditions = by_name
            .into_iter()
            .map(|(_, list, excludes)| LabelCondition {
                words: SimplePattern::new(
                    &list,
                    Separators::Set(WEB_SEPARATORS),
                    PrefixMode::Exact,
                    true,
                ),
                excludes,
            });
        let conditions: Vec<_> = conditions.collect();
        (!conditions.is_empty()).then_some(Self(conditions))
    }

    pub fn matches(&self, labels: &Labels) -> bool {
        self.0.iter().all(
            |condition| match labels.match_pairs(&condition.words, ':') {
                Positive => true,
                Negative => false,
                NotMatched => condition.excludes,
            },
        )
    }
}

/// The words of a list, with the backslashes that keep a separator inside a word.
fn words(text: &str) -> impl Iterator<Item = &str> {
    let mut escaped = false;
    text.split(move |c| {
        let is_end = !escaped && WEB_SEPARATORS.contains(c);
        escaped = !escaped && c == '\\';
        is_end
    })
    .filter(|word| !word.is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chosen {
    Selected,
    /// Not to be shown, but needed for the result.
    Hidden,
    /// Only to be reported.
    Excluded,
}

/// What a query found. It keeps the instances of its hosts in memory.
pub struct Selected<L: LiveChart> {
    pub nodes: Vec<SelectedNode<L>>,
    /// Hosts in scope that were left out, because nobody has looked yet at what they have. Only soon after the start.
    pub pending: usize,
    /// The search was ended by [`Selection::stop`].
    pub stopped: bool,
}

pub struct SelectedNode<L: LiveChart> {
    pub host: OpenHost<L>,
    /// Never empty.
    pub contexts: Vec<SelectedContext<L>>,
}

pub struct SelectedContext<L: LiveChart> {
    pub context: Arc<Context<L>>,
    /// Never empty.
    pub instances: Vec<SelectedInstance<L>>,
}

pub struct SelectedInstance<L: LiveChart> {
    pub instance: Arc<Instance<L>>,
    /// Not only in scope. Its metrics do not say it, when a pattern leaves all of them out.
    pub is_selected: bool,
    /// Never empty.
    pub metrics: Vec<SelectedMetric<L>>,
}

pub struct SelectedMetric<L: LiveChart> {
    pub metric: Arc<Metric<L>>,
    /// Where it was among all metrics of the instance. They are not searched again: a metric may be replaced any time.
    pub position: usize,
    pub span: Span,
    pub role: Chosen,
}

/// The first text that a word matches decides. Texts after it are not made.
fn check<'t>(pattern: &SimplePattern, texts: impl IntoIterator<Item = &'t str>) -> PatternMatch {
    texts
        .into_iter()
        .map(|text| pattern.check(text))
        .find(|decided| *decided != NotMatched)
        .unwrap_or(NotMatched)
}

fn wants(
    pattern: Option<&SimplePattern>,
    check: impl FnOnce(&SimplePattern) -> PatternMatch,
) -> bool {
    pattern.is_none_or(|pattern| check(pattern) == Positive)
}

/// Whether its chart may have no samples from then on.
fn is_silent_since<L: LiveChart>(instance: &Instance<L>, time: Seconds) -> bool {
    let last = instance.chart().and_then(|chart| chart.last_update());
    let slack = 2 * Seconds::from(instance.info().update_every);
    last.is_none_or(|last| last + slack < time)
}

struct Search<'s, 'a, L: LiveChart> {
    wanted: &'s Selection<'a, L>,
    ids: bool,
    names: bool,
    now: Seconds,
    stopped: bool,
}

impl<L: LiveChart> Catalogue<L> {
    /// Finds the metrics that a query is about. It may read the database, for archived hosts and for the labels of archived
    /// charts, so call it only where waiting is allowed.
    pub fn select(&self, wanted: &Selection<'_, L>) -> Selected<L> {
        let any = !wanted.match_ids && !wanted.match_names;
        let mut search = Search {
            wanted,
            ids: wanted.match_ids || any,
            names: wanted.match_names || any,
            now: self.now(),
            stopped: false,
        };
        let mut found = Selected {
            nodes: Vec::new(),
            pending: 0,
            stopped: false,
        };
        let hosts = match &wanted.host {
            Some(host) => vec![host.clone()],
            None => self.hosts().collect(),
        };
        for host in hosts {
            let matches = |pattern: &SimplePattern| match_host(pattern, &host);
            let scope = wanted.scope_nodes.as_ref().or(wanted.nodes.as_ref());
            if !wants(scope, matches) {
                continue;
            }
            if !host.is_surveyed() {
                found.pending += 1;
                continue;
            }
            let is_selected = wants(wanted.nodes.as_ref(), matches);
            if let Some(node) = search.node(&host, is_selected) {
                found.nodes.push(node);
            }
            if search.stopped {
                found.stopped = true;
                break;
            }
        }
        found
    }
}

fn match_host<L: LiveChart>(pattern: &SimplePattern, host: &Host<L>) -> PatternMatch {
    let identity = host.identity();
    let by_name = check(pattern, [&*identity.hostname, &*host.guid.to_string()]);
    match (by_name, identity.node_id) {
        (NotMatched, Some(node_id)) => pattern.check(node_id.to_string()),
        (decided, _) => decided,
    }
}

impl<L: LiveChart> Search<'_, '_, L> {
    fn stops(&mut self) -> bool {
        self.stopped = self.stopped || self.wanted.stop.is_some_and(|stop| stop());
        self.stopped
    }

    fn node(&mut self, host: &Arc<Host<L>>, is_selected: bool) -> Option<SelectedNode<L>> {
        let wanted = self.wanted;
        let scope = wanted.scope_contexts.as_ref().or(wanted.contexts.as_ref());
        // Decided from what is always in memory, so that hosts without an answer are not loaded.
        let contexts: Vec<_> = host
            .contexts()
            .filter(|context| {
                // the name first: it is a look at a string, the summary is shared with its writers
                wants(scope, |p| p.check(&*context.id)) && {
                    let summary = context.summary();
                    summary.span.is_some_and(|span| {
                        span.overlaps(wanted.window, self.now, summary.update_every)
                    })
                }
            })
            .collect();
        if contexts.is_empty() {
            return None;
        }
        let open = host.open();
        let mut found = Vec::new();
        for context in contexts {
            let is_selected =
                is_selected && wants(wanted.contexts.as_ref(), |p| p.check(&*context.id));
            let mut instances = Vec::new();
            for instance in open.instances(&context) {
                if self.stops() {
                    break;
                }
                instances.extend(self.instance(&open, instance, is_selected));
            }
            if !instances.is_empty() {
                found.push(SelectedContext { context, instances });
            }
            if self.stopped {
                break;
            }
        }
        (!found.is_empty()).then_some(SelectedNode {
            host: open,
            contexts: found,
        })
    }

    fn match_instance(
        &self,
        pattern: &SimplePattern,
        host: &Host<L>,
        instance: &Instance<L>,
    ) -> PatternMatch {
        let info = instance.info();
        let names = [(self.ids, &*instance.id), (self.names, &*info.name)];
        let alone = names
            .iter()
            .filter(|(wanted, _)| *wanted)
            .map(|(_, name)| *name);
        let decided = check(pattern, alone);
        if decided != NotMatched {
            return decided;
        }
        let identity = host.identity();
        let node_id = identity.node_id.filter(|_| self.ids);
        let at_host = [
            self.ids.then(|| format!("{}@{}", instance.id, host.guid)),
            self.names
                .then(|| format!("{}@{}", info.name, identity.hostname)),
            node_id.map(|node_id| format!("{}@{node_id}", instance.id)),
        ];
        check(pattern, at_host.iter().flatten().map(String::as_str))
    }

    fn instance(
        &self,
        host: &Host<L>,
        found: Arc<Instance<L>>,
        is_selected: bool,
    ) -> Option<SelectedInstance<L>> {
        let (wanted, instance) = (self.wanted, &*found);
        let update_every = instance.info().update_every;
        if !instance
            .span()?
            .overlaps(wanted.window, self.now, update_every)
            || !wants(wanted.scope_instances.as_ref(), |p| {
                self.match_instance(p, host, instance)
            })
        {
            return None;
        }
        // Labels can be in the database, so they come last.
        if let Some(scope) = &wanted.scope_labels
            && !instance.labels().is_ok_and(|labels| scope.matches(&labels))
        {
            return None;
        }
        let is_selected = is_selected
            && wants(wanted.instances.as_ref(), |p| {
                self.match_instance(p, host, instance)
            })
            && wanted.instance.is_none_or(|holds| holds(instance))
            && (wanted.labels.is_none() && wanted.label_keys.is_none()
                || instance.labels().is_ok_and(|labels| {
                    wanted.labels.as_ref().is_none_or(|f| f.matches(&labels))
                        && wants(wanted.label_keys.as_ref(), |p| labels.match_names(p))
                }));
        // Asked once, and only when it matters.
        let mut is_silent = None;
        let mut metrics = Vec::new();
        for (position, metric) in instance.metrics().enumerate() {
            let Some(mut span) = metric.span() else {
                continue;
            };
            if !span.overlaps(wanted.window, self.now, update_every)
                || !wants(wanted.scope_dimensions.as_ref(), |p| {
                    self.match_metric(p, &metric)
                })
            {
                continue;
            }
            // A pattern that names a hidden dimension shows it.
            let is_shown = match &wanted.dimensions {
                Some(pattern) => self.match_metric(pattern, &metric) == Positive,
                None => !metric.is_hidden(),
            };
            let role = match (is_selected, is_shown) {
                (true, true) => Chosen::Selected,
                (true, false) if wanted.all_dimensions => Chosen::Hidden,
                _ => Chosen::Excluded,
            };
            // A chart that does not get samples any more counts as collected until it is obsolete. A query of the time after
            // its last sample must not find it, so there the engines decide (`query_metric_add()`). They are asked only for
            // charts without new samples: a query of many metrics stays fast, and never gets in the way of their collector.
            let known = Span {
                collected: false,
                ..span
            };
            if role != Chosen::Excluded
                && span.collected
                && !known.overlaps(wanted.window, self.now, update_every)
                && *is_silent.get_or_insert_with(|| is_silent_since(instance, wanted.window.after))
            {
                let stored = host.backend().stored(&host.guid, &metric.uuid);
                let Some(Stored { retention, .. }) = stored else {
                    continue;
                };
                let stored = Span {
                    first: retention.first,
                    last: retention.last,
                    collected: false,
                };
                if !stored.overlaps(wanted.window, self.now, update_every) {
                    continue;
                }
                span = Span {
                    collected: true,
                    ..stored
                };
            }
            metrics.push(SelectedMetric {
                metric,
                position,
                span,
                role,
            });
        }
        (!metrics.is_empty()).then_some(SelectedInstance {
            instance: found,
            is_selected,
            metrics,
        })
    }

    fn match_metric(&self, pattern: &SimplePattern, metric: &Metric<L>) -> PatternMatch {
        let names = [(self.ids, &*metric.id), (self.names, &*metric.name)];
        check(
            pattern,
            names
                .iter()
                .filter(|(wanted, _)| *wanted)
                .map(|(_, name)| *name),
        )
    }
}

#[cfg(test)]
mod tests {
    use nd_model::LabelSource;

    use super::*;

    #[test]
    fn conditions_on_labels() {
        let mut labels = Labels::default();
        labels.set("device", "sda", LabelSource::AUTO);
        labels.set("kind", "disk one", LabelSource::AUTO);
        for (filter, matches) in [
            ("device:sda", true),
            ("device:sdb", false),
            ("device:sdb|device:sda", true),
            ("device:sda,kind:tape", false),
            ("device:sd*|kind:disk*", true),
            ("device,kind:tape", false),
            ("missing|device:sda", true),
            ("!device:sdb", true),
            ("!device:sda", false),
            ("!device:sda|*", false),
            ("!device:sdb|*", true),
            ("!device:sda|device:*", false),
            ("!device:sdb|device:*", true),
        ] {
            let parsed = LabelFilter::parse(filter).unwrap();
            assert_eq!(parsed.matches(&labels), matches, "{filter}");
        }
        for nothing in ["", "*", ",|", "device", "missing", "!device", "dev*,kind"] {
            assert!(LabelFilter::parse(nothing).is_none(), "{nothing}");
        }
    }
}
