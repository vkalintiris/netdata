// SPDX-License-Identifier: GPL-3.0-or-later
//! The job of a child: the child and everything that it starts.

use std::io;
use std::os::windows::io::{AsRawHandle, HandleOrNull, OwnedHandle, RawHandle};
use std::ptr;

use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};

use crate::rules::STOPPED;

/// Its processes end when this is dropped, and when this process ends.
pub(super) struct Job(OwnedHandle);

impl Job {
    pub fn new() -> io::Result<Self> {
        // SAFETY: a job without a name; no child inherits the handle, and nobody else has it
        let job =
            unsafe { HandleOrNull::from_raw_handle(CreateJobObjectW(ptr::null(), ptr::null())) };
        let job = Self(OwnedHandle::try_from(job).map_err(|_| io::Error::last_os_error())?);
        job.limit(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        Ok(job)
    }

    fn limit(&self, flags: JOB_OBJECT_LIMIT) -> io::Result<()> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = flags;
        // SAFETY: the job is open, and the structure is the one of this class and has this size
        let result = unsafe {
            SetInformationJobObject(
                self.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        };
        match result {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    /// Lets what still runs in it go on without the job.
    pub fn release(&self) -> io::Result<()> {
        self.limit(0)
    }

    /// Ends all that runs in it, as C does: as if somebody had pressed Ctrl-C.
    pub fn end(&self) -> io::Result<()> {
        // SAFETY: the job is open
        match unsafe { TerminateJobObject(self.as_raw_handle(), STOPPED) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }
}

impl AsRawHandle for Job {
    fn as_raw_handle(&self) -> RawHandle {
        self.0.as_raw_handle()
    }
}
