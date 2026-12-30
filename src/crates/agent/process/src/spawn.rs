// SPDX-License-Identifier: GPL-3.0-or-later
//! What to start, and `posix_spawn()` of it. glibc starts the child without copying the memory of the daemon, so
//! the cost does not grow with the daemon and no helper process is needed for it.

use std::ffi::{CString, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use nix::spawn::{
    PosixSpawnAttr, PosixSpawnFileActions, PosixSpawnFlags, posix_spawn, posix_spawnp,
};
use nix::sys::signal::SigSet;
use nix::unistd::Pid;

use crate::sys;

/// What the child gets as its stdout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stdout {
    #[default]
    Null,
    Pipe,
    Inherit,
}

/// What the child gets as its stderr.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Stderr {
    Null,
    #[default]
    Inherit,
    /// Forwarded to the log line by line, under this name.
    Log(String),
}

/// A command to start. Stdin is `/dev/null`, stdout is discarded and stderr is that of the daemon, unless asked
/// otherwise. The environment is that of the daemon with the changes made here.
#[derive(Clone, Debug)]
pub struct Command {
    program: PathBuf,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    inherit_env: bool,
    pub(crate) stdin: bool,
    pub(crate) stdout: Stdout,
    pub(crate) stderr: Stderr,
    pub(crate) keeps_background: bool,
}

impl Command {
    /// A program without a `/` is searched for in the `PATH` of the daemon.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            inherit_env: true,
            stdin: false,
            stdout: Stdout::default(),
            stderr: Stderr::default(),
            keeps_background: false,
        }
    }

    /// A line for `/bin/sh`, as C runs plugins and scripts.
    pub fn shell(line: impl Into<OsString>) -> Self {
        let mut command = Self::new("/bin/sh");
        command.arg("-c").arg(line.into());
        command
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    pub fn args<I: IntoIterator<Item = S>, S: AsRef<OsStr>>(&mut self, args: I) -> &mut Self {
        for arg in args {
            self.arg(arg);
        }
        self
    }

    pub fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.env
            .push((name.as_ref().to_owned(), value.as_ref().to_owned()));
        self
    }

    pub fn envs<I, K, V>(&mut self, variables: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        for (name, value) in variables {
            self.env(name, value);
        }
        self
    }

    /// Starts from an empty environment instead of that of the daemon.
    pub fn env_clear(&mut self) -> &mut Self {
        self.inherit_env = false;
        self.env.clear();
        self
    }

    pub fn stdin_pipe(&mut self) -> &mut Self {
        self.stdin = true;
        self
    }

    pub fn stdout(&mut self, stdout: Stdout) -> &mut Self {
        self.stdout = stdout;
        self
    }

    pub fn stderr(&mut self, stderr: Stderr) -> &mut Self {
        self.stderr = stderr;
        self
    }

    /// Lets what the command leaves in the background finish after the command has exited. Meant for scripts of the
    /// user, which may send a notification that way. A command that is stopped still loses its whole group.
    pub fn keep_background(&mut self) -> &mut Self {
        self.keeps_background = true;
        self
    }

    fn environment(&self) -> io::Result<Vec<CString>> {
        let mut variables: std::collections::BTreeMap<OsString, OsString> = if self.inherit_env {
            std::env::vars_os().collect()
        } else {
            Default::default()
        };
        variables.extend(self.env.iter().cloned());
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
    pub(crate) fn start(&self) -> io::Result<Started> {
        let program = c_string(self.program.clone().into_os_string())?;
        let mut argv = vec![program.clone()];
        for arg in &self.args {
            argv.push(c_string(arg.clone())?);
        }
        let envp = self.environment()?;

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

        let mut stdin = None;
        if self.stdin {
            let (read, write) = io::pipe()?;
            give(read.into(), 0)?;
            stdin = Some(OwnedFd::from(write));
        } else {
            give(null()?, 0)?;
        }
        let mut stdout = None;
        match self.stdout {
            Stdout::Null => give(null()?, 1)?,
            Stdout::Pipe => {
                let (read, write) = io::pipe()?;
                give(write.into(), 1)?;
                stdout = Some(OwnedFd::from(read));
            }
            Stdout::Inherit => {}
        }
        let mut stderr = None;
        match &self.stderr {
            Stderr::Null => give(null()?, 2)?,
            Stderr::Log(name) => {
                let (read, write) = io::pipe()?;
                give(write.into(), 2)?;
                stderr = Some((name.clone(), OwnedFd::from(read)));
            }
            Stderr::Inherit => {}
        }

        let mut attr = PosixSpawnAttr::init()?;
        attr.set_flags(
            PosixSpawnFlags::POSIX_SPAWN_SETPGROUP
                | PosixSpawnFlags::POSIX_SPAWN_SETSIGDEF
                | PosixSpawnFlags::POSIX_SPAWN_SETSIGMASK,
        )?;
        attr.set_pgroup(Pid::from_raw(0))?;
        // an ignored signal and a blocked one both survive exec
        attr.set_sigmask(&SigSet::empty())?;
        attr.set_sigdefault(&SigSet::all())?;

        sys::close_others_on_exec();
        let pid = if self.program.as_os_str().as_bytes().contains(&b'/') {
            posix_spawn(program.as_c_str(), &actions, &attr, &argv, &envp)
        } else {
            posix_spawnp(&program, &actions, &attr, &argv, &envp)
        }?;

        Ok(Started {
            pid,
            stdin,
            stdout,
            stderr,
        })
    }
}

/// A started process and the parent ends of its pipes.
pub(crate) struct Started {
    pub(crate) pid: Pid,
    pub(crate) stdin: Option<OwnedFd>,
    pub(crate) stdout: Option<OwnedFd>,
    pub(crate) stderr: Option<(String, OwnedFd)>,
}

fn c_string(text: OsString) -> io::Result<CString> {
    CString::new(text.into_vec()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}
