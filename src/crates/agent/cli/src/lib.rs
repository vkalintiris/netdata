// SPDX-License-Identifier: GPL-3.0-or-later
//! `netdatacli`, and its protocol with the daemon, which uses this crate for its side. The client sends one command, and
//! says that this is all; the answer is `X<exit code>\0`, then the text, if there is one, after `O` for stdout or `E` for
//! stderr. The way is a socket on Unix and a named pipe on Windows.

#![forbid(unsafe_code)]

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use std::path::{Path, PathBuf};

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

pub use system::{channel, run_dir};

/// With the NUL of C.
pub const MAX_COMMAND: usize = 8192 - 1;

/// The code when nobody answered.
const NO_ANSWER: u8 = 255;

/// What a command answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub code: u8,
    pub text: Option<String>,
    /// The text is no error, whatever the code.
    pub informative: bool,
}

impl Answer {
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            code: 0,
            text: Some(text.into()),
            informative: true,
        }
    }

    pub fn failed(text: impl Into<String>) -> Self {
        Self {
            code: 1,
            text: Some(text.into()),
            informative: false,
        }
    }

    /// It did not work, and the log tells why.
    pub fn refused() -> Self {
        Self {
            code: 1,
            ..Self::silent()
        }
    }

    /// The answer of a daemon that is going away. C closes the socket, for which its client ends with 255.
    pub fn leaving() -> Self {
        Self {
            code: NO_ANSWER,
            ..Self::silent()
        }
    }

    /// It worked, and there is nothing to say.
    pub fn silent() -> Self {
        Self {
            code: 0,
            text: None,
            informative: true,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = format!("X{}\0", self.code).into_bytes();
        if let Some(text) = &self.text {
            bytes.push(if self.informative { b'O' } else { b'E' });
            bytes.extend_from_slice(text.as_bytes());
        }
        bytes
    }

    /// `None` when the daemon said nothing, or nothing that makes sense.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let end = bytes.iter().position(|b| *b == 0)?;
        let (code, rest) = bytes.split_at_checked(end)?;
        let code = std::str::from_utf8(code).ok()?.trim_start();
        let code = code.strip_prefix('X')?.parse().ok()?;
        let (text, informative) = match rest.get(1..)? {
            [] => (None, true),
            [b'O', text @ ..] => (Some(text), true),
            [b'E', text @ ..] => (Some(text), false),
            _ => return None,
        };
        Some(Self {
            code,
            text: text.map(|t| {
                let t = String::from_utf8_lossy(t);
                t.trim_end_matches('\0').to_owned()
            }),
            informative,
        })
    }
}

/// Ends a command and an answer on a pipe of Windows. On Unix each side closes the socket when it has said everything.
pub const END: u8 = 0;

/// Whether an answer that ends with [`END`] is there as a whole: it has one such byte after the code too.
#[cfg(any(windows, test))]
fn is_whole_answer(bytes: &[u8]) -> bool {
    let after_code = bytes.iter().position(|b| *b == END).map(|at| at + 1);
    after_code.is_some_and(|at| at < bytes.len()) && bytes.ends_with(&[END])
}

/// The pipe of Windows for a place. All that a name may not have becomes `-`, and case does not count, as in paths.
#[cfg(any(windows, test))]
fn pipe_name(place: &str) -> String {
    const PIPES: &str = r"\\.\pipe\";
    /// Windows allows 256 with the start. The end of a long path tells more than its start.
    const MOST: usize = 200;
    let place = place.replace('/', "\\");
    if let Some(name) = place.strip_prefix(PIPES) {
        return format!("{PIPES}{name}");
    }
    let name: Vec<char> = place
        .trim_end_matches('\\')
        .to_lowercase()
        .chars()
        .map(|c| if r"\:".contains(c) { '-' } else { c })
        .collect();
    let end = name.get(name.len().saturating_sub(MOST)..);
    format!("{PIPES}netdata-{}", String::from_iter(end.unwrap_or(&[])))
}

/// The [`channel`] of the daemon with the environment of this process, for a client.
pub fn channel_of_daemon() -> PathBuf {
    let variable = |name: &str| std::env::var(name).ok();
    let run_dir =
        run_dir(variable("NETDATA_RUN_DIR").as_deref(), None).unwrap_or_else(system::usual_run_dir);
    channel(variable("NETDATA_PIPENAME"), &run_dir)
}

/// Sends one command to the daemon behind `channel`. What goes wrong on the way is an answer too, with the code 255.
pub fn ask(channel: &Path, command: &str) -> Answer {
    let failed = |text: String| Answer {
        code: NO_ANSWER,
        ..Answer::failed(text)
    };
    let mut connection = match system::Connection::open(channel) {
        Ok(connection) => connection,
        Err(e) => {
            return failed(format!(
                "{e}\nCannot connect to '{}'.\n{}",
                channel.display(),
                system::advice(&e)
            ));
        }
    };
    let command = &command[..command.floor_char_boundary(MAX_COMMAND)];
    match connection.ask(command) {
        Err(e) => failed(format!("Cannot talk to the netdata service: {e}")),
        // a daemon that shuts down closes without an answer
        Ok(bytes) if bytes.is_empty() => Answer::leaving(),
        Ok(bytes) => Answer::decode(&bytes)
            .unwrap_or_else(|| failed("Syntax error, failed to parse command response.".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_survive_the_way() {
        for (answer, bytes) in [
            (Answer::ok("pong"), &b"X0\0Opong"[..]),
            (Answer::failed("bad"), b"X1\0Ebad"),
            (Answer::silent(), b"X0\0"),
        ] {
            assert_eq!(answer.encode(), bytes);
            assert_eq!(Answer::decode(bytes), Some(answer));
        }
        for bytes in [&b""[..], b"X1", b"Xa\0", b"hello\0", b"X0\0Zz"] {
            assert_eq!(Answer::decode(bytes), None);
        }
        // the C daemon ends the text with a NUL
        assert_eq!(Answer::decode(b"X0\0Opong\0"), Some(Answer::ok("pong")));
    }

    #[test]
    fn the_end_of_an_answer_is_seen() {
        for (bytes, whole) in [
            (&b""[..], false),
            (b"X0", false),
            (b"X0\0", false),
            (b"X0\0\0", true),
            (b"X0\0Opo", false),
            (b"X0\0Opong\0", true),
        ] {
            assert_eq!(is_whole_answer(bytes), whole, "{bytes:?}");
        }
    }

    #[test]
    fn a_place_has_one_pipe_however_it_is_written() {
        let usual = r"\\.\pipe\netdata-c--program files-netdata-tmp-netdata";
        for place in [
            r"C:\Program Files\Netdata\tmp\netdata",
            "c:/program files/netdata/tmp/netdata/",
        ] {
            assert_eq!(pipe_name(place), usual);
        }
        assert_eq!(pipe_name(r"\\.\pipe\mine"), r"\\.\pipe\mine");
        assert_eq!(pipe_name("//./pipe/Mine"), r"\\.\pipe\Mine");
        assert!(pipe_name(&"x".repeat(1000)).len() < 256);
    }
}
