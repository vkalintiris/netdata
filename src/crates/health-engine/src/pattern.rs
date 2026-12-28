// SPDX-License-Identifier: GPL-3.0-or-later
//! Lists of names with `*` and `!`, as `simple_pattern.c` reads them, and conditions on labels made of them.

use crate::text::is_space;

/// Words, the first that fits decides; one that begins with `!` says no. Without any word there is no condition.
#[derive(Debug, Clone, Default)]
pub struct Pattern {
    words: Vec<Word>,
    /// Capital letters are like small ones, which the words have then. Only those of ASCII, as in C.
    ignores_case: bool,
}

#[derive(Debug, Clone)]
struct Word {
    negative: bool,
    parts: Vec<Part>,
}

/// What is found one after the other in a name. `Whole` and `End` are the last of their word.
#[derive(Debug, Clone)]
enum Part {
    Whole(Vec<u8>),
    Start(Vec<u8>),
    Middle(Vec<u8>),
    End(Vec<u8>),
}

/// C does not look further in a word with more `*`.
const MOST_PARTS: usize = 1000;

impl Pattern {
    pub fn new(list: &[u8]) -> Self {
        Self {
            words: words(list, is_space),
            ignores_case: false,
        }
    }

    /// A parameter of a request. Names can have a space there. A single `*` is no condition: it fits an empty name too.
    pub fn of_request(list: &[u8]) -> Self {
        let is_between = |c: u8| matches!(c, b',' | b'|') || is_space(c) && c != b' ';
        Self {
            words: if list == b"*" {
                Vec::new()
            } else {
                words(list, is_between)
            },
            ignores_case: false,
        }
    }

    /// The same, but a capital letter is like a small one.
    pub fn of_request_without_case(list: &[u8]) -> Self {
        Self {
            ignores_case: true,
            ..Self::of_request(&list.to_ascii_lowercase())
        }
    }

    /// `None` if no word fits.
    fn find(&self, name: &[u8]) -> Option<bool> {
        if name.is_empty() {
            return None;
        }
        let small: Vec<u8>;
        let name = if self.ignores_case {
            small = name.to_ascii_lowercase();
            &small
        } else {
            name
        };
        let word = self.words.iter().find(|word| fits(&word.parts, name))?;
        Some(!word.negative)
    }

    /// If it is nothing but a name. Then it accepts that one only.
    pub fn only_name(&self) -> Option<&[u8]> {
        match self.words.as_slice() {
            [
                Word {
                    negative: false,
                    parts,
                },
            ] if !self.ignores_case => match parts.as_slice() {
                [Part::Whole(name)] => Some(name),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn accepts(&self, name: &[u8]) -> bool {
        self.words.is_empty() || self.find(name) == Some(true)
    }
}

fn words(list: &[u8], is_between: impl Fn(u8) -> bool) -> Vec<Word> {
    let mut words = Vec::new();
    let mut rest = list;
    loop {
        rest = &rest[rest.iter().take_while(|c| is_between(**c)).count()..];
        let negative = rest.first() == Some(&b'!');
        rest = &rest[usize::from(negative)..];
        if rest.is_empty() {
            return words;
        }

        let mut word = Vec::new();
        let mut escaped = false;
        while let Some((c, after)) = rest.split_first() {
            rest = after;
            if *c == b'\\' && !escaped {
                escaped = true;
            } else if is_between(*c) && !escaped {
                break;
            } else {
                word.push(*c);
                escaped = false;
            }
        }
        if !word.is_empty() {
            words.push(Word {
                negative,
                parts: parts(&word),
            });
        }
    }
}

/// Only the first and the last `*` of several in a row count, the others are characters of the name.
fn parts(mut word: &[u8]) -> Vec<Part> {
    let mut parts = Vec::new();
    while parts.len() < MOST_PARTS {
        let stars = word.iter().take_while(|c| **c == b'*').count();
        let next = word[stars..].iter().position(|c| *c == b'*');
        let end = next.map_or(word.len(), |next| stars + next);
        let has_more = end < word.len();
        let text = &word[..if has_more { end + 1 } else { end }];

        let (part, characters): (fn(Vec<u8>) -> Part, _) = match text {
            [b'*', inner @ .., b'*'] => (Part::Middle, inner),
            [b'*', inner @ ..] => (Part::End, inner),
            [inner @ .., b'*'] => (Part::Start, inner),
            _ => (Part::Whole, text),
        };
        parts.push(if characters.is_empty() {
            Part::Middle(Vec::new())
        } else {
            part(characters.to_vec())
        });

        if !has_more {
            break;
        }
        word = &word[end..];
    }
    parts
}

fn fits(parts: &[Part], mut name: &[u8]) -> bool {
    for part in parts {
        match part {
            Part::Whole(text) => return name == text,
            Part::End(text) => return name.ends_with(text),
            Part::Middle(text) if text.is_empty() => return true,
            Part::Middle(text) => {
                let Some(at) = name.windows(text.len()).position(|part| part == text) else {
                    return false;
                };
                name = &name[at + text.len()..];
            }
            Part::Start(text) => {
                let Some(rest) = name.strip_prefix(&text[..]) else {
                    return false;
                };
                name = rest;
            }
        }
    }
    true
}

pub type Label = (Vec<u8>, Vec<u8>);

/// `host labels` or `chart labels` of a rule: for each name, one of its values has to fit.
#[derive(Debug, Clone, Default)]
pub(crate) struct LabelPattern(Vec<(Vec<u8>, Vec<Pattern>)>);

impl LabelPattern {
    /// A word without `=` is one more value of the name before it.
    pub(crate) fn new(text: &[u8]) -> Self {
        let text = without_space_around_equal(text);
        let mut names: Vec<(Vec<u8>, Vec<Pattern>)> = Vec::new();
        let mut name = Vec::new();
        let mut words = text.split(|c| *c == b' ').peekable();
        while let Some(word) = words.next() {
            let mut value = word;
            while let Some(equal) = value.iter().position(|c| *c == b'=') {
                name = value[..equal].to_vec();
                value = &value[equal + 1..];
            }
            if value.is_empty() && words.peek().is_none() {
                break;
            }

            let (not, value) = match value.strip_prefix(b"!") {
                Some(value) => (&b"!"[..], value),
                None => (&b""[..], value),
            };
            // the space matters after a `\`: C reads each word with one
            let pattern = Pattern::new(&[not, &name, b"=", value, b" "].concat());
            if pattern.words.is_empty() {
                continue;
            }
            match names.iter_mut().find(|(other, _)| *other == name) {
                Some((_, patterns)) => patterns.push(pattern),
                None => names.push((name.clone(), vec![pattern])),
            }
        }
        Self(names)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn accepts(&self, labels: &[Label]) -> bool {
        self.0.iter().all(|(_, patterns)| {
            let found = patterns.iter().find_map(|pattern| {
                let mut both = labels
                    .iter()
                    .map(|(name, value)| [name, &b"="[..], value].concat());
                both.find_map(|label| pattern.find(&label))
            });
            found == Some(true)
        })
    }
}

fn without_space_around_equal(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some((c, after)) = rest.split_first() {
        rest = after;
        if *c != b'=' {
            out.push(*c);
            continue;
        }
        if out.last() == Some(&b' ') {
            out.pop();
        }
        out.push(b'=');
        rest = rest.strip_prefix(b" ").unwrap_or(rest);
        // C copies what follows without a look at it
        if let Some((c, after)) = rest.split_first() {
            out.push(*c);
            rest = after;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests() {
        for (list, name, expected) in [
            ("", "any", true),
            (",|", "any", true),
            ("one,two", "TWO", true),
            ("O*e|x", "one", true),
            ("a name", "A Name", true),
            ("a name", "a", false),
            (" one", "one", false),
            ("!one|*", "ONE", false),
            ("!one|*", "two", true),
            ("*Ä", "Ä", true),
            ("ä", "Ä", false),
        ] {
            let pattern = Pattern::of_request_without_case(list.as_bytes());
            assert_eq!(pattern.accepts(name.as_bytes()), expected, "{list} {name}");
        }
    }

    #[test]
    fn only_a_name() {
        for (list, expected) in [
            ("one", Some("one")),
            (",a name|", Some("a name")),
            ("a\\,b", Some("a,b")),
            ("", None),
            ("*", None),
            ("one*", None),
            ("*one", None),
            ("!one", None),
            ("one,two", None),
        ] {
            let pattern = Pattern::of_request(list.as_bytes());
            assert_eq!(pattern.only_name(), expected.map(str::as_bytes), "{list}");
        }
        assert_eq!(Pattern::of_request_without_case(b"one").only_name(), None);
    }

    #[test]
    fn of_a_request_with_case() {
        for (list, name, expected) in [
            ("one", "one", true),
            ("One", "one", false),
            ("a name|b", "a name", true),
            ("*", "", true),
            ("", "", true),
            ("**", "", false),
            ("one", "", false),
        ] {
            let pattern = Pattern::of_request(list.as_bytes());
            assert_eq!(pattern.accepts(name.as_bytes()), expected, "{list} {name}");
        }
    }

    #[test]
    fn labels() {
        let label = |name: &str, value: &str| (name.into(), value.into());
        let labels = [
            label("_hostname", "hostname1"),
            label("_os", "linux"),
            label("_distro", "ubuntu"),
        ];
        for (pattern, expected) in [
            ("_hostname=*", true),
            ("_hostname=!*", false),
            ("_hostname=* _os=!*", false),
            ("_hostname=!* _os=*", false),
            ("_not_a_key=*", false),
            ("_not_a_key=!*", false),
            ("_not_a_key=* _hostname=* _os=*", false),
            ("_not_a_key=!* _hostname=* _os=*", false),
            ("_hostname=!*invalid* !*bad* *name*", true),
            ("_hostname=*name* !*invalid* !*bad*", true),
            ("_hostname=!*invalid* !*bad* *", true),
            ("_hostname=* !*invalid* !*bad*", true),
            ("_hostname=!*invalid* !*name* *", false),
            ("_hostname=* !*invalid* !*name*", true),
            ("_hostname=*name* !*", true),
            ("_hostname=!*name* _os=l*", false),
            ("_os=l* hostname=!*name*", false),
            ("_hostname=*name* _hostname=*", true),
            ("_hostname=*name* _os=l*", true),
            ("_os=l* _hostname=*name*", true),
            ("=_hostname", false),
            ("_hostname=", true),
        ] {
            let accepts = LabelPattern::new(pattern.as_bytes()).accepts(&labels);
            assert_eq!(accepts, expected, "{pattern}");
        }
    }
}
