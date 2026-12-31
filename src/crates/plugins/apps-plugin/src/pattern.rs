// SPDX-License-Identifier: GPL-3.0-or-later
//! The words of `apps_groups.conf` that name processes.
//!
//! `name` is the whole name, `name*` its beginning and `*name` its end. `*name*` is searched in the command line. A star
//! inside the word stands for any text. Upper and lower case are the same.

use memchr::memmem;
use nd_text::pattern::{PrefixMode, Separators, SimplePattern};
use rustc_hash::FxHashMap;

use crate::identity::Identity;

#[derive(Debug)]
enum Rule {
    Name(Box<[u8]>),
    Start(Box<[u8]>),
    End(Box<[u8]>),
    InCommandLine(Box<memmem::Finder<'static>>),
    /// With a star inside: on the name, or on the command line.
    Stars(SimplePattern),
    StarsInCommandLine(SimplePattern),
}

impl Rule {
    fn of(word: &str) -> Self {
        let word = word.trim();
        let (inner, start) = word
            .strip_suffix('*')
            .map_or((word, false), |inner| (inner, true));
        let (inner, end) = inner
            .strip_prefix('*')
            .map_or((inner, false), |inner| (inner, true));
        if inner.contains('*') {
            let pattern = SimplePattern::new(word, Separators::None, PrefixMode::Exact, false);
            return if start && end {
                Self::StarsInCommandLine(pattern)
            } else {
                Self::Stars(pattern)
            };
        }
        let text: Box<[u8]> = inner.to_ascii_lowercase().into_bytes().into();
        match (start, end) {
            (false, false) => Self::Name(text),
            (true, false) => Self::Start(text),
            (false, true) => Self::End(text),
            (true, true) => {
                let finder = memmem::Finder::new(&text).into_owned();
                Self::InCommandLine(Box::new(finder))
            }
        }
    }

    /// `process` in lower case.
    fn matches(&self, process: &Lowered) -> bool {
        match self {
            Self::Name(text) => process.names().any(|name| name == &**text),
            Self::Start(text) => process.names().any(|name| name.starts_with(text)),
            Self::End(text) => process.names().any(|name| name.ends_with(text)),
            Self::InCommandLine(text) => text.find(&process.command_line).is_some(),
            Self::Stars(pattern) => pattern.matches(&process.name),
            Self::StarsInCommandLine(pattern) => pattern.matches(&process.command_line),
        }
    }
}

/// The identity of a process in lower case.
struct Lowered {
    name: Vec<u8>,
    command: Vec<u8>,
    command_line: Vec<u8>,
}

impl Lowered {
    /// What is shown, and what the kernel says.
    fn names(&self) -> impl Iterator<Item = &[u8]> {
        [&*self.name, &*self.command].into_iter()
    }
}

/// Words in an order that counts: the first that matches wins.
#[derive(Debug, Default)]
pub struct Patterns {
    /// Whole names are most of the words and are not searched one by one. The first place of each.
    names: FxHashMap<Box<[u8]>, usize>,
    others: Vec<(usize, Rule)>,
    needs_command_line: bool,
    count: usize,
}

impl Patterns {
    pub fn push(&mut self, word: &str) {
        let place = self.count;
        self.count += 1;
        match Rule::of(word) {
            Rule::Name(name) => {
                self.names.entry(name).or_insert(place);
            }
            rule => {
                self.needs_command_line |=
                    matches!(rule, Rule::InCommandLine(_) | Rule::StarsInCommandLine(_));
                self.others.push((place, rule));
            }
        }
    }

    /// The place of the first word that names this process.
    pub fn first(&self, process: &Identity) -> Option<usize> {
        let command_line = if self.needs_command_line {
            process.command_line.to_ascii_lowercase()
        } else {
            Vec::new()
        };
        let lowered = Lowered {
            name: process.name.to_ascii_lowercase().into_bytes(),
            command: process.command.to_ascii_lowercase(),
            command_line,
        };
        let name = lowered
            .names()
            .filter_map(|name| self.names.get(name).copied())
            .min();
        let other = self
            .others
            .iter()
            .take_while(|(place, _)| name.is_none_or(|name| *place < name))
            .find(|(_, rule)| rule.matches(&lowered))
            .map(|(place, _)| *place);
        other.or(name)
    }

    pub fn any(&self, process: &Identity) -> bool {
        self.first(process).is_some()
    }
}

impl<'a> FromIterator<&'a str> for Patterns {
    fn from_iter<T: IntoIterator<Item = &'a str>>(words: T) -> Self {
        let mut patterns = Self::default();
        for word in words {
            patterns.push(word);
        }
        patterns
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(command: &str, name: &str, command_line: &str) -> Identity {
        Identity {
            command: command.as_bytes().into(),
            name: name.into(),
            command_line: command_line.as_bytes().into(),
        }
    }

    fn matches(word: &str, process: &Identity) -> bool {
        Patterns::from_iter([word]).any(process)
    }

    #[test]
    fn words_match_as_the_file_explains() {
        let nginx = process("nginx", "nginx", "nginx: worker process");
        for (word, expected) in [
            ("nginx", true),
            ("NGINX", true),
            ("ngin", false),
            ("ngin*", true),
            ("*inx", true),
            ("*inx*", true),
            ("*worker*", true),
            ("*WORKER*", true),
            ("worker*", false),
            ("n*x", true),
            ("n*y", false),
            ("*ng*worker*", true),
            ("*worker*ng*", false),
        ] {
            assert_eq!(matches(word, &nginx), expected, "{word}");
        }
    }

    #[test]
    fn both_names_count() {
        // the kernel cuts names, and the shown one is that of a script
        let script = process("python3", "backup", "python3 /usr/bin/backup.py");
        assert!(matches("python3", &script) && matches("backup", &script));
        assert!(matches("pyth*", &script) && matches("*up", &script));
        // a star inside looks only at the shown name
        assert!(!matches("p*3", &script) && matches("b*p", &script));
    }

    #[test]
    fn the_first_word_wins() {
        let words = Patterns::from_iter(["b", "*server*", "a*", "abc", "*c"]);
        let first = |name: &str| words.first(&process(name, name, name));
        assert_eq!(first("abc"), Some(2));
        assert_eq!(first("b"), Some(0));
        assert_eq!(first("xc"), Some(4));
        assert_eq!(first("a-server"), Some(1));
        assert_eq!(first("x"), None);
    }
}
