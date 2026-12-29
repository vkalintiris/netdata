// SPDX-License-Identifier: GPL-3.0-or-later
//! The two answers about alerts that MCP gives a model. C: `mcp-tools-list-metadata.c` and
//! `mcp-tools-alert-transitions.c`, which ask `contexts` of v2 for them.

use std::sync::Arc;

use nd_health::Health;

use super::v2::{Asked, Command, V2};
use crate::endpoints::describe::AgentView;
use crate::names::{AlertStatuses, ContextsOptions as O};
use crate::{ApiError, Caller};

/// The list of raised alerts, or of all the running ones.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AlertsQuestion {
    /// The raised ones, each instance with its values; else a summary of the alerts of every status.
    pub raised: bool,
    /// Pattern of nodes.
    pub nodes: Option<String>,
    /// Pattern of contexts.
    pub contexts: Option<String>,
    /// Pattern of alert names.
    pub alerts: Option<String>,
    /// Relative times are near zero. Both are zero for the raised ones.
    pub after: i64,
    pub before: i64,
    /// The most alerts of the answer.
    pub limit: usize,
}

/// The transitions of alerts, with the configurations of what is listed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransitionsQuestion {
    pub nodes: Option<String>,
    pub after: i64,
    pub before: i64,
    pub timeout_ms: u64,
    /// The most transitions of the answer.
    pub last: usize,
    /// The `nextCursor` of the answer before.
    pub cursor: Option<String>,
    /// The facets: each `None` or names separated by `|`.
    pub status: Option<String>,
    pub classifications: Option<String>,
    pub types: Option<String>,
    pub components: Option<String>,
    pub roles: Option<String>,
    pub alerts: Option<String>,
    pub instances: Option<String>,
    pub contexts: Option<String>,
}

/// Answers for a model: long member names, times as RFC3339, minified. The caller checks the rights.
pub struct ModelAlerts {
    health: Arc<Health>,
    view: Arc<AgentView>,
}

const FOR_MODEL: O = O::MCP
    .union(O::RFC3339)
    .union(O::LONG_JSON_KEYS)
    .union(O::MINIFY);

impl ModelAlerts {
    pub fn new(health: &Arc<Health>, view: &Arc<AgentView>) -> Self {
        let (health, view) = (health.clone(), view.clone());
        Self { health, view }
    }

    fn endpoint(&self, command: Command) -> V2 {
        let (health, view) = (self.health.clone(), self.view.clone());
        V2 {
            command,
            health,
            view,
        }
    }

    pub fn list(
        &self,
        caller: &Caller<'_>,
        question: &AlertsQuestion,
    ) -> Result<Vec<u8>, ApiError> {
        let (shown, status) = if question.raised {
            (O::INSTANCES.union(O::VALUES), AlertStatuses::RAISED)
        } else {
            (O::SUMMARY, AlertStatuses::all())
        };
        let asked = Asked {
            scope_nodes: question.nodes.clone(),
            scope_contexts: question.contexts.clone(),
            alert: question.alerts.clone(),
            after: question.after,
            before: question.before,
            limit: question.limit,
            options: FOR_MODEL | shown,
            status,
            // C asks for the alerts alone, without the nodes they are on
            has_no_nodes: true,
            ..Asked::default()
        };
        let reply = self.endpoint(Command::Alerts).alerts(caller, &asked)?;
        Ok(reply.body)
    }

    pub fn transitions(
        &self,
        caller: &Caller<'_>,
        question: &TransitionsQuestion,
    ) -> Result<Vec<u8>, ApiError> {
        let asked = Asked {
            scope_nodes: question.nodes.clone(),
            after: question.after,
            before: question.before,
            timeout: question.timeout_ms,
            limit: question.last,
            last: u32::try_from(question.last).unwrap_or(u32::MAX).max(1),
            cursor: question.cursor.clone(),
            options: FOR_MODEL | O::CONFIGURATIONS,
            // in the order of the facets; there is none for nodes
            facets: [
                question.status.clone(),
                question.types.clone(),
                question.roles.clone(),
                question.classifications.clone(),
                question.components.clone(),
                None,
                question.alerts.clone(),
                question.instances.clone(),
                question.contexts.clone(),
            ],
            ..Asked::default()
        };
        let reply = self
            .endpoint(Command::Transitions)
            .transitions(caller, &asked)?;
        Ok(reply.body)
    }
}
