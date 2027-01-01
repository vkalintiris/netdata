// SPDX-License-Identifier: GPL-3.0-or-later
//! The words of `apps_groups.conf` that name processes.
//!
//! `name` is the whole name, `name*` its beginning and `*name` its end. `*name*` is searched in the command line. A star
//! inside the word stands for any text. Upper and lower case are the same.
//!
//! Names are two: the one that is shown, and the one that the kernel has. Words match either, but one with a star inside
//! looks only at the name that is shown. Where a process has a title, all words look at it too.

use memchr::memmem::Finder;
use rustc_hash::FxHashMap;

use crate::identity::Identity;

#[derive(Debug)]
enum Rule {
    Name(Box<[u8]>),
    Start(Box<[u8]>),
    End(Box<[u8]>),
    /// With a star inside.
    Parts(Parts),
    InCommandLine(Parts),
}

/// Texts that have to come one after the other, with anything between them.
#[derive(Debug)]
struct Parts {
    start: Box<[u8]>,
    middle: Vec<Finder<'static>>,
    end: Box<[u8]>,
}

impl Parts {
    /// The texts between the stars of a word.
    fn of(word: &str) -> Self {
        let (start, rest) = word.split_once('*').unwrap_or((word, ""));
        let (middle, end) = rest.rsplit_once('*').unwrap_or(("", rest));
        let middle = middle.split('*').filter(|part| !part.is_empty());
        Self {
            start: start.as_bytes().into(),
            middle: middle.map(|part| Finder::new(part).into_owned()).collect(),
            end: end.as_bytes().into(),
        }
    }

    fn are_in(&self, text: &[u8]) -> bool {
        let Some(mut rest) = text.strip_prefix(&*self.start) else {
            return false;
        };
        // the first place of each leaves most for those behind it
        for part in &self.middle {
            let end = part.find(rest).map(|at| at + part.needle().len());
            let Some(after) = end.and_then(|end| rest.get(end..)) else {
                return false;
            };
            rest = after;
        }
        rest.ends_with(&self.end)
    }
}

impl Rule {
    fn of(word: &str) -> Self {
        let word = word.trim().to_ascii_lowercase();
        let (inner, start) = word
            .strip_suffix('*')
            .map_or((&*word, false), |inner| (inner, true));
        let (inner, end) = inner
            .strip_prefix('*')
            .map_or((inner, false), |inner| (inner, true));
        let text = || inner.as_bytes().into();
        match (start, end) {
            (true, true) => Self::InCommandLine(Parts::of(&word)),
            _ if inner.contains('*') => Self::Parts(Parts::of(&word)),
            (false, false) => Self::Name(text()),
            (true, false) => Self::Start(text()),
            (false, true) => Self::End(text()),
        }
    }

    fn matches(&self, process: &Lowered) -> bool {
        match self {
            Self::Name(text) => process.names().any(|name| name == &**text),
            Self::Start(text) => process.names().any(|name| name.starts_with(text)),
            Self::End(text) => process.names().any(|name| name.ends_with(text)),
            Self::Parts(parts) => process.shown().any(|name| parts.are_in(name)),
            Self::InCommandLine(parts) => {
                parts.are_in(&process.command_line) || process.title().any(|it| parts.are_in(it))
            }
        }
    }
}

/// The identity of a process in lower case.
struct Lowered {
    name: Vec<u8>,
    command: Vec<u8>,
    command_line: Vec<u8>,
    title: Option<Vec<u8>>,
}

impl Lowered {
    fn title(&self) -> impl Iterator<Item = &[u8]> {
        self.title.as_deref().into_iter()
    }

    fn shown(&self) -> impl Iterator<Item = &[u8]> {
        [&*self.name].into_iter().chain(self.title())
    }

    /// What is shown, and what the kernel says.
    fn names(&self) -> impl Iterator<Item = &[u8]> {
        self.shown().chain([&*self.command])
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
                self.needs_command_line |= matches!(rule, Rule::InCommandLine(_));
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
            title: process
                .title
                .as_ref()
                .map(|title| title.to_ascii_lowercase().into_bytes()),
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
            title: None,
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
    fn parts_come_one_after_the_other() {
        for (word, text, expected) in [
            ("a*b", "ab", true),
            ("a*a", "a", false),
            ("ab*bc", "abc", false),
            ("a*b*c", "a-b-b-c", true),
            ("a*bc*c", "a-bc", false),
            ("a*b*", "a-b-c", true),
            ("*a*b", "x-a-b", true),
            ("*a*b", "x-b-a", false),
            ("A*b", "axB", true),
            // more stars are one
            ("a**b", "axb", true),
        ] {
            assert_eq!(matches(word, &process("", text, "")), expected, "{word}");
        }
    }

    /// The simple patterns of the daemon, which these words were first. The two differ only in odd words: with two stars
    /// side by side, with `!` before them, or with a backslash.
    #[test]
    fn stars_mean_what_they_mean_elsewhere() {
        use nd_text::pattern::{PrefixMode, Separators, SimplePattern};
        let letters = ["", "a", "b", "ab", "ba", "aB"];
        let mut texts = Vec::new();
        for one in letters {
            for two in letters {
                for three in letters {
                    texts.push(format!("{one}{two}-{three}"));
                    texts.push(format!("{one}{two}{three}"));
                }
            }
        }
        for (one, two) in letters.iter().flat_map(|one| letters.map(|two| (one, two))) {
            for word in [
                format!("{one}*{two}"),
                format!("*{one}-*{two}"),
                format!("{one}*b*{two}"),
                format!("{one}*A*-*{two}"),
                format!("*{one}-*{two}b*"),
            ] {
                if word.contains("**") || !word.trim_matches('*').contains('*') {
                    continue;
                }
                let pattern = SimplePattern::new(&word, Separators::None, PrefixMode::Exact, false);
                for text in &texts {
                    let process = process("", text, text);
                    let expected = pattern.matches(text);
                    assert_eq!(matches(&word, &process), expected, "{word} in {text}");
                }
            }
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
    fn a_title_is_a_name_too() {
        let mut dhcp = process("svchost", "svchost", "svchost.exe -k net");
        for word in ["dhcp client", "dhcp*", "*client", "d*t", "*cp cl*"] {
            assert!(!matches(word, &dhcp), "{word}");
        }
        dhcp.title = Some("DHCP Client".into());
        for word in [
            "dhcp client",
            "dhcp*",
            "*client",
            "d*t",
            "*cp cl*",
            "*-k*",
            "svchost",
        ] {
            assert!(matches(word, &dhcp), "{word}");
        }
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
