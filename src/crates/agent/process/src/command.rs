// SPDX-License-Identifier: GPL-3.0-or-later
//! What to start. How it is started is in the modules of the systems.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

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

/// What a command runs.
#[derive(Clone, Debug)]
pub(crate) enum Program {
    File(PathBuf),
    /// A line for the shell.
    Line(OsString),
}

/// A command to start. Stdin is empty, stdout is discarded and stderr is that of the daemon, unless asked
/// otherwise. The environment is that of the daemon with the changes made here.
#[derive(Clone, Debug)]
pub struct Command {
    pub(crate) program: Program,
    pub(crate) args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    inherit_env: bool,
    pub(crate) stdin: bool,
    pub(crate) stdout: Stdout,
    pub(crate) stderr: Stderr,
    pub(crate) keeps_background: bool,
}

impl Command {
    /// A program or a script. A name without a directory is searched for in the `PATH` of the daemon. Windows starts only
    /// programs by itself; there the interpreter of a script is chosen here, by the name of the file or its first line.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self::with(Program::File(program.into()))
    }

    /// A line for the [shell](crate::shell), as C runs plugins and scripts. It takes no arguments beside it. On Windows a
    /// line that only names a program or script of Windows and its arguments needs no shell, see `rules::line`.
    pub fn shell(line: impl Into<OsString>) -> Self {
        Self::with(Program::Line(line.into()))
    }

    fn with(program: Program) -> Self {
        Self {
            program,
            args: Vec::new(),
            env: Vec::new(),
            inherit_env: true,
            stdin: false,
            stdout: Stdout::default(),
            stderr: Stderr::default(),
            keeps_background: false,
        }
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

    /// All variables of the child; a later one replaces an earlier one of the same name.
    pub(crate) fn variables(&self) -> impl Iterator<Item = (OsString, OsString)> {
        let inherited = self.inherit_env.then(std::env::vars_os);
        inherited
            .into_iter()
            .flatten()
            .chain(self.env.iter().cloned())
    }
}
