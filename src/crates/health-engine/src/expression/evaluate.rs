// SPDX-License-Identifier: GPL-3.0-or-later
//! The value of an expression, as the alert engine in C computed it. Infinity loses its sign, and an error in a part that was
//! evaluated may or may not be an error of the whole.

use super::{Binary, Expression, Instruction, print_number};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Unset,
    Infinite,
    UnknownVariable,
}

impl Error {
    fn describe(self) -> &'static str {
        match self {
            Error::Unset => "103 (value is unset)",
            Error::Infinite => "104 (computed value is infinite)",
            Error::UnknownVariable => "105 (undefined variable)",
        }
    }
}

/// Memory for evaluations, to be used again and again.
#[derive(Debug, Default)]
pub struct Workspace {
    stack: Vec<f64>,
    log: Vec<u8>,
}

impl Workspace {
    /// The variables that the last evaluation used, and its error.
    pub fn log(&self) -> &[u8] {
        &self.log
    }
}

fn is_true(number: f64) -> bool {
    !number.is_nan() && number != 0.0
}

fn truth(condition: bool) -> f64 {
    f64::from(u8::from(condition))
}

fn equal(a: f64, b: f64) -> bool {
    if a.is_nan() || b.is_nan() {
        return a.is_nan() && b.is_nan();
    }
    if a.is_infinite() || b.is_infinite() {
        return a.is_infinite() && b.is_infinite();
    }
    (a - b).abs() < 0.0000001
}

/// `+`, `-` and `*`: unset wins over infinite, and infinite is always positive.
fn arithmetic(a: f64, b: f64, operation: impl Fn(f64, f64) -> f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a.is_infinite() || b.is_infinite() {
        f64::INFINITY
    } else {
        operation(a, b)
    }
}

fn divide(operator: Binary, a: f64, b: f64, error: &mut Option<Error>) -> f64 {
    if error.is_some() {
        return f64::NAN;
    }
    if a.is_nan() || b.is_nan() {
        *error = Some(Error::Unset);
        return f64::NAN;
    }
    if a.is_infinite() || b.is_infinite() {
        *error = Some(Error::Infinite);
        return f64::INFINITY;
    }
    match (operator, b == 0.0) {
        (Binary::Modulo, false) => a % b,
        (_, false) => a / b,
        (Binary::Modulo, true) => {
            *error = Some(Error::Infinite);
            f64::NAN
        }
        (_, true) => {
            *error = Some(Error::Infinite);
            if a >= 0.0 {
                f64::INFINITY
            } else {
                f64::NEG_INFINITY
            }
        }
    }
}

impl Expression {
    /// `variable` gives the number of a name, or `None` if it is unknown.
    pub fn evaluate(
        &self,
        workspace: &mut Workspace,
        mut variable: impl FnMut(&[u8]) -> Option<f64>,
    ) -> Result<f64, Error> {
        let Workspace { stack, log } = workspace;
        stack.clear();
        log.clear();
        let mut error = None;
        let mut next = 0;

        while let Some(instruction) = self.code.get(next) {
            next += 1;
            match instruction {
                Instruction::Number(number) => stack.push(*number),
                Instruction::Variable(name) => {
                    let number = variable(name);
                    if let Some(number) = number {
                        log.extend_from_slice(b"[ ${");
                        log.extend_from_slice(name);
                        log.extend_from_slice(b"} = ");
                        print_number(log, number);
                        log.extend_from_slice(b" ] ");
                    } else {
                        error = Some(Error::UnknownVariable);
                        log.extend_from_slice(b"[ undefined variable '");
                        log.extend_from_slice(name);
                        log.extend_from_slice(b"' ] ");
                    }
                    stack.push(number.unwrap_or(f64::NAN));
                }
                Instruction::Goto(target) => next = *target,
                Instruction::Binary(operator) => {
                    let right = pop(stack);
                    let left = pop(stack);
                    stack.push(match operator {
                        Binary::Equal => truth(equal(left, right)),
                        Binary::NotEqual => truth(!equal(left, right)),
                        Binary::Less => truth(left < right),
                        Binary::LessOrEqual => truth(left <= right),
                        Binary::Greater => truth(left > right),
                        Binary::GreaterOrEqual => truth(left >= right),
                        Binary::Add => arithmetic(left, right, |a, b| a + b),
                        Binary::Subtract => arithmetic(left, right, |a, b| a - b),
                        Binary::Multiply => arithmetic(left, right, |a, b| a * b),
                        Binary::Divide | Binary::Modulo => {
                            divide(*operator, left, right, &mut error)
                        }
                        Binary::And | Binary::Or => unreachable!("these are jumps"),
                    });
                }
                Instruction::Divisor(target) => {
                    if error.is_some() {
                        pop(stack);
                        stack.push(f64::NAN);
                        next = *target;
                    }
                }
                Instruction::Negate | Instruction::Absolute | Instruction::Not => {
                    let number = pop(stack);
                    stack.push(match instruction {
                        Instruction::Not => truth(!is_true(number)),
                        _ if number.is_infinite() => f64::INFINITY,
                        Instruction::Absolute if number >= 0.0 => number,
                        _ => -number,
                    });
                }
                Instruction::Truth => {
                    let number = pop(stack);
                    stack.push(truth(is_true(number)));
                }
                Instruction::And(target) => {
                    if !is_true(pop(stack)) {
                        stack.push(0.0);
                        next = *target;
                    }
                }
                Instruction::Or(target) => {
                    if is_true(pop(stack)) {
                        stack.push(1.0);
                        next = *target;
                    }
                }
                Instruction::Unless(target) => {
                    if !is_true(pop(stack)) {
                        next = *target;
                    }
                }
            }
        }

        let result = pop(stack);
        let error = if result.is_nan() {
            error.or(Some(Error::Unset))
        } else if result.is_infinite() {
            error.or(Some(Error::Infinite))
        } else {
            error.filter(|error| *error != Error::UnknownVariable)
        };

        let Some(error) = error else {
            return Ok(result);
        };
        if !log.is_empty() {
            log.extend_from_slice(b"; ");
        }
        log.extend_from_slice(b"failed to evaluate expression with error ");
        log.extend_from_slice(error.describe().as_bytes());
        Err(error)
    }
}

fn pop(stack: &mut Vec<f64>) -> f64 {
    stack
        .pop()
        .expect("the parser pairs operands and operators")
}
