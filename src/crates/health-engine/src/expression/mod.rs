// SPDX-License-Identifier: GPL-3.0-or-later
//! The expressions of `calc`, `warn` and `crit`, as `src/libnetdata/eval` parses, prints and evaluates them.
//!
//! An expression is a list of instructions for a machine with a stack of numbers. `and`, `or`, `?:` and division jump over
//! the operand that C does not evaluate. Nothing recurses, so a long expression cannot use up the stack of the thread.

#[cfg(any(test, feature = "fixtures"))]
mod constant;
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
        parser::parse(text).map(|(expression, _)| expression)
    }

    /// The text that was parsed. A constant that is put in place of a variable changes it.
    pub fn source(&self) -> &[u8] {
        &self.source
    }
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
