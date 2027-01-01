// SPDX-License-Identifier: GPL-3.0-or-later
//! Names of instances in the ids of charts, and in options of the user.

use nd_text::{
    SimplePattern,
    pattern::{PrefixMode, Separators},
};

/// What stands for an instance in the ids of its charts when it may have any name, as a printer, a queue or a paging file:
/// the hash tells apart two names that are the same after the change of characters that ids cannot have. Use it as
/// `Instance::new(with_hash(name)).sanitized()`, in a table with ids like `printer_{}_jobs`.
pub fn with_hash(name: &str) -> String {
    let hash = twox_hash::XxHash3_64::oneshot(name.as_bytes());
    format!("{name}_{hash:016x}")
}

/// The simple patterns of an option about names with backslashes, separated by `,` or `|`. The user writes a name as it
/// is; a backslash only escapes a separator, or a `!` that begins a pattern.
pub fn patterns(option: &str) -> SimplePattern {
    SimplePattern::new(
        doubled(option),
        Separators::Set(",|"),
        PrefixMode::Exact,
        false,
    )
}

/// The patterns as [`SimplePattern`] reads them: each backslash that is part of a name twice, and `,` between them.
fn doubled(option: &str) -> String {
    let mut is_escaped = false;
    let separates = |c| {
        let was_escaped = is_escaped;
        is_escaped = c == '\\' && !was_escaped;
        matches!(c, ',' | '|') && !was_escaped
    };
    let patterns = option.split(separates).map(str::trim_ascii);
    let doubled = patterns.filter(|p| !p.is_empty()).map(double_backslashes);
    doubled.collect::<Vec<_>>().join(",")
}

fn double_backslashes(pattern: &str) -> String {
    let mut doubled = String::with_capacity(pattern.len() * 2);
    let mut characters = pattern.chars().peekable();
    while let Some(c) = characters.next() {
        doubled.push(c);
        if c != '\\' {
            continue;
        }
        let is_first = doubled.len() == 1;
        let escaped =
            characters.next_if(|next| matches!(next, ',' | '|') || (*next == '!' && is_first));
        doubled.push(escaped.unwrap_or('\\'));
    }
    doubled
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hashes are those of `XXH3_64bits()` of the C library.
    #[test]
    fn ids_have_the_hash_of_the_name() {
        assert_eq!(
            with_hash(r"\??\C:\pagefile.sys"),
            r"\??\C:\pagefile.sys_4882ab5f23bbcfeb"
        );
        assert_eq!(with_hash("Büro !1"), "Büro !1_5c34bfbea515fd81");
    }

    #[test]
    fn users_write_names_as_they_are() {
        for (option, expected) in [
            ("", ""),
            (r"!*\private$\*, *", r"!*\\private$\\*,*"),
            (r" a b | , c\", r"a b,c\\"),
            (
                r"with\, comma|\!not a negation|x\!y",
                r"with\, comma,\!not a negation,x\\!y",
            ),
            (r"host\\,b", r"host\\\\,b"),
        ] {
            assert_eq!(doubled(option), expected, "{option}");
        }
    }
}
