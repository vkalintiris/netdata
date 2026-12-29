// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/ml_info`: how far the anomaly detection of a node is.

use std::sync::Arc;

use super::pretty;
use crate::host::Host;
use crate::{ApiError, Call, Caller, Operation, Reply};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Detection {
    pub running: bool,
    pub anomalous: u64,
    pub normal: u64,
    pub total: u64,
    pub trained: u64,
}

pub trait Detections: Send + Sync + 'static {
    /// `None` while the agent starts.
    fn of(&self, host: &Host) -> Option<Detection>;
}

pub struct MlInfo(pub Arc<dyn Detections>);

impl Operation for MlInfo {
    type Request = ();

    fn parse(&self, _: &Call<'_>) -> Result<(), ApiError> {
        Ok(())
    }

    fn run(&self, caller: &Caller<'_>, (): &()) -> Result<Reply, ApiError> {
        let d = self.0.of(&caller.host).ok_or_else(ApiError::unavailable)?;
        let mut json = pretty();
        json.member_add_uint64("version", 2);
        json.member_add_uint64("ml-running", d.running.into());
        json.member_add_uint64("anomalous-dimensions", d.anomalous);
        json.member_add_uint64("normal-dimensions", d.normal);
        json.member_add_uint64("total-dimensions", d.total);
        json.member_add_uint64("trained-dimensions", d.trained);
        Ok(Reply::json(json.finalize()))
    }
}
