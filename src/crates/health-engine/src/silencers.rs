// SPDX-License-Identifier: GPL-3.0-or-later
//! What users silenced or disabled with the API.

use crate::pattern::Pattern;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Silence {
    #[default]
    None,
    /// Alerts are evaluated, and nothing is sent.
    Notifications,
    /// Alerts are not evaluated.
    Alerts,
}

/// `kind` is for all of them: the last command decides what every selector does.
#[derive(Debug, Clone, Default)]
pub struct Silencers {
    pub all: bool,
    pub kind: Silence,
    pub selectors: Vec<Selector>,
}

/// A selector without any pattern is for all alerts.
#[derive(Debug, Clone, Default)]
pub struct Selector {
    pub alerts: Pattern,
    pub charts: Pattern,
    pub contexts: Pattern,
    pub hosts: Pattern,
}

impl Silencers {
    pub(crate) fn silence(
        &self,
        alert: &[u8],
        chart: &[u8],
        context: &[u8],
        host: &[u8],
    ) -> Silence {
        let is_selected = |selector: &Selector| {
            selector.alerts.accepts(alert)
                && selector.contexts.accepts(context)
                && selector.hosts.accepts(host)
                && selector.charts.accepts(chart)
        };
        if self.all || self.selectors.iter().any(is_selected) {
            self.kind
        } else {
            Silence::None
        }
    }

    /// Whether there is anything to ask [`Silencers::silence`] for.
    pub(crate) fn are_set(&self) -> bool {
        self.kind != Silence::None && (self.all || !self.selectors.is_empty())
    }
}
