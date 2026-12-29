// SPDX-License-Identifier: GPL-3.0-or-later
//! The answer of a handler.

use std::future::Future;

use nd_http::{ContentType, Later, Response};

/// An answer. It is not cacheable unless the handler says so.
#[derive(Debug, Default)]
pub struct Reply {
    pub code: u16,
    pub content_type: ContentType,
    pub body: Vec<u8>,
    /// The answer to this URL never changes.
    pub cacheable: bool,
    /// When the answer gets old, seconds since the epoch; 0 for the default.
    pub expires: i64,
    pub has_cookies: bool,
    pub tracking_required: bool,
    headers: String,
    later: Option<Later>,
}

impl Reply {
    pub fn new(content_type: ContentType, body: impl Into<Vec<u8>>) -> Self {
        Self {
            code: 200,
            content_type,
            body: body.into(),
            ..Self::default()
        }
    }

    /// An answer that is not there yet. No thread waits for it, and it is dropped when the client leaves. Only for a
    /// [`Caller`](crate::Caller) that `can_wait`.
    pub fn later(answer: impl Future<Output = Reply> + Send + 'static) -> Self {
        let later = Later::new(async {
            let mut resp = Response::default();
            answer.await.write(&mut resp);
            resp
        });
        Self {
            later: Some(later),
            ..Self::new(ContentType::TextPlain, "")
        }
    }

    pub fn json(body: impl Into<Vec<u8>>) -> Self {
        Self::new(ContentType::Json, body)
    }

    pub fn code(mut self, code: u16) -> Self {
        self.code = code;
        self
    }

    pub fn cacheable(mut self, cacheable: bool) -> Self {
        self.cacheable = cacheable;
        self
    }

    /// Adds a header. Control characters are dropped from the value, so it cannot add headers of its own.
    pub fn header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.push_str(name);
        self.headers.push_str(": ");
        self.headers
            .extend(value.chars().filter(|c| !c.is_control()));
        self.headers.push_str("\r\n");
        self
    }

    /// Adds complete header lines, each ending in CRLF, that another part of the daemon made.
    pub(crate) fn header_lines(mut self, lines: &str) -> Self {
        self.headers.push_str(lines);
        self
    }

    /// Browsers must not show the body as a page of this server: for text that plugins, children or users made.
    pub fn untrusted(self) -> Self {
        self.header("X-Content-Type-Options", "nosniff")
            .header("Content-Security-Policy", "sandbox")
    }

    pub fn write(self, resp: &mut Response) {
        resp.code = self.code;
        resp.content_type = self.content_type;
        resp.body = self.body;
        resp.cacheable = self.cacheable;
        if self.expires != 0 {
            resp.expires = self.expires;
        }
        resp.has_cookies |= self.has_cookies;
        resp.tracking_required |= self.tracking_required;
        resp.headers.push_str(&self.headers);
        resp.later = self.later;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_value_cannot_start_another_header() {
        let mut resp = Response::default();
        Reply::json("{}")
            .header("Refresh", "1\r\nSet-Cookie: a=b")
            .write(&mut resp);
        assert_eq!(resp.headers, "Refresh: 1Set-Cookie: a=b\r\n");
    }
}
