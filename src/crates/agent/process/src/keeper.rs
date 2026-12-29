// SPDX-License-Identifier: GPL-3.0-or-later
//! The keeper: a shell that ends the process groups of the children when the daemon is gone.

use std::collections::HashSet;
use std::io::{self, Write as _};
use std::sync::{Mutex, PoisonError};

use nix::unistd::Pid;

use crate::spawn::Command;
use crate::sys;

/// Reads `+ group` and `- group` lines until the daemon closes the pipe, then ends what is listed: SIGTERM, two
/// seconds of grace as in C, SIGKILL. It ignores the signals that stop a service, so that it outlives the daemon.
const SCRIPT: &str = r#"
trap '' HUP INT QUIT TERM PIPE
groups=' '
while read -r op id; do
    case $op in
        +) groups="$groups$id " ;;
        -) case $groups in *" $id "*) groups="${groups%% $id *} ${groups#* $id }" ;; esac ;;
    esac
done
left=
for id in $groups; do
    kill -s TERM -- "-$id" 2>/dev/null && left=1
done
[ -n "$left" ] || exit 0
sleep 2
for id in $groups; do
    kill -s KILL -- "-$id" 2>/dev/null
done
"#;

struct Shell {
    pid: Pid,
    pipe: io::PipeWriter,
}

impl Shell {
    fn start() -> io::Result<Self> {
        let mut command = Command::shell(SCRIPT);
        command.arg("netdata-keeper").stdin_pipe();
        let started = command.start()?;
        let pipe = started
            .stdin
            .ok_or_else(|| io::Error::other("the keeper has no pipe"))?;
        Ok(Self {
            pid: started.pid,
            pipe: pipe.into(),
        })
    }

    fn tell(&mut self, op: char, group: Pid) -> io::Result<()> {
        // one write, so that a line is never seen in part
        let line = format!("{op} {group}\n");
        self.pipe.write_all(line.as_bytes())
    }

    /// Closes the pipe and reaps the shell, which ends at once when it has no groups.
    fn retire(self) {
        let Self { pid, pipe } = self;
        drop(pipe);
        std::thread::spawn(move || sys::reap(pid));
    }
}

struct State {
    shell: Option<Shell>,
    groups: HashSet<Pid>,
}

pub(crate) struct Keeper(Mutex<State>);

impl Keeper {
    pub fn start() -> io::Result<Self> {
        Ok(Self(Mutex::new(State {
            shell: Some(Shell::start()?),
            groups: HashSet::new(),
        })))
    }

    #[cfg(test)]
    pub fn pid(&self) -> Option<Pid> {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.shell.as_ref().map(|s| s.pid)
    }

    pub fn add(&self, group: Pid) {
        self.update('+', group);
    }

    pub fn remove(&self, group: Pid) {
        self.update('-', group);
    }

    fn update(&self, op: char, group: Pid) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if op == '+' {
            state.groups.insert(group);
        } else {
            state.groups.remove(&group);
        }
        if let Some(shell) = &mut state.shell
            && shell.tell(op, group).is_ok()
        {
            return;
        }
        // somebody ended the keeper: a new one gets every group
        tracing::error!("the keeper of child processes is gone, starting another");
        if let Some(old) = state.shell.take() {
            old.retire();
        }
        let started = Shell::start().and_then(|mut shell| {
            for &group in &state.groups {
                shell.tell('+', group)?;
            }
            Ok(shell)
        });
        match started {
            Ok(shell) => state.shell = Some(shell),
            Err(e) => tracing::error!("cannot start the keeper of child processes: {e}"),
        }
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        let state = self.0.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let Some(shell) = state.shell.take() {
            shell.retire();
        }
    }
}
