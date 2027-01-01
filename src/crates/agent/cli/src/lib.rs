// SPDX-License-Identifier: GPL-3.0-or-later
//! `netdatacli`, and its protocol with the daemon, which uses this crate for its side: the client sends one command and closes its side; the answer is
//! `X<exit code>\0`, then the text, if there is one, after `O` for stdout or `E` for stderr.

#![forbid(unsafe_code)]

use std::fs::{self, DirBuilder};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use nix::unistd::{AccessFlags, access};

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
    let run_dir = run_dir(variable("NETDATA_RUN_DIR").as_deref(), None)
        // where the daemon would make it
        .unwrap_or_else(|| {
            let parent = nd_sys::unix::RUN_DIRECTORIES.first().unwrap_or(&"/run");
            Path::new(parent).join("netdata")
        });
    socket_path(variable("NETDATA_PIPENAME"), &run_dir)
}

fn make(dir: &Path, mode: u32) -> io::Result<()> {
    DirBuilder::new().mode(mode).create(dir)
}

fn writable(dir: &Path) -> bool {
    dir.is_dir() && access(dir, AccessFlags::W_OK).is_ok()
}

/// The directory of the pid file and of the socket for commands. The daemon gives in `create` who it
/// will run as, and gets one that is made if need be; `netdatacli` only searches.
pub fn run_dir(environment: Option<&str>, create: Option<u32>) -> Option<PathBuf> {
    let user = create;
    let create = user.is_some();
    let good = |dir: &Path| {
        if create { writable(dir) } else { dir.is_dir() }
    };
    if let Some(dir) = environment.filter(|d| !d.is_empty()).map(PathBuf::from)
        && good(&dir)
    {
        return Some(dir);
    }
    for parent in nd_sys::unix::RUN_DIRECTORIES {
        let dir = Path::new(parent).join("netdata");
        if create && !dir.exists() && writable(Path::new(parent)) {
            let _ = make(&dir, 0o755);
        }
        if good(&dir) {
            return Some(dir);
        }
    }
    let dir = PathBuf::from("/tmp/netdata");
    if create && !dir.exists() {
        let _ = make(&dir, 0o755);
    }
    // anybody can make a directory in /tmp: one of somebody else would get our files
    let is_ours = |uid| uid == nix::unistd::geteuid().as_raw() || Some(uid) == user;
    let ours =
        fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && (!create || is_ours(m.uid())));
    (ours && good(&dir)).then_some(dir)
}

/// Sends one command to the daemon behind `socket`. What goes wrong on the way is an answer too, with the code 255.
pub fn ask(socket: &Path, command: &str) -> Answer {
    let failed = |text: String| Answer {
        code: NO_ANSWER,
        ..Answer::failed(text)
    };
    let mut stream = match UnixStream::connect(socket) {
        Ok(stream) => stream,
        Err(e) => {
            return failed(format!(
                "{e}\nCannot connect to '{}'.\nMake sure the netdata service is running.",
                socket.display()
            ));
        }
    };
    let command = &command[..command.floor_char_boundary(MAX_COMMAND)];
    let mut talk = || {
        stream.write_all(command.as_bytes())?;
        stream.shutdown(std::net::Shutdown::Write)?;
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer)?;
        io::Result::Ok(answer)
    };
    match talk() {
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
    fn the_run_directory_of_the_environment_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        assert_eq!(run_dir(Some(path), Some(0)).as_deref(), Some(dir.path()));
        assert_ne!(
            run_dir(Some("/nonexistent"), None).as_deref(),
            Some(Path::new("/nonexistent"))
        );
    }
}
