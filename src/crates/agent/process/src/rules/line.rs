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

/// Whether a shell would do more with the line than split it.
fn needs_shell(line: &str) -> bool {
    let mut quote = None;
    line.chars().any(|c| match (quote, c) {
        (Some(open), c) if c == open => {
            quote = None;
            false
        }
        (Some('\''), _) => false,
        (Some(_), c) => "$`".contains(c),
        (None, '"' | '\'') => {
            quote = Some(c);
            false
        }
        (None, c) => "|&;<>$`()\r\n".contains(c),
    })
}

/// The words of a shell line that needs no shell: a program or script of Windows, given by its name with the extension, and
/// its arguments. The shell of Unix tools cannot run a `.ps1`, and a user with only such commands needs no shell at all.
pub(crate) fn without_shell(line: &str) -> Option<Vec<String>> {
    // how a shell line has a single quote between single quotes: here the same with double quotes around it
    let line = line.trim().replace(r"'\''", r#"'"'"'"#);
    let line = line.strip_prefix("exec ").unwrap_or(&line);
    if needs_shell(line) {
        return None;
    }
    let words = words(line);
    let (_, extension) = words.first()?.rsplit_once('.')?;
    ["exe", "com", "ps1", "bat", "cmd"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
        .then_some(words)
}
