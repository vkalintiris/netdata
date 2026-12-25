// SPDX-License-Identifier: GPL-3.0-or-later
//! What is done to an expression when its alert file is read.

use super::{Expression, Instruction, SyntaxError, parser, print_number};

impl Expression {
    /// Also returns the expression with its parentheses, as the API of the Agent shows it.
    pub fn parse_and_print(text: &[u8]) -> Result<(Self, Vec<u8>), SyntaxError> {
        parser::parse(text)
    }

    /// Puts a number in place of a variable, as is done for `$green` and `$red`. In the source, C replaces the
    /// name also where it is the start of a longer one, and nothing if the result is longer than C expects.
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
