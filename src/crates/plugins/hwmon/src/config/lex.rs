// SPDX-License-Identifier: GPL-3.0-or-later
//! Cuts a configuration file into statements: a keyword and its words, one line each, unless the
//! line ends with a backslash.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Keyword {
    Bus,
    Chip,
    Label,
    Compute,
    Ignore,
    Set,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Token {
    /// A bare word, or any text in double quotes.
    Name(String),
    Number(f64),
    Symbol(u8),
}

/// Why a line is no statement, with its keyword if that much was understood: a broken `chip` line
/// still ends the block above it.
pub(super) type Broken = (Option<Keyword>, &'static str);

pub(super) struct Statement {
    pub line: u32,
    pub content: Result<(Keyword, Vec<Token>), Broken>,
}

pub(super) struct Lexer<'a> {
    text: &'a [u8],
    line: u32,
}

fn is_blank(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | 0x0b | 0x0c)
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

impl<'a> Lexer<'a> {
    pub fn new(text: &'a [u8]) -> Lexer<'a> {
        Lexer { text, line: 1 }
    }

    fn peek(&self) -> Option<u8> {
        self.text.first().copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let (&first, rest) = self.text.split_first()?;
        self.text = rest;
        if first == b'\n' {
            self.line += 1;
        }
        Some(first)
    }

    fn take_while(&mut self, wanted: impl Fn(u8) -> bool) -> &'a [u8] {
        let end = self
            .text
            .iter()
            .position(|&b| !wanted(b))
            .unwrap_or(self.text.len());
        let (taken, rest) = self.text.split_at_checked(end).unwrap_or((self.text, &[]));
        self.text = rest;
        taken
    }

    /// Past the end of the line, where the next statement can begin.
    fn skip_line(&mut self) {
        self.take_while(|b| b != b'\n');
        self.bump();
    }

    fn keyword(&mut self) -> Result<Keyword, &'static str> {
        match self.take_while(|b| b.is_ascii_lowercase()) {
            b"bus" => Ok(Keyword::Bus),
            b"chip" => Ok(Keyword::Chip),
            b"label" => Ok(Keyword::Label),
            b"compute" => Ok(Keyword::Compute),
            b"ignore" => Ok(Keyword::Ignore),
            b"set" => Ok(Keyword::Set),
            _ => Err("unknown keyword"),
        }
    }

    /// The words up to the end of the statement, which is consumed.
    fn words(&mut self) -> Result<Vec<Token>, &'static str> {
        let mut words = Vec::new();
        loop {
            self.take_while(is_blank);
            let Some(next) = self.peek() else {
                return Ok(words);
            };
            match next {
                b'\n' => {
                    self.bump();
                    return Ok(words);
                }
                b'#' => {
                    self.skip_line();
                    return Ok(words);
                }
                b'\\' => {
                    self.bump();
                    self.take_while(is_blank);
                    if self.peek() != Some(b'\n') {
                        return Err("a backslash continues a line only at its end");
                    }
                    self.bump();
                }
                b'"' => {
                    self.bump();
                    words.push(Token::Name(self.quoted()?));
                }
                b'+' | b'-' | b'*' | b'/' | b'(' | b')' | b',' | b'@' | b'^' | b'`' => {
                    self.bump();
                    words.push(Token::Symbol(next));
                }
                b if is_word(b) || b == b'.' => words.push(self.word()?),
                _ => return Err("unexpected character"),
            }
        }
    }

    /// A number or a name, whichever is longer; a number if both fit (`12` but `12V`).
    fn word(&mut self) -> Result<Token, &'static str> {
        let digits = |text: &[u8]| text.iter().take_while(|b| b.is_ascii_digit()).count();
        let whole = digits(self.text);
        let mut number = whole;
        let mut open_point = 0;
        if self.text.get(whole) == Some(&b'.') {
            match digits(self.text.get(whole + 1..).unwrap_or_default()) {
                0 => open_point = whole + 1,
                fraction => number = whole + 1 + fraction,
            }
        }
        let name = self.text.iter().take_while(|&&b| is_word(b)).count();

        let length = number.max(name);
        if length == 0 || open_point > length {
            return Err("a number cannot end with a point");
        }
        let (word, rest) = self
            .text
            .split_at_checked(length)
            .unwrap_or((self.text, &[]));
        self.text = rest;
        let word = String::from_utf8_lossy(word);
        if number >= name
            && let Ok(value) = word.parse()
        {
            return Ok(Token::Number(value));
        }
        Ok(Token::Name(word.into_owned()))
    }

    /// The rest of a quoted string, with the escapes of C.
    fn quoted(&mut self) -> Result<String, &'static str> {
        const UNCLOSED: &str = "a double quote is not closed";
        let mut bytes = Vec::new();
        loop {
            match self.peek() {
                None | Some(b'\n') => return Err(UNCLOSED),
                Some(_) => {}
            }
            match self.bump() {
                Some(b'"') => break,
                Some(b'\\') => {
                    if self.peek() == Some(b'\n') {
                        return Err(UNCLOSED);
                    }
                    bytes.push(match self.bump() {
                        Some(b'a') => 0x07,
                        Some(b'b') => 0x08,
                        Some(b'f') => 0x0c,
                        Some(b'n') => b'\n',
                        Some(b'r') => b'\r',
                        Some(b't') => b'\t',
                        Some(b'v') => 0x0b,
                        Some(other) => other,
                        None => b'\\',
                    });
                }
                Some(other) => bytes.push(other),
                None => return Err(UNCLOSED),
            }
        }
        if self.peek() == Some(b'"') {
            return Err("quoted strings must be separated by blanks");
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

impl Iterator for Lexer<'_> {
    type Item = Statement;

    fn next(&mut self) -> Option<Statement> {
        loop {
            self.take_while(is_blank);
            match self.peek()? {
                b'\n' => {
                    self.bump();
                }
                b'#' => self.skip_line(),
                _ => break,
            }
        }

        let line = self.line;
        let content = match self.keyword() {
            Ok(keyword) => match self.words() {
                Ok(words) => Ok((keyword, words)),
                Err(message) => Err((Some(keyword), message)),
            },
            Err(message) => Err((None, message)),
        };
        // After an error the rest of the line is noise. An error never consumes its line end.
        if content.is_err() {
            self.skip_line();
        }
        Some(Statement { line, content })
    }
}
