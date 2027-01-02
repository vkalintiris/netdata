// SPDX-License-Identifier: GPL-3.0-or-later
//! The reply to an HTTP request: its status, and where it ends.

/// What the start of a reply says so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Head {
    pub(crate) status: u16,
    /// The whole reply was read and the server keeps the connection.
    pub(crate) reusable: bool,
    /// Nothing more of this reply has to be read.
    pub(crate) complete: bool,
}

fn find(data: &[u8], what: &[u8]) -> Option<usize> {
    data.windows(what.len()).position(|w| w == what)
}

/// The length of a chunked body, once all of it is there.
fn chunked(body: &[u8]) -> Option<usize> {
    let mut at = 0;
    loop {
        let line = find(body.get(at..)?, b"\r\n")?;
        let size = std::str::from_utf8(body.get(at..at + line)?).ok()?;
        let size = usize::from_str_radix(size.split(';').next()?.trim(), 16).ok()?;
        at += line + 2;
        if size == 0 {
            // trailers, up to an empty line
            loop {
                let line = find(body.get(at..)?, b"\r\n")?;
                at += line + 2;
                if line == 0 {
                    return Some(at);
                }
            }
        }
        at = at.checked_add(size)?.checked_add(2)?;
    }
}

/// How much of a reply's text is worth a log line.
const EXCERPT: usize = 200;

/// The start of a body as one line of text.
pub(super) fn excerpt(mut body: &[u8], is_chunked: bool) -> String {
    // the size of the first chunk says nothing
    if is_chunked && let Some(line) = find(body, b"\r\n") {
        body = body.get(line + 2..).unwrap_or_default();
        body = body
            .get(..find(body, b"\r\n").unwrap_or(body.len()))
            .unwrap_or_default();
    }
    let start = body.get(..body.len().min(EXCERPT * 4)).unwrap_or_default();
    String::from_utf8_lossy(start)
        .trim()
        .chars()
        .take(EXCERPT)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The status line and headers, and the body as far as it has arrived; `None` until the headers of the final reply
/// are complete.
pub(super) fn parse(mut data: &[u8]) -> Option<(Head, &[u8], bool)> {
    loop {
        let end = find(data, b"\r\n\r\n")? + 4;
        let head = String::from_utf8_lossy(data.get(..end)?).to_ascii_lowercase();
        let body = data.get(end..)?;
        let mut lines = head.split("\r\n");
        let mut first = lines.next()?.split_ascii_whitespace();
        let version = first.next()?.strip_prefix("http/")?;
        let status: u16 = first.next()?.parse().ok()?;
        // interim replies precede the real one
        if (100..200).contains(&status) {
            data = body;
            continue;
        }
        let mut length = None;
        let mut is_chunked = false;
        let mut keep = version != "1.0";
        for (name, value) in lines.filter_map(|line| line.split_once(':')) {
            let value = value.trim();
            match name {
                "content-length" => length = value.parse::<usize>().ok(),
                "transfer-encoding" => is_chunked = value.contains("chunked"),
                "connection" => keep = value != "close" && (keep || value == "keep-alive"),
                _ => {}
            }
        }
        let expected = match (status, is_chunked, length) {
            (204 | 304, ..) => Some(0),
            (_, true, _) => chunked(body),
            (_, false, Some(length)) => Some(length),
            // the body ends when the connection does, which is not worth waiting for; of an error, wait for its start
            (_, false, None) => {
                let head = Head {
                    status,
                    reusable: false,
                    complete: status < 400 || !body.is_empty(),
                };
                return Some((head, body, false));
            }
        };
        let complete = expected.is_some_and(|length| body.len() >= length);
        let head = Head {
            status,
            reusable: keep && expected == Some(body.len()),
            complete,
        };
        return Some((head, body, is_chunked));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(status: u16, reusable: bool, complete: bool) -> Option<Head> {
        Some(Head {
            status,
            reusable,
            complete,
        })
    }

    #[test]
    fn an_excerpt_is_one_short_line() {
        assert_eq!(excerpt(b" bad\nkey\r\n", false), "bad key");
        assert_eq!(excerpt(b"3\r\nbad\r\n0\r\n\r\n", true), "bad");
        assert_eq!(excerpt(&b"x".repeat(1000), false).len(), EXCERPT);
    }

    #[test]
    fn a_reply_ends_where_its_headers_say() {
        let cases: [(&str, Option<Head>); 9] = [
            ("HTTP/1.1 204 No Content\r\n\r\n", head(204, true, true)),
            ("HTTP/1.1 200 OK\r\nContent-Le", None),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\no",
                head(200, false, false),
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
                head(200, true, true),
            ),
            (
                "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 500 No\r\nContent-Length: 0\r\n\r\n",
                head(500, true, true),
            ),
            (
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n",
                head(200, true, true),
            ),
            (
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n",
                head(200, false, false),
            ),
            (
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                head(200, false, true),
            ),
            ("HTTP/1.0 200 OK\r\n\r\n", head(200, false, true)),
        ];
        for (text, expected) in cases {
            let head = parse(text.as_bytes()).map(|(head, ..)| head);
            assert_eq!(head, expected, "{text:?}");
        }
    }
}
