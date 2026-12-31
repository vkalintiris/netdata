// SPDX-License-Identifier: GPL-3.0-or-later
//! A PCRE2 pattern of the user, with the text it came from.
//!
//! Patterns are compiled without options and matched without JIT, so that they mean what PCRE2 says they mean:
//! bytes, not UTF-8, unless the pattern itself asks for it.

use pcre2::bytes::{CaptureLocations, Regex};

pub struct Pattern {
    source: String,
    regex: Regex,
    locations: CaptureLocations,
}

impl Pattern {
    pub fn new(source: &str) -> Result<Self, String> {
        let regex = Regex::new(source).map_err(|e| e.to_string())?;
        let locations = regex.capture_locations();
        Ok(Self {
            source: source.to_owned(),
            regex,
            locations,
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// The names of the capturing groups, by group number.
    pub fn group_names(&self) -> &[Option<String>] {
        self.regex.capture_names()
    }

    /// Whether the pattern matches. An error of the engine, such as its match limit, is no match.
    pub fn matches(&mut self, subject: &[u8]) -> bool {
        self.try_match(subject).is_ok()
    }

    /// Matches and keeps where the groups are, or says why not.
    pub fn try_match(&mut self, subject: &[u8]) -> Result<(), String> {
        match self.regex.captures_read(&mut self.locations, subject) {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err("PCRE2: no match".to_owned()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// The text of a group in the last match, if the group took part in it. `subject` is what was matched.
    pub fn group<'s>(&self, subject: &'s [u8], group: usize) -> Option<&'s [u8]> {
        let (start, end) = self.locations.get(group)?;
        subject.get(start..end)
    }
}
