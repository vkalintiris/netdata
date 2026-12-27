// SPDX-License-Identifier: GPL-3.0-or-later
//! The tokens of an expression, as the generated lexer of C read them, before this crate.

use super::Binary;

/// C cuts longer names.
const LONGEST_NAME: usize = 299;

#[derive(Debug, PartialEq)]
pub(super) enum Token<'a> {
    Number(f64),
    Variable(&'a [u8]),
    /// `+` and `-` are also signs.
    Binary(Binary),
    Not,
    Absolute,
    Question,
    Colon,
    Open,
    Close,
}

/// The token at the start of `text`, which has no spaces there, and its length. `None` if it is no token.
pub(super) fn token(text: &[u8]) -> Option<(Token<'_>, usize)> {
    use Binary::*;
    use Token::Binary as Operator;

    let (token, length) = match text {
        [b'&', b'&', ..] => (Operator(And), 2),
        [b'|', b'|', ..] => (Operator(Or), 2),
        [b'=', b'=', ..] => (Operator(Equal), 2),
        [b'=', ..] => (Operator(Equal), 1),
        [b'!', b'=', ..] | [b'<', b'>', ..] => (Operator(NotEqual), 2),
        [b'<', b'=', ..] => (Operator(LessOrEqual), 2),
        [b'<', ..] => (Operator(Less), 1),
        [b'>', b'=', ..] => (Operator(GreaterOrEqual), 2),
        [b'>', ..] => (Operator(Greater), 1),
        [b'+', ..] => (Operator(Add), 1),
        [b'-', ..] => (Operator(Subtract), 1),
        [b'*', ..] => (Operator(Multiply), 1),
        [b'/', ..] => (Operator(Divide), 1),
        [b'%', ..] => (Operator(Modulo), 1),
        [b'!', ..] => (Token::Not, 1),
        [b'?', ..] => (Token::Question, 1),
        [b':', ..] => (Token::Colon, 1),
        [b'(', ..] => (Token::Open, 1),
        [b')', ..] => (Token::Close, 1),
        [b'$', b'{', name @ ..] => {
            let length = name.iter().position(|c| *c == b'}')?;
            if length == 0 {
                return None;
            }
            (
                Token::Variable(&name[..length.min(LONGEST_NAME)]),
                length + 3,
            )
        }
        [b'$', name @ ..] => {
            let length = name.iter().take_while(|c| !ends_name(**c)).count();
            if length == 0 {
                return None;
            }
            (
                Token::Variable(&name[..length.min(LONGEST_NAME)]),
                length + 1,
            )
        }
        [b'0'..=b'9', ..] | [b'.', b'0'..=b'9', ..] => (
            Token::Number(crate::number::read(text).0),
            number_length(text),
        ),
        _ => word(text)?,
    };
    Some((token, length))
}

fn ends_name(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r' | b'\n') || b"&|!><=%+-*/?()}{".contains(&c)
}

fn number_length(text: &[u8]) -> usize {
    let digits = |at: usize| text[at..].iter().take_while(|c| c.is_ascii_digit()).count();
    let mut length = digits(0);
    if text.get(length) == Some(&b'.') {
        length += 1;
        length += digits(length);
    }
    if let Some(b'e' | b'E') = text.get(length) {
        let sign = usize::from(matches!(text.get(length + 1), Some(b'+' | b'-')));
        let exponent = digits((length + 1 + sign).min(text.len()));
        if exponent > 0 {
            length += 1 + sign + exponent;
        }
    }
    length
}

/// Words need no space after them: `nota` is `not`, then an error.
fn word(text: &[u8]) -> Option<(Token<'static>, usize)> {
    let words = [
        ("nan", Token::Number(f64::NAN)),
        ("null", Token::Number(f64::NAN)),
        ("infinity", Token::Number(f64::INFINITY)),
        ("inf", Token::Number(f64::INFINITY)),
        ("and", Token::Binary(Binary::And)),
        ("or", Token::Binary(Binary::Or)),
        ("not", Token::Not),
        ("abs", Token::Absolute),
    ];
    words.into_iter().find_map(|(word, token)| {
        text.get(..word.len())?
            .eq_ignore_ascii_case(word.as_bytes())
            .then_some((token, word.len()))
    })
}
