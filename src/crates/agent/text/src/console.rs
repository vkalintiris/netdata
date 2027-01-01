// SPDX-License-Identifier: GPL-3.0-or-later
//! Bytes to a console window of Windows. Its standard library takes only UTF-8 there and refuses the whole write
//! otherwise, which would lose a line of a log in an older code page. Files and pipes take any bytes.

use std::io::{self, Write};

/// A stream that, when it is a console, shows what is not UTF-8 as U+FFFD. Each write must end where a character
/// does.
pub struct ConsoleSafe<W> {
    stream: W,
    is_console: bool,
}

impl<W> ConsoleSafe<W> {
    pub fn new(stream: W, is_console: bool) -> Self {
        Self { stream, is_console }
    }
}

impl<W: Write> Write for ConsoleSafe<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if !self.is_console {
            return self.stream.write(bytes);
        }
        self.stream
            .write_all(String::from_utf8_lossy(bytes).as_bytes())?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_console_gets_text_instead_of_the_bytes() {
        let written = |is_console| {
            let mut out = Vec::new();
            let mut stream = ConsoleSafe::new(&mut out, is_console);
            stream.write_all(b"a=caf\xe9\n").unwrap();
            out
        };
        assert_eq!(written(false), b"a=caf\xe9\n");
        assert_eq!(written(true), "a=caf\u{fffd}\n".as_bytes());
    }
}
