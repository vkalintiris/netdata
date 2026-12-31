// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads one file, after all privileges are gone, for a caller that has more rights than the file is to be read with.
//!
//! - `--file-reader read regular|stream <limit in bytes, 0 for none> <path>` writes the content to stdout. `regular`
//!   refuses all but regular files; `stream` may wait for a writer, as reading a pipe does.
//! - `--file-reader stat <path>` writes when the file was changed: seconds, a space, nanoseconds.
//!
//! The last line of stderr is `NDFILE <result> <errno>`. The caller may use what it read only after `NDFILE 0 0` and
//! exit code 0. The path and the content are in no message.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

use exec_helpers::complain;
use nix::fcntl::OFlag;

#[derive(Debug, PartialEq)]
pub enum FileRequest {
    Read {
        path: PathBuf,
        /// Refuse everything but regular files.
        only_regular: bool,
        limit: Option<u64>,
    },
    ModificationTime(PathBuf),
}

/// Why a file could not be read. The Go reader knows the numbers.
#[derive(Debug)]
enum Failure {
    Open(io::Error),
    Stat(io::Error),
    Read(io::Error),
    Close(nix::Error),
    NotRegular,
    TooLarge,
    /// Nobody reads stdout any more. There is nobody to tell a result either.
    Output,
}

impl FileRequest {
    pub fn parse(arguments: &[OsString]) -> Option<Self> {
        match arguments {
            [action, path] if action == "stat" => Some(Self::ModificationTime(path.into())),
            [action, kind, limit, path] if action == "read" => Some(Self::Read {
                path: path.into(),
                only_regular: match kind.to_str()? {
                    "regular" => true,
                    "stream" => false,
                    _ => return None,
                },
                limit: parse_limit(limit.to_str()?)?,
            }),
            _ => None,
        }
    }
}

/// Digits only: `parse()` would also take a sign. The outer `None` is an error, the inner one "no limit".
fn parse_limit(text: &str) -> Option<Option<u64>> {
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let limit = text.parse().ok()?;
    Some((limit > 0).then_some(limit))
}

/// Serves the request and returns the exit code.
pub fn run(request: &FileRequest) -> u8 {
    let result = match request {
        FileRequest::ModificationTime(path) => write_modification_time(path),
        FileRequest::Read {
            path,
            only_regular,
            limit,
        } => copy_file(path, *only_regular, *limit),
    };
    let (result, errno) = match &result {
        Ok(()) => (0, 0),
        Err(Failure::Open(error)) => (1, errno_of(error)),
        Err(Failure::Stat(error)) => (2, errno_of(error)),
        Err(Failure::Read(error)) => (3, errno_of(error)),
        Err(Failure::Close(error)) => (4, *error as i32),
        Err(Failure::NotRegular) => (5, 0),
        Err(Failure::TooLarge) => (6, 0),
        Err(Failure::Output) => return 1,
    };
    complain(format_args!("NDFILE {result} {errno}"));
    u8::from(result != 0)
}

fn errno_of(error: &io::Error) -> i32 {
    error.raw_os_error().unwrap_or(0)
}

fn write_modification_time(path: &PathBuf) -> Result<(), Failure> {
    let status = fs::metadata(path).map_err(Failure::Stat)?;
    let line = format!("{} {}\n", status.mtime(), status.mtime_nsec());
    stdout()?
        .write_all(line.as_bytes())
        .map_err(|_| Failure::Output)
}

fn copy_file(path: &PathBuf, only_regular: bool, limit: Option<u64>) -> Result<(), Failure> {
    // Without waiting for a writer: a pipe is refused only after it was opened.
    let flags = if only_regular {
        OFlag::O_NONBLOCK
    } else {
        OFlag::empty()
    };
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits())
        .open(path)
        .map_err(Failure::Open)?;
    if only_regular {
        let status = file.metadata().map_err(Failure::Stat)?;
        if !status.is_file() {
            return Err(Failure::NotRegular);
        }
        if limit.is_some_and(|limit| status.len() > limit) {
            return Err(Failure::TooLarge);
        }
    }
    copy(&mut file, &mut stdout()?, limit)?;
    // Some network filesystems tell of an error only here.
    nix::unistd::close(file).map_err(Failure::Close)
}

/// Copies until the end. The size is counted here too: a file can grow, and those of `/proc` say that they are empty.
/// Of data beyond the limit nothing is written.
fn copy(from: &mut impl Read, to: &mut impl Write, limit: Option<u64>) -> Result<(), Failure> {
    let mut buffer = [0; 32 * 1024];
    let mut left = limit;
    loop {
        let count = match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(Failure::Read(error)),
        };
        if let Some(left) = &mut left {
            *left = left.checked_sub(count as u64).ok_or(Failure::TooLarge)?;
        }
        let data = buffer.get(..count).unwrap_or_default();
        to.write_all(data).map_err(|_| Failure::Output)?;
    }
}

/// Stdout without the buffer of the standard library, which would also hide that it cannot be written.
fn stdout() -> Result<File, Failure> {
    let copy = io::stdout().as_fd().try_clone_to_owned();
    copy.map(File::from).map_err(|_| Failure::Output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> Option<FileRequest> {
        let arguments: Vec<OsString> = arguments.iter().map(OsString::from).collect();
        FileRequest::parse(&arguments)
    }

    #[test]
    fn requests_have_fixed_places() {
        assert_eq!(
            parse(&["stat", "-"]),
            Some(FileRequest::ModificationTime("-".into()))
        );
        assert_eq!(
            parse(&["read", "regular", "0010", "/x"]),
            Some(FileRequest::Read {
                path: "/x".into(),
                only_regular: true,
                limit: Some(10)
            })
        );
        assert_eq!(
            parse(&["read", "stream", "0", ""]),
            Some(FileRequest::Read {
                path: "".into(),
                only_regular: false,
                limit: None
            })
        );
        for bad in [
            &[][..],
            &["stat"],
            &["stat", "/x", "y"],
            &["read", "x", "0", "/x"],
            &["read", "stream", "0"],
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
        for limit in ["", "-1", "+1", " 1", "1 ", "0x10", "18446744073709551616"] {
            assert_eq!(parse(&["read", "regular", limit, "/x"]), None, "{limit:?}");
        }
    }

    #[test]
    fn a_limit_counts_what_is_read() {
        let data = vec![7; 70_000];
        let copied = |limit| {
            let mut out = Vec::new();
            copy(&mut data.as_slice(), &mut out, limit)
                .map(|()| out.len())
                .map_err(|_| ())
        };
        assert_eq!(copied(None), Ok(70_000));
        assert_eq!(copied(Some(70_000)), Ok(70_000));
        assert_eq!(copied(Some(69_999)), Err(()));
        assert_eq!(copied(Some(1)), Err(()));
    }
}
