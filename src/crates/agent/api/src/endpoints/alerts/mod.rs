// SPDX-License-Identifier: GPL-3.0-or-later
//! The alerts of the API: those of `health.d` from `nd-health`, those of `alerts.d` from `nd-alerts`.
//!
//! The daemon makes a [`HealthFacts`], gives it to whatever asks about alerts (`QueryData::health`, `AgentView::alerts`,
//! `Manage::health`, the source of `allmetrics`), and registers the endpoints with [`Router::alerts`] and
//! [`Router::alert_rules`].

mod health;
mod model;
mod rules;
mod v1;
mod v2;
mod walk;

use std::sync::Arc;

use nd_health::Health;

pub use health::HealthFacts;
pub use model::{AlertsQuestion, ModelAlerts, TransitionsQuestion};
pub use rules::RuleAnswers;

use super::describe::AgentView;
use crate::{Endpoint, Router};

impl Router {
    /// `alarms`, `alarms_values`, `alarm_log`, `alarm_count`, `alarm_variables`, `variable`, `alerts`,
    /// `alert_transitions` and `alert_config`, in all their versions. `manage/health` is [`super::Manage`].
    pub fn alerts(mut self, health: &Arc<Health>, view: &Arc<AgentView>) -> Self {
        use v1::Command as C;
        for (endpoint, command) in [
            (Endpoint::Alarms, C::Alarms),
            (Endpoint::AlarmsValues, C::Values),
            (Endpoint::AlarmLog, C::Log),
            (Endpoint::AlarmCount, C::Count),
            (Endpoint::AlarmVariables, C::Variables),
            (Endpoint::Variable, C::Variable),
        ] {
            let (health, view) = (health.clone(), view.clone());
            let handler = v1::V1 {
                command,
                health,
                view,
            };
            self = self.on(endpoint, handler);
        }
        use v2::Command as V;
        for (endpoint, command) in [
            (Endpoint::Alerts, V::Alerts),
            (Endpoint::AlertTransitions, V::Transitions),
            (Endpoint::AlertConfig, V::Config),
        ] {
            let (health, view) = (health.clone(), view.clone());
            let handler = v2::V2 {
                command,
                health,
                view,
            };
            self = self.on(endpoint, handler);
        }
        self
    }

    /// `/api/v1/rules` and `/api/v1/alerts`, in the format of Prometheus.
    pub fn alert_rules(mut self, rules: &Arc<dyn RuleAnswers>) -> Self {
        use nd_alerts::Endpoint as E;
        for (endpoint, command) in [
            (Endpoint::PromqlRules, E::Rules),
            (Endpoint::PromqlAlerts, E::Alerts),
        ] {
            let rules = rules.clone();
            self = self.on(endpoint, rules::Rules { command, rules });
        }
        self
    }
}
