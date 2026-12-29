// SPDX-License-Identifier: GPL-3.0-or-later
//! What the tools about alerts need of health. The server checks the rights of the caller and the parameters; who
//! implements [`Alerts`] answers with the JSON object that the API has for a model: long member names, times as
//! RFC3339, minified.

use nd_api::{ApiError, Caller};

/// `list_raised_alerts` and `list_running_alerts`: the alerts section of `contexts`.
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
    /// As given; relative times are near zero. Both are zero for the raised ones.
    pub after: i64,
    pub before: i64,
    /// The most alerts of the answer.
    pub limit: usize,
}

/// `list_alert_transitions`: `alert_transitions`, with the configurations of what it lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransitionsQuestion {
    pub nodes: Option<String>,
    pub after: i64,
    pub before: i64,
    pub timeout_ms: u64,
    /// The most transitions of the answer.
    pub last: usize,
    /// What the answer before gave as `nextCursor`.
    pub cursor: Option<String>,
    /// The facets `f_status`, `f_class`, `f_type`, `f_component`, `f_role`, `f_alert`, `f_instance` and `f_context`:
    /// each `None` or names separated by `|`.
    pub status: Option<String>,
    pub classifications: Option<String>,
    pub types: Option<String>,
    pub components: Option<String>,
    pub roles: Option<String>,
    pub alerts: Option<String>,
    pub instances: Option<String>,
    pub contexts: Option<String>,
}

pub trait Alerts: Send + Sync + 'static {
    fn list(&self, caller: &Caller<'_>, question: &AlertsQuestion) -> Result<Vec<u8>, ApiError>;

    fn transitions(
        &self,
        caller: &Caller<'_>,
        question: &TransitionsQuestion,
    ) -> Result<Vec<u8>, ApiError>;
}
