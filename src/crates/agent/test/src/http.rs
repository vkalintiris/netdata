// SPDX-License-Identifier: GPL-3.0-or-later
use std::io::BufRead;

/// An HTTP request as a pretended server gets it.
#[derive(Debug)]
pub struct HttpRequest {
    /// The first line and the headers, with the empty line that ends them.
    pub head: String,
    pub body: Vec<u8>,
}

impl HttpRequest {
    /// The next request of this client, whose body has a `Content-Length`. `None` when it hung up.
    pub fn read(client: &mut impl BufRead) -> Option<Self> {
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            if client.read_line(&mut head).unwrap_or(0) == 0 {
                return None;
            }
        }
        let length = head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().expect("a length"))
        });
        let mut body = vec![0; length.unwrap_or(0)];
        client.read_exact(&mut body).ok()?;
        Some(Self { head, body })
    }
}
