// SPDX-License-Identifier: GPL-3.0-or-later
//! From text to instructions, with the stack of symbols that the generated parser of C has (`re2c_lemon/parser.y`).

use super::lexer::{Token, token};
use super::{Binary, Expression, Instruction, SyntaxError, print_number};

/// What the stack of the C parser holds. One symbol more empties it, that symbol is lost, and parsing goes on.
const STACK_SIZE: usize = 99;

#[derive(Debug, Clone, Copy)]
enum Symbol {
    /// A complete operand, printed from this piece on.
    Operand(usize),
    Sign,
    Negate,
    Not,
    Absolute,
    Open,
    Close,
    /// With the instruction, if any, whose jump goes to the end of the operand on the right.
    Binary(Binary, Option<usize>),
    /// With the jump to the part after the colon.
    Question(usize),
    /// With the jump to the end.
    Colon(usize),
}

/// A part of the printed expression. A binary operator prints its parenthesis before the first piece of its left operand.
struct Piece {
    parentheses: usize,
    text: Vec<u8>,
}

#[derive(Default)]
struct Parser {
    stack: Vec<Symbol>,
    code: Vec<Instruction>,
    pieces: Vec<Piece>,
}

pub(super) fn parse(text: &[u8]) -> Result<(Expression, Vec<u8>), SyntaxError> {
    let mut parser = Parser::default();
    let mut last = 0;
    let mut at = 0;

    loop {
        at += text[at..]
            .iter()
            .take_while(|c| matches!(c, b' ' | b'\t' | b'\r' | b'\n'))
            .count();
        let Some((token, length)) = token(&text[at..]) else {
            break;
        };
        last = at;
        parser.accept(token).ok_or(SyntaxError { at })?;
        at += length;
    }

    if at < text.len() {
        return Err(SyntaxError { at: last });
    }
    parser.reduce(0);
    let [Symbol::Operand(_)] = parser.stack[..] else {
        return Err(SyntaxError { at: last });
    };

    let mut printed = Vec::new();
    for piece in &parser.pieces {
        printed.resize(printed.len() + piece.parentheses, b'(');
        printed.extend_from_slice(&piece.text);
    }
    let expression = Expression {
        code: parser.code,
        source: text.to_vec(),
    };
    Ok((expression, printed))
}

/// `and` and `or` bind equally.
fn precedence(operator: Binary) -> u8 {
    match operator {
        Binary::And | Binary::Or => 2,
        Binary::Equal | Binary::NotEqual => 3,
        Binary::Less | Binary::LessOrEqual | Binary::Greater | Binary::GreaterOrEqual => 4,
        Binary::Add | Binary::Subtract => 5,
        Binary::Multiply | Binary::Divide | Binary::Modulo => 6,
    }
}

fn print_operator(operator: Binary) -> &'static [u8] {
    match operator {
        Binary::And => b" && ",
        Binary::Or => b" || ",
        Binary::Equal => b" == ",
        Binary::NotEqual => b" != ",
        Binary::Less => b" < ",
        Binary::LessOrEqual => b" <= ",
        Binary::Greater => b" > ",
        Binary::GreaterOrEqual => b" >= ",
        Binary::Add => b" + ",
        Binary::Subtract => b" - ",
        Binary::Multiply => b" * ",
        Binary::Divide => b" / ",
        Binary::Modulo => b" % ",
    }
}

impl Parser {
    /// `None` if the token does not fit here.
    fn accept(&mut self, token: Token<'_>) -> Option<()> {
        match self.stack.last() {
            Some(Symbol::Operand(_)) => self.after_operand(token),
            Some(Symbol::Absolute) if token != Token::Open => None,
            _ => self.before_operand(token),
        }
    }

    fn before_operand(&mut self, token: Token<'_>) -> Option<()> {
        match token {
            Token::Number(number) => {
                if self.push(Symbol::Operand(self.pieces.len())) {
                    self.code.push(Instruction::Number(number));
                    print_number(self.print(b""), number);
                }
            }
            Token::Variable(name) => {
                if self.push(Symbol::Operand(self.pieces.len())) {
                    self.code.push(Instruction::Variable(name.into()));
                    self.print(&[b"${", name, b"}"].concat());
                }
            }
            Token::Binary(Binary::Add) => self.push_prefix(Symbol::Sign, b"+("),
            Token::Binary(Binary::Subtract) => self.push_prefix(Symbol::Negate, b"-("),
            Token::Not => self.push_prefix(Symbol::Not, b"!("),
            // C prints two parentheses and closes one
            Token::Absolute => self.push_prefix(Symbol::Absolute, b"abs(("),
            Token::Open => {
                let function = matches!(self.stack.last(), Some(Symbol::Absolute));
                self.push_prefix(Symbol::Open, if function { b"" } else { b"(" });
            }
            _ => return None,
        }
        Some(())
    }

    fn after_operand(&mut self, token: Token<'_>) -> Option<()> {
        match token {
            Token::Binary(operator) => {
                self.reduce(precedence(operator));
                let at = self.code.len();
                let jump = match operator {
                    Binary::And => Some(Instruction::And(0)),
                    Binary::Or => Some(Instruction::Or(0)),
                    Binary::Divide | Binary::Modulo => Some(Instruction::Divisor(0)),
                    _ => None,
                };
                if self.push(Symbol::Binary(operator, jump.is_some().then_some(at))) {
                    self.code.extend(jump);
                    self.print(print_operator(operator));
                }
            }
            Token::Question => {
                self.reduce(2);
                if self.push(Symbol::Question(self.code.len())) {
                    self.code.push(Instruction::Unless(0));
                    self.print(b" ? ");
                }
            }
            Token::Colon => {
                self.reduce(0);
                let [.., Symbol::Question(condition), Symbol::Operand(_)] = self.stack[..] else {
                    return None;
                };
                if self.push(Symbol::Colon(self.code.len())) {
                    self.code.push(Instruction::Goto(0));
                    self.code[condition] = Instruction::Unless(self.code.len());
                    self.print(b" : ");
                }
            }
            Token::Close => {
                self.reduce(0);
                let [.., Symbol::Open, Symbol::Operand(_)] = self.stack[..] else {
                    return None;
                };
                if self.push(Symbol::Close) {
                    self.print(b")");
                    self.close();
                }
            }
            Token::Number(_) | Token::Variable(_) | Token::Not | Token::Absolute | Token::Open => {
                return None;
            }
        }
        Some(())
    }

    /// False if the stack was full: all that was read so far is forgotten, this symbol too.
    fn push(&mut self, symbol: Symbol) -> bool {
        if self.stack.len() == STACK_SIZE {
            *self = Self::default();
            return false;
        }
        self.stack.push(symbol);
        true
    }

    fn push_prefix(&mut self, symbol: Symbol, printed: &[u8]) {
        if self.push(symbol) {
            self.print(printed);
        }
    }

    fn print(&mut self, text: &[u8]) -> &mut Vec<u8> {
        self.pieces.push(Piece {
            parentheses: 0,
            text: text.to_vec(),
        });
        &mut self.pieces.last_mut().expect("pushed above").text
    }

    /// `( operand )` and `abs ( operand )` become an operand.
    fn close(&mut self) {
        let mut start = self.stack.len() - 3;
        if start > 0 && matches!(self.stack[start - 1], Symbol::Absolute) {
            start -= 1;
            self.code.push(Instruction::Absolute);
        }
        let Symbol::Operand(inside) = self.stack[self.stack.len() - 2] else {
            unreachable!("the caller has seen the operand");
        };
        // the function and the parenthesis print one piece each, before the first of the operand
        let pieces = self.stack.len() - 2 - start;
        self.stack.truncate(start);
        self.stack.push(Symbol::Operand(inside - pieces));
    }

    /// Completes the operations at the top of the stack that bind at least as strongly as `weakest`.
    fn reduce(&mut self, weakest: u8) {
        loop {
            match self.stack[..] {
                [
                    ..,
                    Symbol::Sign | Symbol::Negate | Symbol::Not,
                    Symbol::Operand(operand),
                ] => {
                    let length = self.stack.len();
                    match self.stack[length - 2] {
                        Symbol::Negate => self.code.push(Instruction::Negate),
                        Symbol::Not => self.code.push(Instruction::Not),
                        _ => {}
                    }
                    self.print(b")");
                    self.stack.truncate(length - 2);
                    self.stack.push(Symbol::Operand(operand - 1));
                }
                [
                    ..,
                    Symbol::Operand(left),
                    Symbol::Binary(operator, jump),
                    Symbol::Operand(_),
                ] if precedence(operator) >= weakest => {
                    self.code.push(match operator {
                        Binary::And | Binary::Or => Instruction::Truth,
                        _ => Instruction::Binary(operator),
                    });
                    if let Some(jump) = jump {
                        let end = self.code.len();
                        self.code[jump] = match operator {
                            Binary::And => Instruction::And(end),
                            Binary::Or => Instruction::Or(end),
                            _ => Instruction::Divisor(end),
                        };
                    }
                    self.pieces[left].parentheses += 1;
                    self.print(b")");
                    self.stack.truncate(self.stack.len() - 2);
                }
                [
                    ..,
                    Symbol::Operand(_),
                    Symbol::Question(_),
                    Symbol::Operand(_),
                    Symbol::Colon(jump),
                    Symbol::Operand(_),
                ] if weakest <= 1 => {
                    self.code[jump] = Instruction::Goto(self.code.len());
                    self.stack.truncate(self.stack.len() - 4);
                }
                _ => return,
            }
        }
    }
}
