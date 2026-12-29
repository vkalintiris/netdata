// SPDX-License-Identifier: GPL-3.0-or-later
//! The nodes that `alerts` and `alert_transitions` are about, and for `alerts` what their charts have. It is the walk
//! of `describe` with another meaning of the contexts. C: `api_v2_contexts.c`, `rrdcontext_to_json_v2_add_host()`.

use std::sync::Arc;

use nd_contexts::{Context, Window};
use nd_health::List;
use nd_model::{Chart, Host};
use nd_text::pattern::SimplePattern;

use crate::ApiError;
use crate::call::Control;
use crate::endpoints::describe::{AgentView, matches_host, node_span};

/// Contexts between two looks at the clock and at the client.
const CHECK_EVERY: usize = 64;

/// Which nodes and contexts a request selects.
#[derive(Default)]
pub(super) struct Selection {
    pub scope_nodes: Option<SimplePattern>,
    pub nodes: Option<SimplePattern>,
    pub scope_contexts: Option<SimplePattern>,
    /// As given, for the lookup of one context by its id.
    pub scope_contexts_text: Option<String>,
    pub contexts: Option<SimplePattern>,
    /// Only for `alerts`: the history has its own time.
    pub window: Option<Window>,
    pub now: i64,
}

/// The nodes that the answer lists; their place in it is `ni`. With a `list`, the alerts of each go into it.
pub(super) fn walk(
    view: &AgentView,
    selection: &Selection,
    mut list: Option<&mut List<'_>>,
    control: &Control<'_>,
) -> Result<Vec<Arc<Host>>, ApiError> {
    let by_contexts = selection.contexts.is_some() || selection.scope_contexts.is_some();
    let mut listed_nodes = Vec::new();

    for host in view.hosts.all() {
        let out = |pattern: &Option<SimplePattern>| {
            let matches = |pattern| matches_host(pattern, &host);
            !pattern.as_ref().is_none_or(matches)
        };
        if out(&selection.scope_nodes) || out(&selection.nodes) {
            continue;
        }
        let of = view.contexts.host(&host.machine_guid);
        if let Some(window) = selection.window {
            let data = of.as_ref().and_then(|of| of.span());
            let span = node_span(data, host.is_online());
            if !span.overlaps(window, selection.now, 0) {
                continue;
            }
        }
        control.check()?;

        let may_have = list
            .as_deref_mut()
            .map(|list| list.begin_node(&host, listed_nodes.len()));
        let mut listed = !by_contexts && selection.window.is_none();
        let walks = may_have.unwrap_or(by_contexts);
        if let Some(of) = of.filter(|_| walks) {
            let mut add = |context: &Arc<Context<Chart>>| {
                let in_window = |window| {
                    let span = context.summary().span;
                    span.is_some_and(|span| span.overlaps(window, selection.now, 0))
                };
                if !selection.window.is_none_or(in_window) {
                    return;
                }
                let Some(list) = list.as_deref_mut() else {
                    listed = true;
                    return;
                };
                let wanted = selection.contexts.as_ref();
                if wanted.is_some_and(|wanted| !wanted.matches(&*context.id)) {
                    return;
                }
                for chart in of.charts_of(&context.id) {
                    listed |= list.add_chart(&chart);
                }
            };
            let one = selection.scope_contexts_text.as_deref();
            match one.and_then(|id| of.context(id)) {
                Some(context) => add(&context),
                None => {
                    for (i, context) in of.contexts().enumerate() {
                        if i % CHECK_EVERY == 0 {
                            control.check()?;
                        }
                        let scope = selection.scope_contexts.as_ref();
                        if scope.is_none_or(|scope| scope.matches(&*context.id)) {
                            add(&context);
                        }
                    }
                }
            }
        }
        if let Some(list) = list.as_deref_mut() {
            listed |= list.add_others(&host);
        }
        if listed {
            listed_nodes.push(host);
        }
    }
    Ok(listed_nodes)
}
