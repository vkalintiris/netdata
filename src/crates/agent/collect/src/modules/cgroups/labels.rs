// SPDX-License-Identifier: GPL-3.0-or-later
//! The record that the helper of names prints: `name key="value",key2="value2"`.

use nd_text::sanitize;

use crate::Label;

const NAME_MAX: usize = 200;
const VALUE_MAX: usize = 800;

/// What the helper said about a cgroup.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Resolved {
    pub name: String,
    pub labels: Vec<Label>,
    /// `netdata.cloud/ignore`: it is not monitored.
    pub ignored: bool,
}

/// Sets a label, sanitized as the labels of charts are; the last value of a name counts.
pub(super) fn set(labels: &mut Vec<Label>, name: &str, value: &str, kubernetes: bool) {
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    let name = text(sanitize::label_name(name, NAME_MAX));
    if name.is_empty() {
        return;
    }
    let value = text(sanitize::label_value(value, VALUE_MAX));
    let label = Label {
        name,
        value,
        kubernetes,
    };
    match labels.iter_mut().find(|known| known.name == label.name) {
        Some(known) => *known = label,
        None => labels.push(label),
    }
}

/// The pairs, split at the commas that are not between quotes.
fn pairs(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        text = text.trim_start_matches(|c: char| c == ',' || c.is_ascii_whitespace());
        if text.is_empty() {
            return None;
        }
        let (mut quote, mut escaped) = (None, false);
        let end = text.char_indices().find(|&(_, c)| {
            match quote {
                Some(_) if escaped => escaped = false,
                Some(_) if c == '\\' => escaped = true,
                Some(open) if c == open => quote = None,
                Some(_) => {}
                None if c == '"' || c == '\'' => quote = Some(c),
                None => return c == ',',
            }
            false
        });
        let (pair, rest) = match end {
            Some((at, _)) => (text.get(..at)?, text.get(at + 1..)?),
            None => (text, ""),
        };
        text = rest;
        Some(pair)
    })
}

/// One part of `name=value` or `name:value`: quotes go, and a backslash between them keeps the next byte.
fn part<'a>(text: &'a [u8], ends: &[u8], max: usize) -> (Vec<u8>, &'a [u8]) {
    let mut out = Vec::new();
    let mut quote = None;
    let mut rest = text;
    for _ in 0..max {
        let Some((&c, after)) = rest.split_first() else {
            break;
        };
        match quote {
            None if c == b'"' || c == b'\'' => quote = Some(c),
            Some(open) if c == open => quote = None,
            Some(_) if c == b'\\' && !after.is_empty() => {
                let Some((&kept, after)) = after.split_first() else {
                    break;
                };
                out.push(kept);
                rest = after;
                continue;
            }
            None if ends.contains(&c) => break,
            _ => out.push(c),
        }
        rest = after;
    }
    (out, rest.get(1..).unwrap_or_default())
}

fn set_pair(labels: &mut Vec<Label>, pair: &str) {
    let (name, rest) = part(pair.as_bytes(), b"=:", NAME_MAX);
    let (value, _) = part(rest, b"", VALUE_MAX);
    set(
        labels,
        &String::from_utf8_lossy(&name),
        &String::from_utf8_lossy(&value),
        true,
    );
}

/// None when there is no name. Labels with the prefixes of Netdata control the cgroup and are not labels, except the other
/// annotations of Kubernetes.
pub(super) fn parse(record: &str) -> Option<Resolved> {
    let record = record.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b');
    if record.is_empty() {
        return None;
    }
    let (name, rest) = record.split_once(' ').unwrap_or((record, ""));
    let mut resolved = Resolved {
        name: name.to_owned(),
        ..Resolved::default()
    };
    for pair in pairs(rest) {
        let kubernetes = pair.strip_prefix("k8s_netdata.cloud/");
        let Some(key) = kubernetes.or_else(|| pair.strip_prefix("netdata.cloud/")) else {
            set_pair(&mut resolved.labels, pair);
            continue;
        };
        if let Some(name) = key.strip_prefix("cgroup.name=") {
            let quoted = name.strip_prefix('"').and_then(|n| n.strip_suffix('"'));
            let name = quoted.unwrap_or(name);
            if !name.is_empty() {
                resolved.name = name.to_owned();
            }
        } else if let Some(value) = key.strip_prefix("ignore=") {
            resolved.ignored =
                value.eq_ignore_ascii_case("\"true\"") || value.eq_ignore_ascii_case("\"yes\"");
        } else if kubernetes.is_some() {
            set_pair(&mut resolved.labels, pair);
        }
    }
    Some(resolved)
}
