// SPDX-License-Identifier: GPL-3.0-or-later
//! The parameters of the v2 and v3 endpoints that describe nodes and contexts.

use nd_query::Timeframe;
use nd_text::pattern::{PrefixMode, SimplePattern};

use super::What;
use crate::Params;
use crate::names::{ContextsOptions, contexts_options};

/// What a request selects, as it was asked: texts are patterns of the daemon.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DescribeRequest {
    pub scope_nodes: Option<String>,
    pub nodes: Option<String>,
    pub scope_contexts: Option<String>,
    pub contexts: Option<String>,
    /// What `q` searches for.
    pub q: Option<String>,
    pub after: i64,
    pub before: i64,
    pub options: ContextsOptions,
    /// Milliseconds; 0 is no limit.
    pub timeout: u64,
    /// The most items of a list; 0 is no limit.
    pub limit: usize,
}

impl DescribeRequest {
    /// What is asked when a request says nothing. Code that has no query string starts from this.
    pub fn new(what: What) -> Self {
        Self {
            options: what.default_options(),
            ..Self::default()
        }
    }

    pub(super) fn parse(what: What, params: &Params) -> Self {
        let mut r = Self::new(what);
        r.scope_nodes = params.string("scope_nodes");
        r.nodes = params.string("nodes");
        if what.takes_contexts() {
            r.scope_contexts = params.string("scope_contexts");
            r.contexts = params.string("contexts");
        }
        if what == What::Search {
            r.q = params.string("q");
        }
        for list in params.all(&["options"]) {
            r.options |= contexts_options(list);
        }
        r.after = params.int("after").unwrap_or_default();
        r.before = params.int("before").unwrap_or_default();
        r.timeout = params.uint("timeout").unwrap_or_default();
        let limit = params
            .uint("cardinality")
            .or(params.uint("cardinality_limit"));
        r.limit = limit.and_then(|n| n.try_into().ok()).unwrap_or_default();
        r
    }
}

fn pattern(text: Option<&str>) -> Option<SimplePattern> {
    SimplePattern::from_config(text?, PrefixMode::Exact, true)
}

/// A request with its patterns and its time window made.
pub(super) struct Asked {
    pub what: What,
    pub options: ContextsOptions,
    pub limit: usize,
    pub scope_nodes: Option<SimplePattern>,
    pub nodes: Option<SimplePattern>,
    pub scope_contexts: Option<SimplePattern>,
    /// As given, for the lookup of one context by its id.
    pub scope_contexts_text: Option<String>,
    pub contexts: Option<SimplePattern>,
    pub q: Option<SimplePattern>,
    /// `None` when the request has no window.
    pub window: Option<nd_contexts::Window>,
    pub now: i64,
}

impl Asked {
    pub fn new(what: What, r: &DescribeRequest, clock: i64) -> Self {
        let frame =
            (r.after != 0 || r.before != 0).then(|| Timeframe::new(r.after, r.before, clock));
        Self {
            what,
            options: r.options,
            limit: r.limit,
            scope_nodes: pattern(r.scope_nodes.as_deref()),
            nodes: pattern(r.nodes.as_deref()),
            scope_contexts: pattern(r.scope_contexts.as_deref()),
            scope_contexts_text: r.scope_contexts.clone(),
            contexts: pattern(r.contexts.as_deref()),
            q: r.q
                .as_deref()
                .and_then(|q| SimplePattern::from_config(q, PrefixMode::Substring, false)),
            window: frame.map(|f| nd_contexts::Window {
                after: f.after,
                before: f.before,
            }),
            now: frame.map_or(clock, |f| f.now),
        }
    }

    pub fn has(&self, option: ContextsOptions) -> bool {
        self.options.contains(option)
    }
}
