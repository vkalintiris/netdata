// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/ml_info`: how far the anomaly detection of a node is.

use std::sync::Arc;

use nd_text::JsonWriter;

use super::pretty;
use crate::host::Host;
use crate::{ApiError, Call, Caller, Operation, Reply};

pub trait Detections: Send + Sync + 'static {
    /// Writes the members of the answer: none for a node without machine learning.
    fn write_detection(&self, host: &Host, json: &mut JsonWriter);
}

pub struct MlInfo(pub Arc<dyn Detections>);

impl Operation for MlInfo {
    type Request = ();

    fn parse(&self, _: &Call<'_>) -> Result<(), ApiError> {
        Ok(())
    }

    fn run(&self, caller: &Caller<'_>, (): &()) -> Result<Reply, ApiError> {
        let mut json = pretty();
        self.0.write_detection(&caller.host, &mut json);
        Ok(Reply::json(json.finalize()))
    }
}
