// SPDX-License-Identifier: GPL-3.0-or-later
//! Lines that users write into the configuration, where no shell reads them.

/// The words of a line, as of the `command options` of a plugin. White space separates them. `"` and `'` keep it in a word,
/// also in the middle of one, and the rest of the line when there is no second quote. A backslash is a character like any
/// other, so that `"C:\My Files\"` is what it looks like; who needs one kind of quote in a word uses the other around it.
/// Nothing is replaced: no `$NAME`, no `*`.
pub(crate) fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in line.chars() {
        match (quote, c) {
            (Some(open), c) if c == open => quote = None,
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                // `""` is a word too
                word.get_or_insert_default();
            }
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

/// The words of a line that the alerts write for the shell of Unix: `exec`, the script and its arguments, each in single
/// quotes, and the redirection of its output, which is discarded anyway.
pub(crate) fn command(line: &str) -> Vec<String> {
    let line = line.strip_prefix("exec ").unwrap_or(line);
    let line = line.strip_suffix(" >/dev/null").unwrap_or(line);
    // how the line has a single quote between single quotes: here the same with double quotes around it
    words(&line.replace(r"'\''", r#"'"'"'"#))
}
