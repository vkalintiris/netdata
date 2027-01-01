// SPDX-License-Identifier: GPL-3.0-or-later
//! Which program runs a command, and its command line.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read as _};
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf, absolute};

use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

use super::can_start;
use crate::command::{Command, Program};
use crate::rules::arguments::{batch_line, command_line};
use crate::rules::line;
use crate::rules::paths::{Kind, kind};

pub(super) struct Launch {
    /// Ends in zero.
    pub application: Vec<u16>,
    /// Ends in zero.
    pub line: Vec<u16>,
}

fn invalid(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, text)
}

impl Launch {
    /// Both texts without their zero.
    fn new(application: &Path, mut line: Vec<u16>) -> io::Result<Self> {
        let mut application = units(application);
        if application.contains(&0) || line.contains(&0) {
            return Err(invalid("a command has a zero in it"));
        }
        application.push(0);
        line.push(0);
        Ok(Self { application, line })
    }

    fn program(application: &Path, args: &[OsString]) -> io::Result<Self> {
        let args: Vec<_> = args.iter().map(units).collect();
        let args = args.iter().map(Vec::as_slice);
        Self::new(application, command_line(&units(application), args))
    }
}

/// In UTF-16, without a zero at the end.
fn units(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().collect()
}

pub(super) fn launch(command: &Command) -> io::Result<Launch> {
    match &command.program {
        Program::File(path) => file(path, &command.args),
        Program::Line(_) if !command.args.is_empty() => {
            Err(invalid("a shell line takes no arguments beside it"))
        }
        Program::Line(line) => {
            let line = line
                .to_str()
                .ok_or_else(|| invalid("a shell line is not valid Unicode"))?;
            let words = line::command(line);
            let (program, args) = words
                .split_first()
                .ok_or_else(|| invalid("a line names no program"))?;
            let program = Path::new(program);
            if !can_start(program) {
                return Err(unsupported(program));
            }
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            file(program, &args)
        }
    }
}

fn unsupported(path: &Path) -> io::Error {
    invalid(&format!(
        "'{}' is no program (.exe, .com) and no script of Windows (.ps1, .bat, .cmd)",
        path.display()
    ))
}

fn file(path: &Path, args: &[OsString]) -> io::Result<Launch> {
    let path = find(path)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let Some(kind) = kind(&name, |with| starts_with(&path, with)) else {
        return Err(unsupported(&path));
    };
    match kind {
        Kind::Program => Launch::program(&path, args),
        Kind::PowerShell => {
            let powershell = system_directory()?.join(r"WindowsPowerShell\v1.0\powershell.exe");
            // `-File` runs nothing that is in an argument. But `-name` is a parameter for a script that has parameters, and
            // `-name:value` arrives as two. A question would wait for an answer for ever
            let mut all: Vec<OsString> = ["-NoProfile", "-NonInteractive"]
                .into_iter()
                .chain(["-ExecutionPolicy", "Bypass", "-File"])
                .map(OsString::from)
                .collect();
            all.push(path.into());
            all.extend_from_slice(args);
            Launch::program(&powershell, &all)
        }
        Kind::Batch => {
            let cmd = system_directory()?.join("cmd.exe");
            let args: Vec<_> = args.iter().map(units).collect();
            let args = args.iter().map(Vec::as_slice);
            let line = batch_line(&units(&cmd), &units(&path), args).ok_or_else(|| {
                invalid("an argument of a batch file cannot have an end of line in it")
            })?;
            Launch::new(&cmd, line)
        }
    }
}

/// The file of a program, whose name may lack the `.exe`. Only the directories of `PATH` are searched: Windows would look
/// into the current directory too, where anybody may have put something.
fn find(program: &Path) -> io::Result<PathBuf> {
    let mut with_extension = program.as_os_str().to_owned();
    with_extension.push(".exe");
    let names = [program, Path::new(&with_extension)];
    let in_directory = |directory: &Path| {
        let mut files = names.iter().map(|name| directory.join(name));
        files.find(|file| file.is_file())
    };
    let has_directory = program
        .parent()
        .is_some_and(|parent| !parent.as_os_str().is_empty());
    let found = if has_directory {
        in_directory(Path::new(""))
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path)
            .filter(|directory| directory.is_absolute())
            .find_map(|directory| in_directory(&directory))
    };
    // a dot or space at the end goes too, as Windows opens the file without it: `x.bat.` is a batch file
    found.map(absolute).unwrap_or_else(|| {
        let text = format!("there is no program '{}'", program.display());
        Err(io::Error::new(io::ErrorKind::NotFound, text))
    })
}

fn starts_with(path: &Path, start: &[u8]) -> bool {
    let mut read = Vec::new();
    let result =
        File::open(path).and_then(|file| file.take(start.len() as u64).read_to_end(&mut read));
    result.is_ok() && read == start
}

/// Where Windows has its own programs, whatever the variables say.
fn system_directory() -> io::Result<PathBuf> {
    let mut buffer = [0; 260];
    // SAFETY: the buffer has the size that is told
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
    match buffer.get(..length as usize) {
        Some([]) | None => Err(io::Error::last_os_error()),
        Some(path) => Ok(OsString::from_wide(path).into()),
    }
}
