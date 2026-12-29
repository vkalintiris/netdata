// SPDX-License-Identifier: GPL-3.0-or-later
//! The one pass over the nodes: which are listed, what their contexts add up to, and the versions.

use std::sync::Arc;

use nd_contexts::{Context, Span};
use nd_model::{Chart, Host};
use nd_text::JsonWriter;
use nd_text::pattern::{PatternMatch, SimplePattern};

use super::contexts::Merged;
use super::request::Asked;
use super::{AgentView, What, search};
use crate::ApiError;
use crate::call::Control;

/// Contexts between two looks at the clock and at the client.
const CHECK_EVERY: usize = 64;

#[derive(Default)]
pub(super) struct Found {
    /// The listed nodes. Their position is `ni`.
    pub nodes: Vec<Arc<Host>>,
    pub contexts: Merged,
    pub versions: Versions,
    pub searches: search::Counters,
}

/// Numbers that change when something changes, so that a dashboard knows when to ask again.
#[derive(Default)]
pub(super) struct Versions {
    pub nodes_hard: u64,
    pub contexts_hard: u64,
    pub contexts_soft: u64,
    pub alerts_hard: u64,
    pub alerts_soft: u64,
}

impl Versions {
    pub fn write(&self, json: &mut JsonWriter) {
        json.member_add_object("versions");
        json.member_add_uint64("routing_hard_hash", 1);
        json.member_add_uint64("nodes_hard_hash", self.nodes_hard);
        json.member_add_uint64("contexts_hard_hash", self.contexts_hard);
        json.member_add_uint64("contexts_soft_hash", self.contexts_soft);
        json.member_add_uint64("alerts_hard_hash", self.alerts_hard);
        json.member_add_uint64("alerts_soft_hash", self.alerts_soft);
        json.object_close();
    }
}

/// The first word of the pattern that says something about the name, the GUID or the node id of a node decides.
pub(crate) fn matches_host(pattern: &SimplePattern, host: &Host) -> bool {
    let by = |text: &str| match pattern.check(text) {
        PatternMatch::Positive => Some(true),
        PatternMatch::Negative => Some(false),
        PatternMatch::NotMatched => None,
    };
    by(&host.info().hostname)
        .or_else(|| by(&host.machine_guid_text))
        .or_else(|| {
            let id = host.node_id.load_full()?;
            by(&id.to_string())
        })
        .unwrap_or(false)
}

/// What a window is held against for a node. As in C, a node without data keeps samples from the start of time:
/// while online it is in every window.
pub(crate) fn node_span(data: Option<Span>, online: bool) -> Span {
    let mut span = data.unwrap_or(Span {
        first: 0,
        last: 0,
        collected: false,
    });
    span.collected |= online;
    span
}

pub(super) fn walk(
    view: &AgentView,
    asked: &Asked,
    control: &Control<'_>,
) -> Result<Found, ApiError> {
    let mut found = Found::default();
    found.versions.nodes_hard = view.agent.nodes_version();
    let by_contexts = asked.contexts.is_some() || asked.scope_contexts.is_some();
    let walk_contexts = matches!(asked.what, What::Contexts | What::Search) || by_contexts;

    for host in view.hosts.all() {
        if asked
            .scope_nodes
            .as_ref()
            .is_some_and(|p| !matches_host(p, &host))
        {
            continue;
        }
        let of = view.contexts.host(&host.machine_guid);
        if let Some(of) = &of {
            let versions = of.versions();
            found.versions.contexts_hard += versions.structure;
            found.versions.contexts_soft += versions.published;
        }
        let (hard, soft) = view.alerts.versions(&host);
        found.versions.alerts_hard += hard;
        found.versions.alerts_soft += soft;

        if !asked.what.has_nodes()
            || asked
                .nodes
                .as_ref()
                .is_some_and(|p| !matches_host(p, &host))
        {
            continue;
        }
        let in_window = |span: Option<Span>, update_every: u32| {
            asked.window.is_none_or(|window| {
                span.is_some_and(|span| span.overlaps(window, asked.now, update_every))
            })
        };
        let data = of.as_ref().and_then(|of| of.span());
        let host_span = node_span(data, host.is_online());
        if !in_window(Some(host_span), 0) {
            continue;
        }
        control.check()?;

        let mut listed = !walk_contexts;
        if walk_contexts {
            // with neither a selection nor a window, a node is listed also when it has nothing
            listed = !by_contexts && asked.window.is_none();
            let Some(of) = &of else {
                if listed {
                    found.nodes.push(host);
                }
                continue;
            };
            let open =
                (asked.what == What::Search || Merged::needs_instances(asked)).then(|| of.open());
            let mut add = |context: &Arc<Context<Chart>>| {
                if !in_window(context.summary().span, 0) {
                    return;
                }
                let matched = match (&asked.q, &open) {
                    (Some(q), Some(open)) => {
                        let matched = search::search(asked, q, context, open, &mut found.searches);
                        if matched.is_none() {
                            return;
                        }
                        matched
                    }
                    _ => None,
                };
                listed = true;
                if matches!(asked.what, What::Contexts | What::Search) {
                    found.contexts.add(asked, context, open.as_ref(), matched);
                }
            };
            match (&asked.scope_contexts, &asked.scope_contexts_text) {
                (Some(pattern), Some(text)) => match of.context(text) {
                    Some(context) => add(&context),
                    None => {
                        for (i, context) in of.contexts().enumerate() {
                            if i % CHECK_EVERY == 0 {
                                control.check()?;
                            }
                            if pattern.matches(&*context.id) {
                                add(&context);
                            }
                        }
                    }
                },
                _ => {
                    for (i, context) in of.contexts().enumerate() {
                        if i % CHECK_EVERY == 0 {
                            control.check()?;
                        }
                        add(&context);
                    }
                }
            }
        }
        if listed {
            found.nodes.push(host);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use nd_contexts::Window;

    use super::*;

    #[test]
    fn an_online_node_without_data_is_in_an_old_window() {
        let old = Window {
            after: 100,
            before: 200,
        };
        let now = 1_000_000;
        assert!(node_span(None, true).overlaps(old, now, 0));
        assert!(!node_span(None, false).overlaps(old, now, 0));
        let data = Span {
            first: 500,
            last: 600,
            collected: false,
        };
        assert!(!node_span(Some(data), true).overlaps(old, now, 0));
    }
}
