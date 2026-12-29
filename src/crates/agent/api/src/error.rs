// SPDX-License-Identifier: GPL-3.0-or-later
//! What can go wrong with a request, and the one place where that becomes an answer.

use nd_http::{ContentType, Response};
use nd_text::{JsonOptions, JsonWriter};

/// A request that was not served. Handlers return it; [`ApiError::write`] makes the answer.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    /// A plain text answer, which is what most endpoints give.
    #[error("{code}: {message}")]
    Text { code: u16, message: String },
    /// `{"status": code, "errorMessage": message}`, the form of functions and settings.
    #[error("{code}: {message}")]
    Json { code: u16, message: String },
    /// The access lists of `[web]` do not allow it.
    #[error("denied by the access lists")]
    DeniedByAcl,
    /// The user lacks a permission.
    #[error("not permitted")]
    NotPermitted { signed_in: bool },
    /// The deadline of the request passed.
    #[error("timeout")]
    Timeout,
    /// Nobody waits for the answer.
    #[error("cancelled")]
    Cancelled,
}

impl ApiError {
    pub fn new(code: u16, message: impl Into<String>) -> Self {
        Self::Text {
            code,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(404, message)
    }

    /// The feature is off, or the daemon is starting or stopping.
    pub fn unavailable() -> Self {
        Self::new(503, "This service is currently unavailable.")
    }

    /// There is no memory for the answer now.
    pub(crate) fn busy() -> Self {
        Self::new(503, "The server is busy. Please try again later.")
    }

    pub fn json(code: u16, message: impl Into<String>) -> Self {
        Self::Json {
            code,
            message: message.into(),
        }
    }

    pub fn write(&self, resp: &mut Response) {
        match self {
            Self::Text { code, message } => {
                resp.text(*code, message.as_bytes());
            }
            Self::Json { code, message } => {
                resp.text(*code, status_message(*code, message));
                resp.content_type = ContentType::Json;
            }
            Self::DeniedByAcl => {
                resp.denied_by_acl();
            }
            Self::NotPermitted { signed_in } => {
                resp.permission_denied(*signed_in);
            }
            Self::Timeout => {
                resp.text(504, "Query timeout exceeded");
            }
            Self::Cancelled => {
                resp.text(499, "Query interrupted");
            }
        }
        resp.cacheable = false;
    }
}

/// The JSON of `nrpc_call_error()`. A success uses it too.
pub(crate) fn status_message(code: u16, message: &str) -> Vec<u8> {
    let mut json = JsonWriter::new(JsonOptions::MINIFY);
    json.member_add_uint64("status", code.into());
    json.member_add_string("errorMessage", message);
    json.finalize()
}
