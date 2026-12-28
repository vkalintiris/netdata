// SPDX-License-Identifier: GPL-3.0-or-later
//! Programs that the Agent starts.
use crate::sys::processes as sys;
use std::{ffi::CStr, ptr::NonNull};

/// How a process is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Progress {
    /// It goes on.
    Running,
    /// It ended with this code.
    Ended(i32),
    /// Nobody can say any more how it ends: it is to be stopped.
    Lost,
}

/// A process that was started. It is stopped when it is dropped before its end, which can take seconds.
///
/// Invariant: it owns a process that has not ended, or nothing.
#[derive(Debug)]
pub struct Process(Option<NonNull<sys::POPEN_INSTANCE>>);

// SAFETY: a process belongs to no thread; only the owner waits for it.
unsafe impl Send for Process {}

impl Process {
    /// Has the shell run a line. `None` if that did not work, which is in the Agent's log then.
    pub fn run(line: &CStr) -> Option<Self> {
        // SAFETY: the text is valid for the call.
        let process = unsafe { sys::spawn_popen_run(line.as_ptr()) };
        NonNull::new(process).map(|process| Self(Some(process)))
    }

    /// Waits for the end, at most so many milliseconds. After the end it is `Lost`.
    pub fn wait(&mut self, at_most: i32) -> Progress {
        let Some(process) = self.0 else {
            return Progress::Lost;
        };
        let mut code = 0;
        // SAFETY: the process has not ended, and C has written the state.
        let state = unsafe {
            sys::ProcessState::known(sys::nd_agent_process_wait(
                process.as_ptr(),
                at_most,
                &mut code,
            ))
        };
        match state {
            Some(sys::ProcessState::Running) => Progress::Running,
            Some(sys::ProcessState::Ended) => {
                self.0 = None;
                Progress::Ended(code)
            }
            Some(sys::ProcessState::Lost) | None => Progress::Lost,
        }
    }

    /// Whether nobody saw its end yet.
    pub fn is_running(&self) -> bool {
        self.0.is_some()
    }

    /// Its number in the system. `None` after its end.
    pub fn pid(&self) -> Option<i32> {
        // SAFETY: it has not ended.
        self.0
            .map(|process| unsafe { sys::spawn_popen_pid(process.as_ptr()) })
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if let Some(process) = self.0 {
            // SAFETY: it has not ended, and nobody uses it after this.
            unsafe { sys::spawn_popen_kill(process.as_ptr(), 0) };
        }
    }
}
