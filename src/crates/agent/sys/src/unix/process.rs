// SPDX-License-Identifier: GPL-3.0-or-later
//! How a process ends, how a parent learns of it, and the types of what is asked about this one.

use std::io;

/// Bytes of this process in memory, and its threads. `None` for what the system does not tell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessMemory {
    pub resident: Option<u64>,
    pub anonymous: Option<u64>,
    pub file: Option<u64>,
    pub shared: Option<u64>,
    pub swap: Option<u64>,
    pub threads: Option<u64>,
}

/// A thread of this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thread<'a> {
    pub id: u32,
    /// As much as the kernel keeps of it.
    pub name: &'a str,
    /// Microseconds of processor since its start, in user mode.
    pub user: u64,
    /// The same for the kernel.
    pub system: u64,
}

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
    use crate::*;

    #[test]
    fn this_process_is_known() {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        // the thread names itself, which can be after `spawn` returns
        let (tell, told) = std::sync::mpsc::channel();
        let other = std::thread::Builder::new()
            .name("OTHER[1]".into())
            .spawn(move || {
                let mut buffer = [0; 32];
                let name = thread_name(&mut buffer).to_owned();
                tell.send((name, thread_id())).unwrap();
                stopped.recv().is_err()
            })
            .unwrap();
        let (name, id) = told.recv().unwrap();
        assert!(!is_single_threaded());
        assert!(clear_environment().is_err());
        let mut seen = Vec::new();
        threads(|thread| seen.push((thread.id, thread.name.to_owned())));
        assert!(seen.len() > 1);
        drop(stop);
        assert!(other.join().unwrap());
        assert_eq!(name, "OTHER[1]");
        assert!(seen.contains(&(u32::try_from(id).unwrap(), name)));

        let memory = memory_of_process();
        assert!(memory.resident.is_some_and(|bytes| bytes > 0));
        assert!(memory.threads.is_some_and(|threads| threads > 0));
        assert!(peak_memory() > 0);
        assert!(open_files().is_some_and(|files| files > 0));
        let (soft, hard) = open_files_limits().unwrap();
        assert!(soft > 0 && soft <= hard);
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
