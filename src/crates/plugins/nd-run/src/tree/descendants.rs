// SPDX-License-Identifier: GPL-3.0-or-later
//! Finds the children of the supervisor and kills them.
//!
//! `/proc/thread-self/children` names them, the adopted orphans too. No number in it can belong to a stranger: the
//! supervisor alone reaps its children, and a child that is not reaped keeps its number.

use std::fs;
use std::io;

use nix::errno::Errno;
use nix::sys::signal::{Signal, kill};
use nix::unistd::{Pid, getpid};

const CHILDREN: &str = "/proc/thread-self/children";

/// Checks, before there are children, that the file exists and that it speaks of our numbers. It needs a kernel with
/// `CONFIG_PROC_CHILDREN`, and a `/proc` that was mounted in our PID namespace: that of an outer one shows other
/// numbers, which would belong to strangers here.
pub fn can_be_listed() -> Result<(), String> {
    let status = fs::read_to_string("/proc/thread-self/status")
        .map_err(|error| format!("cannot read our status in /proc: {error}"))?;
    if !shows_our_numbers(&status, getpid()) {
        return Err("/proc belongs to another PID namespace".into());
    }
    match fs::read_to_string(CHILDREN) {
        Ok(children) if children.is_empty() => Ok(()),
        Ok(_) => Err("there are children already".into()),
        Err(error) => Err(format!("cannot read {CHILDREN}: {error}")),
    }
}

/// `NSpid` has the numbers of a process in all namespaces from that of `/proc` inwards: one if it is ours.
fn shows_our_numbers(status: &str, own: Pid) -> bool {
    let line = status.lines().find_map(|line| line.strip_prefix("NSpid:"));
    line.is_some_and(|numbers| numbers.trim() == own.to_string())
}

/// Sends SIGKILL to all children. Those of them follow when the kernel has given them to us.
pub fn kill_children() -> io::Result<()> {
    let mut result = Ok(());
    for child in fs::read_to_string(CHILDREN)?.split_ascii_whitespace() {
        let child = child.parse::<i32>().ok().filter(|number| *number > 0);
        let child =
            child.ok_or_else(|| io::Error::other("the list has something else than numbers"))?;
        match kill(Pid::from_raw(child), Signal::SIGKILL) {
            Ok(()) | Err(Errno::ESRCH) => {}
            Err(error) => result = Err(error.into()),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proc_of_another_namespace_is_seen() {
        let own = Pid::from_raw(12);
        assert!(shows_our_numbers("Name:\tx\nNSpid:\t12\nNSpgid:\t1\n", own));
        assert!(!shows_our_numbers("NSpid:\t4000\t12\n", own));
        assert!(!shows_our_numbers("NSpid:\t120\n", own));
        assert!(!shows_our_numbers("Name:\tx\nPid:\t12\n", own));
    }
}
