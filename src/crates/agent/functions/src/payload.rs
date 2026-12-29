// SPDX-License-Identifier: GPL-3.0-or-later
//! The check of a call's payload. It travels inside the line protocol of plugins and children, so it must not be
//! able to end its own frame or to look like a command.

use serde::de::IgnoredAny;

const MAX_DEPTH: usize = 256;
const END_MARKER: &[u8] = b"FUNCTION_PAYLOAD_END";
/// Plugins unquote words, so a payload line that starts with one of these can be read as a command.
const QUOTED_KEYWORDS: [&[u8]; 5] = [
    b"\"FUNCTION\"",
    b"\"FUNCTION_PAYLOAD\"",
    b"\"FUNCTION_CANCEL\"",
    b"\"FUNCTION_PROGRESS\"",
    b"\"QUIT\"",
];

/// An empty payload is no payload, and passes. Any other must be one JSON document; the error says why it is not.
pub fn validate_payload(payload: &[u8]) -> Result<(), String> {
    if payload.is_empty() {
        return Ok(());
    }
    // serde_json skips over a document without recursion, so the depth is bounded here
    if too_deep(payload) {
        return Err("invalid JSON: too deeply nested".into());
    }
    serde_json::from_slice::<IgnoredAny>(payload).map_err(|e| format!("invalid JSON: {e}"))?;

    if payload.windows(END_MARKER.len()).any(|w| w == END_MARKER) {
        return Err("the payload contains the plugins.d payload end marker".into());
    }
    let quoted = payload.split(|&c| c == b'\n').any(|line| {
        let line = line.trim_ascii_start();
        QUOTED_KEYWORDS.iter().any(|k| line.starts_with(k))
    });
    if quoted {
        return Err("the payload has a line starting with a quoted plugins.d keyword".into());
    }
    Ok(())
}

fn too_deep(payload: &[u8]) -> bool {
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for &c in payload {
        if in_string {
            in_string = escaped || c != b'"';
            escaped = !escaped && c == b'\\';
            continue;
        }
        match c {
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth > MAX_DEPTH {
            return true;
        }
    }
    false
}
