// SPDX-License-Identifier: GPL-3.0-or-later
//! What the tools about alerts need of health. The server checks the rights of the caller and the parameters; who
//! implements [`Alerts`] answers with the JSON object that the API has for a model: long member names, times as
//! RFC3339, minified.

use nd_api::{ApiError, Caller};

pub use nd_api::endpoints::{AlertsQuestion, ModelAlerts, TransitionsQuestion};

pub trait Alerts: Send + Sync + 'static {
    fn list(&self, caller: &Caller<'_>, question: &AlertsQuestion) -> Result<Vec<u8>, ApiError>;

    fn transitions(
        &self,
        caller: &Caller<'_>,
        question: &TransitionsQuestion,
    ) -> Result<Vec<u8>, ApiError>;
}

impl Alerts for ModelAlerts {
    fn list(&self, caller: &Caller<'_>, question: &AlertsQuestion) -> Result<Vec<u8>, ApiError> {
        ModelAlerts::list(self, caller, question)
    }

    fn transitions(
        &self,
        caller: &Caller<'_>,
        question: &TransitionsQuestion,
    ) -> Result<Vec<u8>, ApiError> {
        ModelAlerts::transitions(self, caller, question)
    }
}
