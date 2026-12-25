// SPDX-License-Identifier: GPL-3.0-or-later
//! The expressions of `calc`, `warn` and `crit`, as `src/libnetdata/eval` parses, prints and evaluates them.
//!
//! An expression is a list of instructions for a machine with a stack of numbers. `and`, `or`, `?:` and division jump over
//! the operand that C does not evaluate. Nothing recurses, so a long expression cannot use up the stack of the thread.

mod evaluate;
mod lexer;
mod parser;

pub use evaluate::{Error, Workspace};

/// The text is not an expression. `at` is where C reports the error: the token that does not fit, or the last good token
/// if the text ends too early or goes on with something that is no token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntaxError {
    pub at: usize,
}

#[derive(Debug, Clone)]
pub struct Expression {
    code: Vec<Instruction>,
    source: Vec<u8>,
    printed: Vec<u8>,
}

#[derive(Debug, Clone)]
enum Instruction {
    Number(f64),
    Variable(Box<[u8]>),
    Negate,
    Not,
    Absolute,
    Binary(Binary),
    /// The operand on the left is false: the result is 0, go to the instruction. Else the right one decides.
    And(usize),
    /// The operand on the left is true: the result is 1, go to the instruction. Else the right one decides.
    Or(usize),
    /// Makes 0 or 1 of the operand on the right of `and` and `or`.
    Truth,
    /// Before the operand on the right of a division: if there is an error already, the result is unset, go to the
    /// instruction.
    Divisor(usize),
    /// Goes to the instruction if the condition is false.
    Unless(usize),
    Goto(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Binary {
    And,
    Or,
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    Add,
    Subtract,
    Multiply,
    Divide,
    Modulo,
}

impl Expression {
    /// `text` has no NUL byte. An empty text is no expression.
    pub fn parse(text: &[u8]) -> Result<Self, SyntaxError> {
        parser::parse(text)
    }

    /// The text that was parsed, with the changes of [`Expression::set_constant`].
    pub fn source(&self) -> &[u8] {
        &self.source
    }

    /// The expression with its parentheses, as the API of the Agent shows it.
    pub fn printed(&self) -> &[u8] {
        &self.printed
    }

    /// Puts a number in place of a variable, as is done for `$green` and `$red`. In the source, C replaces as many
    /// occurrences of the name as the expression has, also where the name is the start of a longer one, and nothing if the
    /// result is longer than C expects.
    pub fn set_constant(&mut self, variable: &[u8], number: f64) {
        let mut matches = 0;
        for instruction in &mut self.code {
            if matches!(instruction, Instruction::Variable(name) if **name == *variable) {
                *instruction = Instruction::Number(number);
                matches += 1;
            }
        }
        if matches == 0 {
            return;
        }

        let mut replacement = Vec::new();
        print_number(&mut replacement, number);
        let plain = [b"$", variable].concat();
        let braced = [b"${", variable, b"}"].concat();
        let limit = self.source.len() + 1 + matches * replacement.len().saturating_sub(plain.len());

        let mut source = self.source.clone();
        while matches > 0 {
            let before = matches;
            for name in [&plain, &braced] {
                if matches > 0
                    && let Some((text, count)) = replace(&source, name, &replacement, limit)
                {
                    source = text;
                    matches -= count.min(matches);
                }
            }
            if matches == before {
                return;
            }
        }
        self.source = source;
    }
}

/// The text with each `name` replaced, and how many there were. `None` if there is none, or the result with the NUL of C
/// does not fit in `limit` bytes.
fn replace(text: &[u8], name: &[u8], by: &[u8], limit: usize) -> Option<(Vec<u8>, usize)> {
    let mut out = Vec::with_capacity(limit);
    let mut count = 0;
    let mut at = 0;
    while at < text.len() {
        if text[at..].starts_with(name) {
            out.extend_from_slice(by);
            at += name.len();
            count += 1;
        } else {
            out.push(text[at]);
            at += 1;
        }
        if out.len() >= limit {
            return None;
        }
    }
    (count > 0).then_some((out, count))
}

/// A number in the text of an expression: infinity has no sign.
fn print_number(out: &mut Vec<u8>, number: f64) {
    if number.is_nan() {
        out.extend_from_slice(b"nan");
    } else if number.is_infinite() {
        out.extend_from_slice(b"inf");
    } else {
        crate::number::print(out, number);
    }
}
