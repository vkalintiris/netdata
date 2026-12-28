// SPDX-License-Identifier: GPL-3.0-or-later
//! Programs that the Agent starts: `src/libnetdata/spawn_server/spawn_popen.c` and `spawn_popen-rust.c` beside it. The caller may
//! hold any lock of its own component. No thread owns a process, but one at a time uses it.
use super::*;

/// How a process is.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub enum ProcessState {
    /// It has not ended, as far as anybody knows.
    Running,
    /// It has, and its memory is freed.
    Ended,
    /// Nobody can say any more. Only `spawn_popen_kill` may follow.
    Lost,
}

given_by_c!(ProcessState: Running, Ended, Lost);

agent_types! {
    /// A process that was started.
    POPEN_INSTANCE = struct popen_instance;
}

unsafe extern "C" {
    /// Has the shell run `command`, which ends with a NUL. Null if that did not work, which is in the Agent's log then. The caller
    /// owns the process until it has ended or is killed.
    pub fn spawn_popen_run(command: *const c_char) -> *mut POPEN_INSTANCE;

    /// Waits for the end, at most so many milliseconds. For `Ended`, `code` is what `spawn_popen_wait` returns.
    pub fn nd_agent_process_wait(
        process: *mut POPEN_INSTANCE,
        timeout_ms: c_int,
        code: *mut c_int,
    ) -> MaybeUninit<ProcessState>;

    /// Ends the process, after so many milliseconds of patience, and frees its memory. May wait for some seconds.
    pub fn spawn_popen_kill(process: *mut POPEN_INSTANCE, timeout_ms: c_int) -> c_int;

    /// Its number in the system.
    pub fn spawn_popen_pid(process: *mut POPEN_INSTANCE) -> c_int;
}
