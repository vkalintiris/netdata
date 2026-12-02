//! The choice between the existing request and the operations, made on
//! the raw body before either is parsed: a body whose top-level object has
//! the key `op` goes to the operations, every other body (none, not JSON,
//! not an object, no `op`) to the existing request's handler exactly as
//! before, so not even the texts of its errors change.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use netdata_plugin_protocol::{FunctionDeclaration, FunctionResult};
use otel_bridge::function::{FunctionContext, HandlerAdapter, RawFunctionHandler};

use super::super::handler::OtelLogsHandler;
use super::handler::LogsOpsHandler;

/// The `otel-logs` Function: the existing request and the operations.
pub(crate) struct LogsFunction {
    existing: HandlerAdapter<OtelLogsHandler>,
    ops: HandlerAdapter<LogsOpsHandler>,
}

impl LogsFunction {
    pub(crate) fn new(existing: OtelLogsHandler, ops: LogsOpsHandler) -> Self {
        Self {
            existing: HandlerAdapter::new(existing),
            ops: HandlerAdapter::new(ops),
        }
    }
}

/// Whether `payload` is a JSON object with a top-level `op`. Anything that
/// is not such an object is the existing request's to answer or refuse.
pub(crate) fn has_op(payload: Option<&[u8]>) -> bool {
    let Some(bytes) = payload else {
        return false;
    };
    match serde_json::from_slice::<HashMap<String, serde::de::IgnoredAny>>(bytes) {
        Ok(members) => members.contains_key("op"),
        Err(_) => false,
    }
}

#[async_trait]
impl RawFunctionHandler for LogsFunction {
    async fn handle_raw(&self, ctx: Arc<FunctionContext>) -> FunctionResult {
        if has_op(ctx.function_call.payload.as_deref()) {
            self.ops.handle_raw(ctx).await
        } else {
            self.existing.handle_raw(ctx).await
        }
    }

    /// The existing request's declaration: the operations add no Function.
    fn declaration(&self) -> FunctionDeclaration {
        // Version 2 tells a dashboard that the operations exist beside the
        // existing request; version 1 answered the existing request only.
        let mut declaration = self.existing.declaration();
        declaration.version = Some(2);
        declaration
    }
}
