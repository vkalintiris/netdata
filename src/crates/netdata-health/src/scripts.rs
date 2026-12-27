// SPDX-License-Identifier: GPL-3.0-or-later
//! The processes that tell people of alerts, through the server of the Agent that starts all its programs. Both kinds of alerts
//! use it. Each has its own rules of when to wait, and for how long.

use std::ffi::CString;
use std::ptr;

/// The functions of `libnetdata`, from `spawn_popen.h`.
mod c {
    use std::ffi::{c_char, c_int};
    use std::marker::{PhantomData, PhantomPinned};

    #[repr(C)]
    pub struct Process {
        _hidden: [u8; 0],
        _not_for_threads: PhantomData<(*mut u8, PhantomPinned)>,
    }

    pub const EXITED: c_int = 0;
    pub const RUNNING: c_int = 1;

    unsafe extern "C" {
        pub fn spawn_popen_run(command: *const c_char) -> *mut Process;
        pub fn spawn_popen_timedwait(
            process: *mut Process,
            timeout_ms: c_int,
            code: *mut c_int,
        ) -> c_int;
        pub fn spawn_popen_kill(process: *mut Process, timeout_ms: c_int) -> c_int;
        pub fn spawn_popen_pid(process: *mut Process) -> c_int;
    }
}

/// What a script that was stopped, or that nobody could wait for, is stored with.
pub const STOPPED: i32 = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Running,
    Ended(i32),
    /// Nobody can say any more how it ends: it is to be stopped.
    Lost,
}

/// A script that was started. It is stopped when it is dropped before its end.
#[derive(Debug)]
pub struct Script {
    /// Null after the end.
    process: *mut c::Process,
}

// SAFETY: a process belongs to no thread; only the owner waits for it.
unsafe impl Send for Script {}

impl Script {
    /// Has the shell run a line, see `Command::line`. `None` if that did not work, which is in the log of the Agent then.
    pub fn start(line: Vec<u8>) -> Option<Self> {
        // the arguments have no NUL
        let line = CString::new(line).ok()?;
        // SAFETY: the text is valid for the call.
        let process = unsafe { c::spawn_popen_run(line.as_ptr()) };
        (!process.is_null()).then_some(Self { process })
    }

    /// Waits for the end, at most so many milliseconds.
    pub fn wait(&mut self, at_most: i32) -> Progress {
        let mut code = 0;
        // SAFETY: the process has not ended: nobody asks again after that.
        match unsafe { c::spawn_popen_timedwait(self.process, at_most, &mut code) } {
            c::EXITED => {
                self.process = ptr::null_mut();
                Progress::Ended(code)
            }
            c::RUNNING => Progress::Running,
            _ => Progress::Lost,
        }
    }

    /// Whether nobody saw its end yet.
    pub fn is_running(&self) -> bool {
        !self.process.is_null()
    }

    pub fn pid(&self) -> i32 {
        // SAFETY: as in `wait`.
        unsafe { c::spawn_popen_pid(self.process) }
    }
}

/// Drops what holds scripts, all at once: it takes seconds to stop one that ignores its signal.
pub fn stop_together<T: Send>(all: Vec<T>) {
    std::thread::scope(|scope| {
        for one in all {
            scope.spawn(move || drop(one));
        }
    });
}

impl Drop for Script {
    fn drop(&mut self) {
        if self.is_running() {
            // SAFETY: it has not ended, and nobody uses it after this.
            unsafe { c::spawn_popen_kill(self.process, 0) };
        }
    }
}
