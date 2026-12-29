// SPDX-License-Identifier: GPL-3.0-or-later
//! Sends the same requests to two daemons and compares what they mean: the status, the content type, and the parsed
//! JSON or the text. What changes from one moment to the next is masked: only its type is compared.
//!
//! ```text
//! compare [--mask key-or-/path]... [--token bearer] http://127.0.0.1:19999 http://127.0.0.1:29999 < requests
//! ```
//!
//! Each line of the input is `/path?query`, or `METHOD /path?query body`. A mask is a key, wherever it is, or the path
//! of a value as this program prints it, with `*` for any part. The exit code is 1 when something differs.

use std::error::Error;
use std::io::{BufRead, Read, Write};
use std::net::TcpStream;
use std::process::ExitCode;
use std::time::Duration;

use serde_json::Value;

/// Keys whose values are times, durations, random, or counters that move.
const MASKS: &[&str] = &[
    "now",
    "now_ut",
    "started_ut",
    "finished_ut",
    "age_ut",
    "since",
    "next_check",
    "nonce",
    "token",
    "expiration",
    "expires",
    "timings",
    "prep_ms",
    "query_ms",
    "output_ms",
    "total_ms",
    "cloud_ms",
    "receivers",
    "/versions/*",
    "/db/last_entry",
    "/view/title",
    "last_entry",
    "last_entry_t",
    "last_time_s",
];
const MAX_ANSWER: u64 = 256 * 1024 * 1024;
const MAX_SHOWN: usize = 40;

struct Answer {
    code: u16,
    content_type: String,
    body: Vec<u8>,
}

fn fetch(
    base: &str,
    method: &str,
    path: &str,
    body: &str,
    token: &str,
) -> Result<Answer, Box<dyn Error>> {
    let address = base.trim_start_matches("http://").trim_end_matches('/');
    let mut socket = TcpStream::connect(address)?;
    socket.set_read_timeout(Some(Duration::from_secs(20)))?;
    let auth = if token.is_empty() {
        String::new()
    } else {
        format!("Authorization: Bearer {token}\r\n")
    };
    let length = if body.is_empty() {
        String::new()
    } else {
        format!("Content-Length: {}\r\n", body.len())
    };
    // in one write: a server may close with an error while the rest is on its way
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n{auth}{length}\r\n{body}"
    );
    socket.write_all(request.as_bytes())?;
    let mut raw = Vec::new();
    socket.take(MAX_ANSWER).read_to_end(&mut raw)?;
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("the answer has no end of headers")?;
    let (head, body) = raw.split_at(end);
    let head = String::from_utf8_lossy(head);
    let code = head
        .split(' ')
        .nth(1)
        .ok_or("the answer has no status")?
        .parse()?;
    let header = |name: &str| {
        head.lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim().to_string())
    };
    let mut body = body.get(4..).unwrap_or_default().to_vec();
    if header("Transfer-Encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        body = unchunk(&body).ok_or("the chunks are broken")?;
    }
    Ok(Answer {
        code,
        content_type: header("Content-Type").unwrap_or_default(),
        body,
    })
}

fn unchunk(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let end = data.windows(2).position(|w| w == b"\r\n")?;
        let size = std::str::from_utf8(data.get(..end)?).ok()?;
        let size = usize::from_str_radix(size.split(';').next()?.trim(), 16).ok()?;
        let start = end + 2;
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(data.get(start..start.checked_add(size)?)?);
        data = data.get(start + size + 2..)?;
    }
}

fn masked(path: &str, masks: &[String]) -> bool {
    let key = path.rsplit('/').next().unwrap_or_default();
    masks.iter().any(|mask| {
        if !mask.starts_with('/') {
            return mask == key;
        }
        let (mut a, mut b) = (mask.split('/'), path.split('/'));
        loop {
            match (a.next(), b.next()) {
                (None, None) => return true,
                (Some(a), Some(b)) if a == "*" || a == b => {}
                _ => return false,
            }
        }
    })
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * a.abs().max(b.abs()).max(1.0)
}

fn shown(value: &Value) -> String {
    let mut text: String = value.to_string().chars().take(100).collect();
    if text.chars().count() == 100 {
        text.push_str("...");
    }
    text
}

fn diff(path: &str, a: &Value, b: &Value, masks: &[String], out: &mut Vec<String>) {
    if masked(path, masks) {
        if kind(a) != kind(b) {
            out.push(format!("{path}: {} | {}", kind(a), kind(b)));
        }
        return;
    }
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for (key, a) in x {
                let path = format!("{path}/{key}");
                match y.get(key) {
                    Some(b) => diff(&path, a, b, masks, out),
                    None => out.push(format!("{path}: {} | missing", shown(a))),
                }
            }
            for (key, b) in y.iter().filter(|(key, _)| !x.contains_key(*key)) {
                out.push(format!("{path}/{key}: missing | {}", shown(b)));
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                out.push(format!("{path}: {} items | {} items", x.len(), y.len()));
            }
            for (i, (a, b)) in x.iter().zip(y).enumerate() {
                diff(&format!("{path}/{i}"), a, b, masks, out);
            }
        }
        (Value::Number(x), Value::Number(y))
            if x == y || x.as_f64().zip(y.as_f64()).is_some_and(|(x, y)| close(x, y)) => {}
        _ if a == b => {}
        _ => out.push(format!("{path}: {} | {}", shown(a), shown(b))),
    }
}

/// Two lines from a little before the point where they part.
fn difference(a: Option<&str>, b: Option<&str>) -> String {
    let same = a
        .unwrap_or_default()
        .chars()
        .zip(b.unwrap_or_default().chars())
        .take_while(|(a, b)| a == b)
        .count();
    let part = |line: Option<&str>| match line {
        Some(line) => line
            .chars()
            .skip(same.saturating_sub(20))
            .take(80)
            .collect(),
        None => "missing".to_string(),
    };
    format!("{} | {}", part(a), part(b))
}

fn compare(a: &Answer, b: &Answer, masks: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    if a.code != b.code {
        out.push(format!("status: {} | {}", a.code, b.code));
    }
    if !a.content_type.eq_ignore_ascii_case(&b.content_type) {
        out.push(format!(
            "content type: {} | {}",
            a.content_type, b.content_type
        ));
    }
    let json = |answer: &Answer| serde_json::from_slice::<Value>(&answer.body);
    match (json(a), json(b)) {
        (Ok(x), Ok(y)) => diff("", &x, &y, masks, &mut out),
        (Ok(_), Err(e)) => out.push(format!("the second is not JSON: {e}")),
        (Err(e), Ok(_)) => out.push(format!("the first is not JSON: {e}")),
        (Err(_), Err(_)) => {
            let (x, y) = (
                String::from_utf8_lossy(&a.body),
                String::from_utf8_lossy(&b.body),
            );
            let (mut x, mut y) = (x.lines(), y.lines());
            let mut number = 0;
            loop {
                number += 1;
                match (x.next(), y.next()) {
                    (None, None) => break,
                    (x, y) if x == y => {}
                    (x, y) => out.push(format!("line {number}: {}", difference(x, y))),
                }
            }
        }
    }
    out
}

fn main() -> Result<ExitCode, Box<dyn Error>> {
    let mut masks: Vec<String> = MASKS.iter().map(|m| m.to_string()).collect();
    let mut token = String::new();
    let mut bases = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mask" => masks.push(args.next().ok_or("--mask needs a value")?),
            "--token" => token = args.next().ok_or("--token needs a value")?,
            _ => bases.push(arg),
        }
    }
    let [first, second] = bases.as_slice() else {
        return Err("give the addresses of two daemons".into());
    };

    let (mut same, mut different) = (0, 0);
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (method, path, body) = if line.starts_with('/') {
            ("GET", line, "")
        } else {
            let mut parts = line.splitn(3, ' ');
            let method = parts.next().unwrap_or_default();
            (
                method,
                parts.next().ok_or("a line has no path")?,
                parts.next().unwrap_or_default(),
            )
        };
        let answers = [first, second].map(|base| fetch(base, method, path, body, &token));
        let differences = match &answers {
            [Ok(a), Ok(b)] => compare(a, b, &masks),
            [a, b] => {
                let outcome = |r: &Result<Answer, _>| match r {
                    Ok(answer) => answer.code.to_string(),
                    Err(e) => format!("no answer: {e}"),
                };
                vec![format!("{} | {}", outcome(a), outcome(b))]
            }
        };
        if differences.is_empty() {
            same += 1;
            println!("same    {line}");
            continue;
        }
        different += 1;
        println!("DIFFERS {line}");
        for difference in differences.iter().take(MAX_SHOWN) {
            println!("        {difference}");
        }
        if differences.len() > MAX_SHOWN {
            println!("        and {} more", differences.len() - MAX_SHOWN);
        }
    }
    println!("{same} same, {different} different");
    Ok(ExitCode::from(u8::from(different > 0)))
}
