// SPDX-License-Identifier: GPL-3.0-or-later
//! The lines that `tail` adds when it follows several files: `==> name <==` before the lines of another file, with
//! an empty line before it, except at the very start and after a file whose last line has no newline yet.

use std::collections::HashSet;

/// Names are remembered to know a header without an empty line. A log can make up names, so there is an end to it.
const MOST_NAMES: usize = 1024;

pub struct Tail {
    current: Vec<u8>,
    /// An empty line, or the start of the input, is right before.
    header_expected: bool,
    seen: HashSet<Vec<u8>>,
}

/// The name in a line that is exactly a header, or a header with something after it.
fn header(line: &[u8]) -> Option<(&[u8], bool)> {
    let rest = line.strip_prefix(b"==> ")?;
    let end = memchr::memmem::find(rest, b" <==")?;
    let name = rest.get(..end)?;
    let from = name.iter().position(|&c| c != b' ').unwrap_or(name.len());
    Some((name.get(from..)?, end + b" <==".len() == rest.len()))
}

impl Tail {
    pub fn new() -> Self {
        Self {
            current: Vec::new(),
            header_expected: true,
            seen: HashSet::new(),
        }
    }

    /// The file of the lines, empty when `tail` has not said one.
    pub fn file_name(&self) -> &[u8] {
        &self.current
    }

    /// Whether the line belongs to `tail` and not to the log.
    pub fn takes(&mut self, line: &[u8]) -> bool {
        if line.is_empty() {
            self.header_expected = true;
            return true;
        }
        if let Some((name, whole_line)) = header(line)
            && (self.header_expected || (whole_line && self.seen.contains(name)))
        {
            self.current.clear();
            self.current.extend_from_slice(name);
            if self.seen.len() < MOST_NAMES && !self.seen.contains(name) {
                self.seen.insert(name.to_vec());
            }
            self.header_expected = true;
            return true;
        }
        self.header_expected = false;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The log lines among `lines`, each with the file it is said to be from.
    fn follow(lines: &[&str]) -> Vec<(String, String)> {
        let mut tail = Tail::new();
        let mut entries = Vec::new();
        for &line in lines {
            if !tail.takes(line.as_bytes()) {
                let file = String::from_utf8_lossy(tail.file_name()).into_owned();
                entries.push((file, line.to_owned()));
            }
        }
        entries
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected
            .iter()
            .map(|(file, line)| ((*file).to_owned(), (*line).to_owned()))
            .collect()
    }

    #[test]
    fn headers_at_the_start_and_after_empty_lines() {
        let lines = ["==> a <==", "1", "", "==>  b <==", "2"];
        assert_eq!(follow(&lines), pairs(&[("a", "1"), ("b", "2")]));
    }

    #[test]
    fn a_header_right_after_a_line_only_for_a_file_already_named() {
        // `tail` writes no empty line after a line that has no newline yet
        let lines = [
            "==> a <==",
            "1",
            "",
            "==> b <==",
            "2",
            "==> a <==",
            "3",
            "==> c <==",
            "==> b <== more",
        ];
        assert_eq!(
            follow(&lines),
            pairs(&[
                ("a", "1"),
                ("b", "2"),
                ("a", "3"),
                ("a", "==> c <=="),
                ("a", "==> b <== more"),
            ])
        );
    }
}
