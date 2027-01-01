// SPDX-License-Identifier: GPL-3.0-or-later
//! The command line. Windows hands a program one text, and the program splits it: nearly all of them by the rules of the C
//! runtime of Microsoft, and `cmd.exe` by its own.

const QUOTE: u16 = b'"' as u16;
const BACKSLASH: u16 = b'\\' as u16;
const PERCENT: u16 = b'%' as u16;
const SPACE: u16 = b' ' as u16;

fn ascii(text: &str) -> impl Iterator<Item = u16> {
    text.bytes().map(u16::from)
}

/// The line for a program and its arguments. A file name cannot have a quote in it, so the first word needs no escapes.
pub(crate) fn command_line<'a>(program: &[u16], args: impl Iterator<Item = &'a [u16]>) -> Vec<u16> {
    let mut line = vec![QUOTE];
    line.extend_from_slice(program);
    line.push(QUOTE);
    for arg in args {
        line.push(SPACE);
        push(&mut line, arg);
    }
    line
}

/// Backslashes are escapes only before a quote, where each has to be doubled; that includes the quote at the end.
fn push(line: &mut Vec<u16>, arg: &[u16]) {
    let plain = |c: &u16| *c > SPACE && *c != QUOTE;
    if !arg.is_empty() && arg.iter().all(plain) {
        line.extend_from_slice(arg);
        return;
    }
    line.push(QUOTE);
    let mut backslashes = 0;
    for &c in arg {
        if c == BACKSLASH {
            backslashes += 1;
        } else {
            if c == QUOTE {
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = 0;
        }
        line.push(c);
    }
    line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
    line.push(QUOTE);
}

/// The line with which `cmd.exe` runs a batch file. `None` when an argument has an end of line in it, which would end the
/// command: there is no way to write one.
///
/// `cmd.exe` replaces `%NAME%` also between quotes. `%cd:~,%` is an empty text, and with it before each `%` no name is left
/// between two of them. Without this an argument, which may come from a user or an alert, could run any command
/// (CVE-2024-24576); it is how the standard library of Rust does it.
pub(crate) fn batch_line<'a>(
    cmd: &[u16],
    script: &[u16],
    args: impl Iterator<Item = &'a [u16]>,
) -> Option<Vec<u16>> {
    let mut line = vec![QUOTE];
    line.extend_from_slice(cmd);
    // extensions on for `%cd:~,%`, no `!NAME!`, no commands from the registry
    line.extend(ascii("\" /e:ON /v:OFF /d /c \"\""));
    // the name of a file has no quote in it
    for &c in script {
        push_literally(&mut line, c);
    }
    line.push(QUOTE);
    for arg in args {
        line.push(SPACE);
        push_for_batch(&mut line, arg)?;
    }
    line.push(QUOTE);
    Some(line)
}

/// So that `cmd.exe` replaces nothing.
fn push_literally(line: &mut Vec<u16>, c: u16) {
    if c == PERCENT {
        line.extend(ascii("%%cd:~,"));
    }
    line.push(c);
}

/// Only what needs quotes gets them: a script sees them in `%1`.
fn push_for_batch(line: &mut Vec<u16>, arg: &[u16]) -> Option<()> {
    let plain = |c: &u16| {
        u8::try_from(*c).map_or(*c > 0x9F, |c| {
            c.is_ascii_alphanumeric() || br"#$*+-./:?@\_".contains(&c)
        })
    };
    let quoted = arg.last().is_none_or(|last| *last == BACKSLASH) || !arg.iter().all(plain);
    if quoted {
        line.push(QUOTE);
    }
    let mut backslashes = 0;
    for &c in arg {
        match c {
            0 | 0x0A | 0x0D => return None,
            BACKSLASH => backslashes += 1,
            // two quotes are one for `cmd.exe`, and for a program that gets the argument from the script
            QUOTE => {
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
                line.push(QUOTE);
                backslashes = 0;
            }
            _ => backslashes = 0,
        }
        push_literally(line, c);
    }
    if quoted {
        line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
        line.push(QUOTE);
    }
    Some(())
}
