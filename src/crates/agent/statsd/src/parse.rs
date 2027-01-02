// SPDX-License-Identifier: GPL-3.0-or-later
//! The line format `name:value|type|@rate|#tag:v,tag2=v` (`statsd_process()`), with what senders add to it: several
//! lines in a packet, CR LF, `=` for `:`, a bare name, and fields that only other servers understand.

/// One line, its fields without the surrounding blanks. A missing field is empty.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Line<'a> {
    pub name: &'a [u8],
    pub value: &'a [u8],
    pub kind: &'a [u8],
    pub sampling: &'a [u8],
    pub tags: &'a [u8],
}

/// The end of the field that starts at `from`: the first of `stops`, CR, LF, or the end.
fn skip_to(s: &[u8], from: usize, stops: &[u8]) -> usize {
    let rest = s.get(from..).unwrap_or_default();
    from + rest
        .iter()
        .position(|c| *c == b'\r' || *c == b'\n' || stops.contains(c))
        .unwrap_or(rest.len())
}

fn trim(mut s: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = s {
        s = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = s {
        s = rest;
    }
    s
}

fn field(s: &[u8], from: usize, to: usize) -> &[u8] {
    trim(s.get(from..to).unwrap_or_default())
}

const FIELD_STARTS: &[u8] = b"|@#";

/// The lines of a packet, or of the complete lines of a stream. Like C, it stops at a NUL.
pub fn lines(data: &[u8]) -> impl Iterator<Item = Line<'_>> {
    let end = data.iter().position(|&c| c == 0).unwrap_or(data.len());
    let s = data.get(..end).unwrap_or_default();
    let mut at = 0;

    std::iter::from_fn(move || {
        while at < s.len() {
            let start = at;
            let mut i = skip_to(s, start, b":=|");
            if i == start {
                i += 1;
                while matches!(s.get(i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                    i += 1;
                }
                at = i;
                continue;
            }
            let mut line = Line {
                name: field(s, start, i),
                ..Line::default()
            };
            if matches!(s.get(i), Some(b':' | b'=')) {
                let from = i + 1;
                i = skip_to(s, from, FIELD_STARTS);
                line.value = field(s, from, i);
            }
            if s.get(i) == Some(&b'|') {
                let from = i + 1;
                i = skip_to(s, from, FIELD_STARTS);
                line.kind = field(s, from, i);
            }
            while let Some(&c) = s.get(i).filter(|c| FIELD_STARTS.contains(c)) {
                // the marker of a field may follow its separator or replace it
                let mark = match (c, s.get(i + 1)) {
                    (b'|', Some(&next @ (b'@' | b'#'))) => {
                        i += 1;
                        next
                    }
                    _ => c,
                };
                let from = i + 1;
                i = skip_to(s, from, FIELD_STARTS);
                match mark {
                    b'@' => line.sampling = field(s, from, i),
                    b'#' => line.tags = field(s, from, i),
                    _ => {}
                }
            }
            while s.get(i).is_some_and(|&c| c != b'\n') {
                i += 1;
            }
            while matches!(s.get(i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                i += 1;
            }
            at = i;
            return Some(line);
        }
        None
    })
}

/// The `key:value` pairs of a tags field that have both.
pub fn tags(field_text: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let s = field_text;
    let mut at = 0;

    std::iter::from_fn(move || {
        while at < s.len() {
            let start = at;
            let mut i = skip_to(s, start, b":=,");
            if i == start {
                i += 1;
                while matches!(s.get(i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                    i += 1;
                }
                at = i;
                continue;
            }
            let key = field(s, start, i);
            let mut value: &[u8] = &[];
            if matches!(s.get(i), Some(b':' | b'=')) {
                let from = i + 1;
                i = skip_to(s, from, b",");
                value = field(s, from, i);
            }
            if s.get(i) == Some(&b',') {
                i += 1;
            }
            at = i;
            if !key.is_empty() && !value.is_empty() {
                return Some((key, value));
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(data: &str) -> Vec<[&str; 5]> {
        let text = |b| std::str::from_utf8(b).unwrap();
        lines(data.as_bytes())
            .map(|l| {
                [
                    text(l.name),
                    text(l.value),
                    text(l.kind),
                    text(l.sampling),
                    text(l.tags),
                ]
            })
            .collect()
    }

    #[test]
    fn every_form_of_a_line_is_read() {
        assert_eq!(all("a:1|c"), [["a", "1", "c", "", ""]]);
        assert_eq!(all("a"), [["a", "", "", "", ""]]);
        assert_eq!(all(" a = 1 | ms "), [["a", "1", "ms", "", ""]]);
        assert_eq!(all("a|c"), [["a", "", "c", "", ""]]);
        assert_eq!(all("a:1|c|@0.1|#x:y"), [["a", "1", "c", "0.1", "x:y"]]);
        assert_eq!(all("a:1|c|#x:y|@0.1"), [["a", "1", "c", "0.1", "x:y"]]);
        assert_eq!(all("a:1|c@0.1#x:y"), [["a", "1", "c", "0.1", "x:y"]]);
        // DogStatsD extensions are skipped
        assert_eq!(all("a:1|c|c:abc|T123|#t"), [["a", "1", "c", "", "t"]]);
        assert_eq!(
            all("a:1|c\r\nb:2|g\n\n\n  c:3|s"),
            [
                ["a", "1", "c", "", ""],
                ["b", "2", "g", "", ""],
                ["c", "3", "s", "", ""]
            ]
        );
        assert_eq!(
            all(":|x\nb:1"),
            [["x", "", "", "", ""], ["b", "1", "", "", ""]]
        );
        assert_eq!(all("a:1\0b:2"), [["a", "1", "", "", ""]]);
        assert_eq!(all("a:1|c|@").len(), 1);
        assert_eq!(all("a:1|c|#").len(), 1);
    }

    #[test]
    fn a_tag_without_a_name_or_a_value_is_left_out() {
        let pairs: Vec<_> = tags(b"env, units=a b , name:x,:y, family:").collect();
        assert_eq!(
            pairs,
            [(&b"units"[..], &b"a b"[..]), (&b"name"[..], &b"x"[..])]
        );
    }
}
