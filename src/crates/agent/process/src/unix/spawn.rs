// SPDX-License-Identifier: GPL-3.0-or-later
//! `posix_spawn()` of a command. glibc starts the child without copying the memory of the daemon, so the cost does not
//! grow with the daemon and no helper process is needed for it.

use std::collections::BTreeMap;
use std::ffi::{CString, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

use nix::spawn::{
    PosixSpawnAttr, PosixSpawnFileActions, PosixSpawnFlags, posix_spawn, posix_spawnp,
};
use nix::sys::signal::SigSet;
use nix::unistd::Pid;

use super::descriptors;
use crate::command::{Command, Program, Stderr, Stdout};

fn environment(command: &Command) -> io::Result<Vec<CString>> {
    let variables: BTreeMap<OsString, OsString> = command.variables().collect();
    variables
        .into_iter()
        .map(|(mut line, value)| {
            line.push("=");
            line.push(value);
            c_string(line)
        })
        .collect()
}

/// Starts the command as the leader of a new process group.
pub(super) fn spawn(command: &Command) -> io::Result<Spawned> {
    let (program, line) = match &command.program {
        Program::File(path) => (path.as_path(), None),
        Program::Line(line) => (Path::new(super::SHELL), Some(line)),
    };
    let path = c_string(program.as_os_str().to_owned())?;
    let mut argv = vec![path.clone()];
    if let Some(line) = line {
        argv.push(c"-c".to_owned());
        argv.push(c_string(line.clone())?);
    }
    for arg in &command.args {
        argv.push(c_string(arg.clone())?);
    }
    let envp = environment(command)?;

    let mut actions = PosixSpawnFileActions::init()?;
    // the descriptors of the child, open until it has them
    let mut theirs: Vec<OwnedFd> = Vec::new();
    let mut give = |fd: OwnedFd, target: i32| -> io::Result<()> {
        // a clone is above stderr, so that the dup2 of one cannot overwrite the source of another
        let fd = fd.try_clone()?;
        actions.add_dup2(fd.as_raw_fd(), target)?;
        theirs.push(fd);
        Ok(())
    };
    let null = || -> io::Result<OwnedFd> {
        Ok(File::options()
            .read(true)
            .write(true)
            .open("/dev/null")?
            .into())
    };

    let mut inherited = Vec::new();
    let mut stdin = None;
    if command.stdin {
        let (read, write) = io::pipe()?;
        give(read.into(), 0)?;
        stdin = Some(OwnedFd::from(write));
    } else {
        give(null()?, 0)?;
    }
    let mut stdout = None;
    match command.stdout {
        Stdout::Null => give(null()?, 1)?,
        Stdout::Pipe => {
            let (read, write) = io::pipe()?;
            give(write.into(), 1)?;
            stdout = Some(OwnedFd::from(read));
        }
        Stdout::Inherit => inherited.push(1),
    }
    let mut stderr = None;
    match &command.stderr {
        Stderr::Null => give(null()?, 2)?,
        Stderr::Log(name) => {
            let (read, write) = io::pipe()?;
            give(write.into(), 2)?;
            stderr = Some((name.clone(), OwnedFd::from(read)));
        }
        Stderr::Inherit => inherited.push(2),
    }

    let only_theirs = descriptors::give_nothing_else(&mut actions, &inherited)?;
    let mut attr = PosixSpawnAttr::init()?;
    attr.set_flags(
        PosixSpawnFlags::POSIX_SPAWN_SETPGROUP
            | PosixSpawnFlags::POSIX_SPAWN_SETSIGDEF
            | PosixSpawnFlags::POSIX_SPAWN_SETSIGMASK
            | only_theirs,
    )?;
    attr.set_pgroup(Pid::from_raw(0))?;
    // an ignored signal and a blocked one both survive exec
    attr.set_sigmask(&SigSet::empty())?;
    attr.set_sigdefault(&SigSet::all())?;

    let pid = if program.as_os_str().as_bytes().contains(&b'/') {
        posix_spawn(path.as_c_str(), &actions, &attr, &argv, &envp)
    } else {
        posix_spawnp(&path, &actions, &attr, &argv, &envp)
    }?;

    Ok(Spawned {
        pid,
        stdin,
        stdout,
        stderr,
    })
}

/// A started process and the parent ends of its pipes.
pub(super) struct Spawned {
    pub(super) pid: Pid,
    pub(super) stdin: Option<OwnedFd>,
    pub(super) stdout: Option<OwnedFd>,
    pub(super) stderr: Option<(String, OwnedFd)>,
}

fn c_string(text: OsString) -> io::Result<CString> {
    CString::new(text.into_vec()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}
