// SPDX-License-Identifier: GPL-3.0-or-later
//! The address of a request as logs may have it.

use std::ops::Range;

/// The key of a session or a child, the token of a claim, the key of MCP.
const SECRETS: [&str; 3] = ["key", "token", "api_key"];
/// In the registry this is the id of a person, which is all one needs to become that person.
const PERSON: &str = "to";
const MASK: &str = "XXX";

/// The byte at `at`, and how many bytes of the address it takes: a separator may be encoded, as the whole address is
/// decoded before it is split.
fn byte(url: &[u8], at: usize) -> Option<(u8, usize)> {
    let hex = |at: usize| char::from(*url.get(at)?).to_digit(16);
    let first = *url.get(at)?;
    if first == b'%'
        && let Some((high, low)) = hex(at + 1).zip(hex(at + 2))
        && let Ok(decoded) = u8::try_from(high * 16 + low)
    {
        return Some((decoded, 3));
    }
    Some((first, 1))
}

fn is_secret(name: &[u8], is_registry: bool) -> bool {
    let is = |secret: &str| name.eq_ignore_ascii_case(secret.as_bytes());
    // MCP finds its key behind any other name too
    SECRETS.into_iter().any(is)
        || name.to_ascii_lowercase().ends_with(b"api_key")
        || is_registry && is(PERSON)
}

/// Where the values are that nobody may see.
fn secrets(url: &[u8]) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut is_registry = false;
    let mut name = Vec::new();
    // of the value that is being read, when it is secret
    let mut secret = None;
    let mut is_name = true;
    let mut at = 0;
    while let Some((c, length)) = byte(url, at) {
        match c {
            // inside a value only `&` ends it
            b'?' | b'&' if c == b'&' || secret.is_none() => {
                found.extend(secret.take().map(|start| start..at));
                is_registry |= name.ends_with(b"/registry");
                name.clear();
                is_name = true;
            }
            // those before a name do not count
            b'=' if is_name && !name.is_empty() => {
                is_name = false;
                secret = is_secret(&name, is_registry).then_some(at + length);
            }
            b'=' => {}
            c if is_name => name.push(c),
            _ => {}
        }
        at += length;
    }
    found.extend(secret.map(|start| start..url.len()));
    found
}

/// `url` as it was received, with the values masked that let somebody in.
pub(crate) fn without_secrets(url: &[u8]) -> String {
    let mut out = String::new();
    let mut from = 0;
    for Range { start, end } in secrets(url) {
        out.push_str(&String::from_utf8_lossy(
            url.get(from..start).unwrap_or_default(),
        ));
        if start < end {
            out.push_str(MASK);
        }
        from = end;
    }
    out.push_str(&String::from_utf8_lossy(
        url.get(from..).unwrap_or_default(),
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::without_secrets;

    #[test]
    fn secrets_are_masked_and_the_rest_stays() {
        for (url, wanted) in [
            (
                "/api/v3/claim?key=s1&token=s2&rooms=r&url=https://x",
                "/api/v3/claim?key=XXX&token=XXX&rooms=r&url=https://x",
            ),
            (
                "/api/v3/claim?rooms=r&token=s=1",
                "/api/v3/claim?rooms=r&token=XXX",
            ),
            ("/claim?token=s?1&a=b", "/claim?token=XXX&a=b"),
            ("/mcp?api_key=s1", "/mcp?api_key=XXX"),
            ("/mcp?xapi_key=s1&a=b", "/mcp?xapi_key=XXX&a=b"),
            // the address of a stream
            ("key=s1&hostname=h", "key=XXX&hostname=h"),
            // encoded names and separators
            ("/claim%3Fk%65y%3ds1%26a=b", "/claim%3Fk%65y%3dXXX%26a=b"),
            ("/claim?a=b%26token=s1", "/claim?a=b%26token=XXX"),
            ("/claim?=KEY=s1", "/claim?=KEY=XXX"),
            // nothing to hide
            ("/claim?key=&token", "/claim?key=&token"),
            (
                "/api/v3/data?chart_label_key=a&to=5&x=%zz%",
                "/api/v3/data?chart_label_key=a&to=5&x=%zz%",
            ),
            (
                "/api/v1/registry?action=switch&to=s1&machine=m",
                "/api/v1/registry?action=switch&to=XXX&machine=m",
            ),
            ("", ""),
        ] {
            assert_eq!(without_secrets(url.as_bytes()), wanted);
        }
    }
}
