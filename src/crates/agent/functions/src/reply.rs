// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::{SystemTime, UNIX_EPOCH};

use nd_plugin_proto::command::ResultFormat;
use nd_text::{JsonOptions, JsonWriter};

/// The HTTP statuses that Functions answer with.
pub mod status {
    pub const OK: u16 = 200;
    pub const BAD_REQUEST: u16 = 400;
    pub const FORBIDDEN: u16 = 403;
    pub const NOT_FOUND: u16 = 404;
    /// Also the answer to an anonymous caller who needs to sign in.
    pub(crate) const PRECONDITION_FAILED: u16 = 412;
    pub(crate) const TOO_LARGE: u16 = 413;
    pub const CLIENT_CLOSED_REQUEST: u16 = 499;
    pub const SERVICE_UNAVAILABLE: u16 = 503;
    pub const GATEWAY_TIMEOUT: u16 = 504;
}

/// The one body a call ends with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub format: ResultFormat,
    /// Seconds since the epoch. Zero: the answer must not be cached.
    pub expires: i64,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn new(status: u16, format: ResultFormat, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            format,
            expires: 0,
            body: body.into(),
        }
    }

    pub fn json(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self::new(status, ResultFormat::Json, body)
    }

    /// `{"status": ..., "errorMessage": ...}`, the error answer of every Function.
    pub fn error(status: u16, message: &str) -> Self {
        Self::error_with_key(status, None, message)
    }

    /// `key` becomes `errorMsgKey`, which dashboards use to recognise a denial.
    pub(crate) fn error_with_key(status: u16, key: Option<&str>, message: &str) -> Self {
        let mut json = JsonWriter::new(JsonOptions::MINIFY);
        json.member_add_int64("status", i64::from(status));
        if let Some(key) = key {
            json.member_add_string("errorMsgKey", key);
        }
        json.member_add_string("errorMessage", message);

        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        Self {
            expires: now.map_or(0, |d| d.as_secs() as i64 + 1),
            ..Self::json(status, json.finalize())
        }
    }

    /// For a transport that lost its peer inside a result: a partial body must not report success.
    pub fn truncated(mut self) -> Self {
        if (200..300).contains(&self.status) {
            self.status = status::SERVICE_UNAVAILABLE;
        }
        self
    }
}
