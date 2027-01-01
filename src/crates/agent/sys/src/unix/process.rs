// SPDX-License-Identifier: GPL-3.0-or-later
//! How a process ends, and how a parent learns of it.

use std::io;

use nix::sys::resource::{UsageWho, getrusage};
use nix::sys::time::TimeValLike;

pub use crate::system::thread_processor_time;

/// Ends the process at once: no exit handlers, which could wait for what a dying process holds, or for threads that
/// still run. Async-signal-safe.
pub fn exit_now(code: i32) -> ! {
    // SAFETY: _exit() has no preconditions, it does not return and touches no memory of the process.
    unsafe { libc::_exit(code) }
}

/// Has `handler` called when the process ends by `exit()` or by the return of `main()`. `false` when it will not be.
pub fn at_exit(handler: extern "C" fn()) -> bool {
    // SAFETY: a function of this program stays valid until the end, and `extern "C"` lets no panic out of it.
    unsafe { libc::atexit(handler) == 0 }
}

/// The time that this process used, in user mode and in the kernel, in microseconds.
pub fn processor_time() -> Option<(u64, u64)> {
    time_of(UsageWho::RUSAGE_SELF)
}

pub(crate) fn time_of(who: UsageWho) -> Option<(u64, u64)> {
    let usage = getrusage(who).ok()?;
    let times = [usage.user_time(), usage.system_time()];
    let [user, system] = times.map(|time| time.num_microseconds().unsigned_abs());
    Some((user, system))
}

/// Whether a child has exited and waits to be reaped. An error when there is no such child. `nix` has no `waitid()` for macOS.
pub fn has_exited(pid: i32) -> io::Result<bool> {
    let look = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY: a structure of integers and pointers may be all zeros.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid place for what waitid writes.
    match unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &raw mut info, look) } {
        // for a child that runs, macOS writes nothing and the others write zero
        0 => Ok(info.si_signo != 0),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Reaps an exited child and returns its raw wait status. `nix::sys::wait` cannot give the status of a child killed
/// by a real time signal.
pub fn wait_raw(pid: i32) -> io::Result<i32> {
    let mut status = 0;
    loop {
        // SAFETY: `status` is a valid place for the one integer that waitpid writes.
        let reaped = unsafe { libc::waitpid(pid, &mut status, 0) };
        if reaped == pid {
            return Ok(status);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::unix::{bind_in, clear_environment, path_of};

    #[test]
    fn the_environment_stays_while_there_are_threads() {
        // the harness itself has another one
        assert!(!crate::is_single_threaded());
        assert!(clear_environment().is_err());
    }

    #[test]
    fn a_child_is_seen_to_exit_before_it_is_reaped() {
        use crate::unix::has_exited;
        use std::process::{Command, Stdio};

        let mut child = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
        let pid = i32::try_from(child.id()).unwrap();
        assert!(!has_exited(pid).unwrap());
        drop(child.stdin.take());
        while !has_exited(pid).unwrap() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(has_exited(pid).unwrap(), "it was only looked at");
        assert!(child.wait().unwrap().success());
        assert!(has_exited(pid).is_err());
    }

    #[test]
    fn a_descriptor_has_a_path() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = std::fs::canonicalize(file.path()).unwrap();
        assert_eq!(path_of(file.as_file()), Some(path));
    }

    #[test]
    fn a_socket_is_made_through_its_directory() {
        use nix::sys::socket::{AddressFamily, SockFlag, SockType, socket};
        use std::os::unix::fs::FileTypeExt;

        let dir = tempfile::tempdir().unwrap();
        let open = std::fs::File::open(dir.path()).unwrap();
        let flags = SockFlag::empty();
        let made = socket(AddressFamily::Unix, SockType::Stream, flags, None).unwrap();
        bind_in(&made, &open, "sock".as_ref()).unwrap();
        let kind = std::fs::metadata(dir.path().join("sock")).unwrap();
        assert!(kind.file_type().is_socket());
        assert!(bind_in(&made, &open, "a/b".as_ref()).is_err());
    }
}
