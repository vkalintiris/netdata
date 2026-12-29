// SPDX-License-Identifier: GPL-3.0-or-later
//! The protocol between `netdatacli` and the daemon: the client sends one command and closes its side; the answer is
//! `X<exit code>\0`, then the text, if there is one, after `O` for stdout or `E` for stderr.

use std::path::{Path, PathBuf};

use crate::directories;

/// With the NUL of C.
pub const MAX_COMMAND: usize = 8192 - 1;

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
            code: 255,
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

/// The socket: `NETDATA_PIPENAME`, or a fixed name in the run directory.
pub fn socket_path(variable: Option<String>, run_dir: &Path) -> PathBuf {
    match variable.filter(|v| !v.is_empty()) {
        Some(path) => path.into(),
        None => run_dir.join("netdata.pipe"),
    }
}

/// [`socket_path`] of the daemon with the environment of this process, for a client.
pub fn socket_of_daemon() -> PathBuf {
    let variable = |name: &str| std::env::var(name).ok();
    let run_dir = directories::run_dir(variable("NETDATA_RUN_DIR").as_deref(), false)
        // where the daemon would make it
        .unwrap_or_else(|| "/run/netdata".into());
    socket_path(variable("NETDATA_PIPENAME"), &run_dir)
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
}
