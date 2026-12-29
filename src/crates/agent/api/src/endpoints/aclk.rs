// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/aclk`: the state of the connection to Cloud.

use std::sync::Arc;

use super::describe::DaemonFacts;
use crate::{ApiError, Call, Caller, Operation, Reply};

pub struct Aclk(pub Arc<dyn DaemonFacts>);

impl Operation for Aclk {
    type Request = ();

    fn parse(&self, _: &Call<'_>) -> Result<(), ApiError> {
        Ok(())
    }

    fn run(&self, _: &Caller<'_>, (): &()) -> Result<Reply, ApiError> {
        Ok(Reply::json(self.0.cloud_state()))
    }
}
