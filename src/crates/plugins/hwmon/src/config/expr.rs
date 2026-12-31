// SPDX-License-Identifier: GPL-3.0-or-later
//! The arithmetic of `compute` statements: `+ - * /`, a leading `-`, `^x` for e to the x, `` `x ``
//! for the natural logarithm, `@` for the raw value, and names of other attributes of the chip.
//! The leading operators bind tighter than all others.

use super::lex::Token;
use crate::sensor::ReadError;

/// Longer expressions are refused, which also bounds how deep the tree can be.
const MAX_TOKENS: usize = 256;

#[derive(Debug, PartialEq)]
pub(crate) enum Expr {
    Number(f64),
    Raw,
    /// An attribute of the chip, e.g. `temp1_offset`.
    Name(String),
    Negate(Box<Expr>),
    Exp(Box<Expr>),
    Ln(Box<Expr>),
    Binary(u8, Box<Expr>, Box<Expr>),
}

impl Expr {
    pub(crate) fn eval(
        &self,
        raw: f64,
        lookup: &mut dyn FnMut(&str) -> Result<f64, ReadError>,
    ) -> Result<f64, ReadError> {
        Ok(match self {
            Expr::Number(number) => *number,
            Expr::Raw => raw,
            Expr::Name(name) => lookup(name)?,
            Expr::Negate(a) => -a.eval(raw, lookup)?,
            Expr::Exp(a) => a.eval(raw, lookup)?.exp(),
            Expr::Ln(a) => {
                let a = a.eval(raw, lookup)?;
                if a < 0.0 {
                    return Err(ReadError::Undefined);
                }
                a.ln()
            }
            Expr::Binary(operator, a, b) => {
                let a = a.eval(raw, lookup)?;
                let b = b.eval(raw, lookup)?;
                match operator {
                    b'+' => a + b,
                    b'-' => a - b,
                    b'*' => a * b,
                    _ if b == 0.0 => return Err(ReadError::Undefined),
                    _ => a / b,
                }
            }
        })
    }

    /// Takes one expression from the front of `tokens`.
    pub(super) fn parse(tokens: &mut &[Token]) -> Result<Expr, &'static str> {
        if tokens.len() > MAX_TOKENS {
            return Err("the expression is too long");
        }
        sum(tokens)
    }
}

/// Takes the next token if it is one of these symbols.
fn symbol(tokens: &mut &[Token], wanted: &[u8]) -> Option<u8> {
    match tokens.split_first() {
        Some((Token::Symbol(s), rest)) if wanted.contains(s) => {
            *tokens = rest;
            Some(*s)
        }
        _ => None,
    }
}

fn sum(tokens: &mut &[Token]) -> Result<Expr, &'static str> {
    let mut left = product(tokens)?;
    while let Some(operator) = symbol(tokens, b"+-") {
        left = Expr::Binary(operator, Box::new(left), Box::new(product(tokens)?));
    }
    Ok(left)
}

fn product(tokens: &mut &[Token]) -> Result<Expr, &'static str> {
    let mut left = operand(tokens)?;
    while let Some(operator) = symbol(tokens, b"*/") {
        left = Expr::Binary(operator, Box::new(left), Box::new(operand(tokens)?));
    }
    Ok(left)
}

fn operand(tokens: &mut &[Token]) -> Result<Expr, &'static str> {
    const BROKEN: &str = "broken expression";
    let (first, rest) = tokens.split_first().ok_or(BROKEN)?;
    *tokens = rest;
    Ok(match first {
        Token::Number(number) => Expr::Number(*number),
        Token::Name(name) => Expr::Name(name.clone()),
        Token::Symbol(b'@') => Expr::Raw,
        Token::Symbol(b'-') => Expr::Negate(Box::new(operand(tokens)?)),
        Token::Symbol(b'^') => Expr::Exp(Box::new(operand(tokens)?)),
        Token::Symbol(b'`') => Expr::Ln(Box::new(operand(tokens)?)),
        Token::Symbol(b'(') => {
            let inner = sum(tokens)?;
            symbol(tokens, b")").ok_or(BROKEN)?;
            inner
        }
        Token::Symbol(_) => return Err(BROKEN),
    })
}
