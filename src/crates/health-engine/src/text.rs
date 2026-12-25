// SPDX-License-Identifier: GPL-3.0-or-later
//! Text as the C library of the Agent cleans it.

/// What `isspace()` of C says without a locale.
pub(crate) fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t'..=b'\r')
}

pub(crate) fn trim(text: &[u8]) -> &[u8] {
    let start = text.iter().take_while(|c| is_space(**c)).count();
    let text = &text[start..];
    let end = text.iter().rev().take_while(|c| is_space(**c)).count();
    &text[..text.len() - end]
}

/// Without spaces around it, and with one space in place of several, as `trim_all()` does.
pub(crate) fn single_spaced(text: &[u8]) -> Vec<u8> {
    text.split(|c| is_space(*c))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(&b' ')
}

/// The words of a text that is [`single_spaced`].
pub(crate) fn words(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.split(|c| *c == b' ').filter(|word| !word.is_empty())
}

/// The first word, and what follows the space after it.
pub(crate) fn split_word(text: &[u8]) -> (&[u8], &[u8]) {
    match text.iter().position(|c| *c == b' ') {
        Some(end) => (&text[..end], &text[end + 1..]),
        None => (text, b""),
    }
}

/// The name of an alert, as `rrdvar_fix_name()` makes it: at most 1024 bytes, `_` for what a name may not have. A sequence
/// of bytes that is no UTF-8 is written in hexadecimal. The result is empty if nothing but `_` is left.
pub(crate) fn alert_name(text: &[u8]) -> Vec<u8> {
    let room = text.len().min(1024);
    let mut name = Vec::with_capacity(room);
    let mut at = text
        .iter()
        .take_while(|c| c.is_ascii() && !c.is_ascii_graphic())
        .count();
    // not the same as the end of `name`: a byte for which there is no room is lost, and C still takes it for a character
    let mut after_space = true;

    while at < text.len() && name.len() < room {
        let length = match text[at] {
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf7 => 4,
            0xf8.. => 1,
            c => {
                match name_character(c) {
                    b' ' if after_space => {}
                    c => {
                        name.push(c);
                        after_space = c == b' ';
                    }
                }
                at += 1;
                continue;
            }
        };
        after_space = false;

        let is_continuation = |c: &u8| c & 0xc0 == 0x80;
        let character = text
            .get(at..at + length)
            .filter(|bytes| length > 1 && bytes[1..].iter().all(is_continuation));
        if let Some(character) = character
            && name.len() + length <= room
        {
            name.extend_from_slice(character);
            at += length;
            continue;
        }

        let rest = text[at + 1..].iter().take_while(|c| is_continuation(c));
        let end = at + 1 + rest.count();
        for byte in &text[at..end] {
            if name.len() + 1 < room {
                name.extend_from_slice(format!("{byte:02x}").as_bytes());
            }
        }
        at = end;
    }

    while name.last() == Some(&b' ') {
        name.pop();
    }
    if name.iter().all(|c| *c == b'_') {
        name.clear();
    }
    if let Some(first @ b'!') = name.first_mut() {
        *first = b'_';
    }
    for c in &mut name {
        if *c == b' ' {
            *c = b'_';
        }
    }
    name
}

fn name_character(c: u8) -> u8 {
    match c {
        b'"' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'=' | b'?' | b'@' | b'^' | b'`'
        | b'|' => b'_',
        b',' => b'.',
        b'\\' => b'/',
        b'!'..=b'~' => c,
        _ => b' ',
    }
}
