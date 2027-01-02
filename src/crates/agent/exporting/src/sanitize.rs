// SPDX-License-Identifier: GPL-3.0-or-later
//! What each receiver cannot take in a name, and what replaces it. Lengths are in bytes, as in C.

/// `RRD_ID_LENGTH_MAX`
const ID_MAX: usize = 1200;
/// `PROMETHEUS_ELEMENT_MAX`
const ELEMENT_MAX: usize = 256;

fn cut(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(max)]
}

/// Chart and dimension names of Graphite and OpenTSDB: every byte that is not an ASCII letter, digit or dot.
pub(crate) fn dotted_name(name: &str) -> String {
    name.bytes()
        .take(ID_MAX)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == b'.' {
                char::from(c)
            } else {
                '_'
            }
        })
        .collect()
}

fn is_space(c: char) -> bool {
    // the information separators count as white space to receivers written in Python
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Replaces each byte of the refused characters, so that the length stays.
fn replace_bytes(text: &str, refused: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if refused(c) {
            out.extend(std::iter::repeat_n('_', c.len_utf8()));
        } else {
            out.push(c);
        }
    }
    out
}

/// Prefix and hostname of a Graphite path.
pub(crate) fn graphite_path(text: &str) -> String {
    replace_bytes(text, |c| c == ';' || is_space(c))
}

/// Label values of Graphite tags.
pub(crate) fn graphite_value(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r' | ';' | '~' => '_',
            c => c,
        })
        .collect()
}

/// Prefix and hostname of an OpenTSDB telnet record.
pub(crate) fn opentsdb_metadata(text: &str) -> String {
    replace_bytes(text, |c| c.is_control() || is_space(c))
}

/// OpenTSDB tag values.
pub(crate) fn opentsdb_value(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-./".contains(c) || !c.is_ascii() {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Label values of the JSON connector, as the C daemon writes them: already escaped, and `_` for each byte above
/// 0x7F.
pub(crate) fn json_value(text: &str) -> String {
    let max = 2 * (text.len() + 1);
    String::from_utf8_lossy(&nd_text::sanitize::json_string(text, max)).into_owned()
}

/// A Prometheus metric or label name.
pub(crate) fn prometheus_name(text: &str) -> String {
    let name = nd_text::sanitize::prometheus_label_name(text, ELEMENT_MAX + 1);
    // the bytes become the string without a copy, as they almost always can
    String::from_utf8(name).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// The name of a label that comes from the data. One that starts with a digit, which C sends as it is, makes a receiver
/// reject everything.
pub(crate) fn prometheus_label(text: &str) -> String {
    let name = prometheus_name(text);
    match name.bytes().next() {
        Some(first) if first.is_ascii_digit() => format!("_{name}"),
        _ => name,
    }
}

/// A Prometheus label value: only cut, as values are already clean.
pub(crate) fn prometheus_value(text: &str) -> &str {
    cut(text, ELEMENT_MAX)
}

/// The names of units before 1.12, for `oldunits`.
const OLD_UNITS: [(&str, &str); 11] = [
    ("KiB/s", "kilobytes/s"),
    ("MiB/s", "MB/s"),
    ("GiB/s", "GB/s"),
    ("KiB", "KB"),
    ("MiB", "MB"),
    ("GiB", "GB"),
    ("inodes", "Inodes"),
    ("percentage", "percent"),
    ("faults/s", "page faults/s"),
    ("KiB/operation", "kilobytes per operation"),
    ("milliseconds/operation", "ms per operation"),
];

/// The part of a metric name that carries the units, with its leading `_`.
pub(crate) fn prometheus_units(units: &str, old: bool) -> String {
    let units = OLD_UNITS
        .iter()
        .find(|(new, _)| old && *new == units)
        .map_or(units, |(_, old)| *old);
    if units == "%" {
        return "_percent".to_string();
    }
    let mut out: String = std::iter::once('_')
        .chain(units.bytes().take(ELEMENT_MAX - 1).map(|c| {
            if c.is_ascii_alphanumeric() {
                char::from(c)
            } else {
                '_'
            }
        }))
        .collect();
    if units.len() > 2 && units.len() < ELEMENT_MAX && units.ends_with("/s") {
        out.truncate(out.len() - 2);
        out.push_str("_persec");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_become_suffixes_as_in_c() {
        // worked out from prometheus_units_copy(); the common units are also in the fixtures of `tests`
        for (units, old, expected) in [
            ("percentage", false, "_percentage"),
            ("percentage", true, "_percent"),
            ("%", false, "_percent"),
            ("KiB/s", false, "_KiB_persec"),
            ("KiB/s", true, "_kilobytes_persec"),
            ("/s", false, "__s"),
            ("", false, "_"),
            ("°C", false, "___C"),
        ] {
            assert_eq!(prometheus_units(units, old), expected, "{units}");
        }
    }

    #[test]
    fn names_and_values_keep_what_their_format_allows() {
        assert_eq!(dotted_name("a.b c-é"), "a.b_c___");
        assert_eq!(
            graphite_path("h;o st\u{a0}~\u{1c}é\u{1}"),
            "h_o_st__~_é\u{1}"
        );
        assert_eq!(opentsdb_metadata("a:=;\u{1}\u{9b}b"), "a:=;___b");
        assert_eq!(opentsdb_value("a b:é/-._"), "a_b_é/-._");
        assert_eq!(graphite_value("a b;c~é"), "a_b_c_é");
        assert_eq!(json_value("a\"b\\é\u{1}"), "a\\\"b\\\\___");
        assert_eq!(prometheus_name("system.cpu user"), "system_cpu_user");
        assert_eq!(prometheus_label("9 x"), "_9_x");
    }
}
