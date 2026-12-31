// SPDX-License-Identifier: GPL-3.0-or-later

//! The little of HTTP/1.1 that IPP needs: one request, then its answer, on a connection that
//! may be kept.

use std::io::{self, BufRead, Read, Write};

/// Far above what a server with thousands of printers or jobs sends.
const MAX_BODY: u64 = 8 << 20;
const MAX_LINE: u64 = 16 << 10;
const MAX_HEADERS: usize = 100;

#[derive(Debug, Default)]
pub struct Response {
    pub status: u16,
    /// Names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn headers<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.headers
            .iter()
            .filter(move |(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// Whether the server closes the connection after this answer.
    pub fn closes(&self) -> bool {
        self.headers("connection")
            .any(|v| v.eq_ignore_ascii_case("close"))
    }
}

/// Sends a request line, the headers and the body in one write.
pub fn send(
    out: &mut impl Write,
    request_line: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<()> {
    let mut message = format!("{request_line} HTTP/1.1\r\n").into_bytes();
    for (name, value) in headers {
        // a value from a configuration file must not add lines
        let value: String = value.chars().filter(|c| !c.is_control()).collect();
        message.extend(format!("{name}: {value}\r\n").bytes());
    }
    message.extend(b"\r\n");
    message.extend(body);
    out.write_all(&message)?;
    out.flush()
}

/// Reads an answer up to the end of its headers. `100 Continue` is passed over.
fn read_head(input: &mut impl BufRead) -> io::Result<Response> {
    loop {
        let line = read_line(input)?;
        let status = line
            .strip_prefix("HTTP/")
            .and_then(|rest| rest.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .ok_or_else(|| invalid("not an HTTP answer"))?;
        let mut response = Response {
            status,
            ..Response::default()
        };
        loop {
            let line = read_line(input)?;
            if line.is_empty() {
                break;
            }
            if response.headers.len() == MAX_HEADERS {
                return Err(invalid("too many HTTP headers"));
            }
            if let Some((name, value)) = line.split_once(':') {
                response
                    .headers
                    .push((name.to_ascii_lowercase(), value.trim().to_string()));
            }
        }
        if response.status != 100 {
            return Ok(response);
        }
    }
}

/// Reads the answer to a request for another protocol and returns its status. `101 Switching
/// Protocols` has no body, and what follows it is not HTTP.
pub fn receive_switch(input: &mut impl BufRead) -> io::Result<u16> {
    Ok(read_head(input)?.status)
}

/// Reads an answer with its body.
pub fn receive(input: &mut impl BufRead) -> io::Result<Response> {
    let mut response = read_head(input)?;
    let chunked = response
        .headers("transfer-encoding")
        .any(|v| v.eq_ignore_ascii_case("chunked"));
    let length = response
        .headers("content-length")
        .next()
        .map(|v| v.parse::<u64>().map_err(|_| invalid("bad Content-Length")))
        .transpose()?;

    let mut body = Vec::new();
    if chunked {
        read_chunks(input, &mut body)?;
    } else if let Some(length) = length {
        read_exactly(input, length, &mut body)?;
    } else {
        input.take(MAX_BODY).read_to_end(&mut body)?;
        response.headers.push(("connection".into(), "close".into()));
    }
    response.body = body;
    Ok(response)
}

fn read_chunks(input: &mut impl BufRead, body: &mut Vec<u8>) -> io::Result<()> {
    loop {
        let line = read_line(input)?;
        let size = line.split(';').next().unwrap_or_default().trim();
        let size = u64::from_str_radix(size, 16).map_err(|_| invalid("bad chunk size"))?;
        if size == 0 {
            // the trailer ends with an empty line
            while !read_line(input)?.is_empty() {}
            return Ok(());
        }
        read_exactly(input, size, body)?;
        if !read_line(input)?.is_empty() {
            return Err(invalid("chunk longer than announced"));
        }
    }
}

fn read_exactly(input: &mut impl BufRead, length: u64, body: &mut Vec<u8>) -> io::Result<()> {
    if length > MAX_BODY.saturating_sub(body.len() as u64) {
        return Err(invalid("HTTP body too large"));
    }
    let read = input.take(length).read_to_end(body)?;
    if read as u64 != length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

fn read_line(input: &mut impl BufRead) -> io::Result<String> {
    let mut line = Vec::new();
    input.take(MAX_LINE).read_until(b'\n', &mut line)?;
    if line.pop() != Some(b'\n') {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_counted_and_chunked_bodies_from_one_connection() {
        let mut input: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n\
            HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nab\
            HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
            2\r\ncd\r\n1;x=y\r\ne\r\n0\r\n\r\n";
        let first = receive(&mut input).ok();
        assert_eq!(
            first.as_ref().map(|r| (r.status, r.closes())),
            Some((200, false))
        );
        assert_eq!(first.map(|r| r.body), Some(b"ab".to_vec()));
        let second = receive(&mut input).ok();
        assert_eq!(second.as_ref().map(Response::closes), Some(true));
        assert_eq!(second.map(|r| r.body), Some(b"cde".to_vec()));
    }

    #[test]
    fn a_short_body_is_an_error() {
        let mut input: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab";
        assert!(receive(&mut input).is_err());
    }
}
