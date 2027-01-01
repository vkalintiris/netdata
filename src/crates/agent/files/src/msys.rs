// SPDX-License-Identifier: GPL-3.0-or-later
//! Names of files as MSYS writes them, and so the agent of C on Windows. A character that Windows forbids in a name is
//! stored as the character U+F000 places after it, in the area of Unicode that is for private use.

use std::borrow::Cow;

const SHIFT: u32 = 0xf000;

/// `\` and `/` are not among them: they separate directories.
fn is_forbidden(c: char) -> bool {
    matches!(
        c,
        '\u{1}'..='\u{1f}' | '"' | '*' | ':' | '<' | '>' | '?' | '|'
    )
}

fn translate(name: &str, one: impl Fn(char) -> Option<char>) -> Cow<'_, str> {
    if name.chars().all(|c| one(c).is_none()) {
        return Cow::Borrowed(name);
    }
    Cow::Owned(name.chars().map(|c| one(c).unwrap_or(c)).collect())
}

/// The name under which a file is stored.
pub fn name_on_disk(name: &str) -> Cow<'_, str> {
    translate(name, |c| {
        let stored = char::from_u32(SHIFT + u32::from(c));
        stored.filter(|_| is_forbidden(c))
    })
}

/// The name that a stored one stands for.
pub fn name_of_disk(name: &str) -> Cow<'_, str> {
    translate(name, |c| {
        let meant = u32::from(c).checked_sub(SHIFT).and_then(char::from_u32);
        meant.filter(|meant| is_forbidden(*meant))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forbidden_character_is_stored_in_the_private_area() {
        let (name, stored) = (
            "go.d:a*b?\"<>|\u{1}.dyncfg",
            "go.d\u{f03a}a\u{f02a}b\u{f03f}\u{f022}\u{f03c}\u{f03e}\u{f07c}\u{f001}.dyncfg",
        );
        assert_eq!(name_on_disk(name), stored);
        assert_eq!(name_of_disk(stored), name);
        for plain in ["a b.conf", "ü \u{f041} \u{e000}", "a\\b/c"] {
            assert_eq!(name_on_disk(plain), plain);
            assert_eq!(name_of_disk(plain), plain);
        }
    }
}
