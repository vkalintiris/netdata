// SPDX-License-Identifier: GPL-3.0-or-later
//! Why a request has no result. The names and numbers are what clients of C get.

use nd_api::ApiError;
use serde_json::{Value, json};

/// C: `MCP_RETURN_CODE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Code {
    Error = 1,
    InvalidParams = 2,
    NotFound = 3,
    Internal = 4,
    NotImplemented = 5,
    BadRequest = 6,
}

impl Code {
    fn name(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::InvalidParams => "INVALID_PARAMS",
            Self::NotFound => "NOT_FOUND",
            Self::Internal => "INTERNAL_ERROR",
            Self::NotImplemented => "NOT_IMPLEMENTED",
            Self::BadRequest => "BAD_REQUEST",
        }
    }

    /// The code of JSON-RPC.
    fn rpc(self) -> i32 {
        match self {
            Self::InvalidParams => -32602,
            Self::NotFound | Self::NotImplemented => -32601,
            Self::BadRequest => -32600,
            Self::Internal => -32603,
            Self::Error => -32000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct McpError {
    pub(crate) code: Code,
    /// Empty stands for the name of the code.
    pub(crate) message: String,
}

impl McpError {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(Code::BadRequest, message)
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(Code::InvalidParams, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(Code::NotFound, message)
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(Code::Error, message)
    }

    /// What is told: the message, or else the name of the code.
    pub fn text(&self) -> &str {
        match self.message.as_str() {
            "" => self.code.name(),
            message => message,
        }
    }

    /// The member `error` of a response.
    pub fn to_json(&self) -> Value {
        let message = self.text();
        json!({
            "code": self.code.rpc(),
            "message": message,
            "data": {
                "status": "error",
                "code": self.code.name(),
                "codeNumeric": self.code as i32,
                "message": message,
            },
        })
    }

    /// What the API refused, as a failed tool.
    pub fn api(tool: &str, error: ApiError) -> Self {
        let why = match error {
            ApiError::Text { code, message } => format!("{message} (http error code {code})"),
            ApiError::Json { code, message } => format!("{message} (http error code {code})"),
            ApiError::DeniedByAcl => "access is denied from your address".into(),
            ApiError::NotPermitted { .. } => "you are not allowed to access this data".into(),
            ApiError::Timeout => "the query timed out".into(),
            ApiError::Cancelled => "the request was cancelled".into(),
        };
        Self::failed(format!("Failed to run {tool}: {why}"))
    }
}
