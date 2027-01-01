// SPDX-License-Identifier: GPL-3.0-or-later
//! The standard handles of a child, and our ends of them.

use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher as _, Hasher as _, RandomState};
use std::io;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::{AsHandle, AsRawHandle as _, HandleOrInvalid, OwnedHandle};
use std::sync::atomic::{AtomicU32, Ordering};

use nd_sys::windows::with_private_access;
use windows_sys::Win32::Foundation::{
    GENERIC_READ, GENERIC_WRITE, HANDLE_FLAG_INHERIT, SetHandleInformation,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES,
    FILE_WRITE_ATTRIBUTES, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND,
};
use windows_sys::Win32::System::Pipes::{
    CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};

/// As much as a pipe of Linux holds.
const BUFFER: u32 = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    ToChild,
    FromChild,
}

pub(super) struct Pipe {
    /// For overlapped use, and only ours.
    pub ours: OwnedHandle,
    /// An ordinary one, which the child may inherit.
    pub theirs: OwnedHandle,
}

/// A pipe that is connected already: its only other end is `theirs`.
pub(super) fn pipe(direction: Direction) -> io::Result<Pipe> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    // a name that nobody can guess and take before us; other users can list it, but may not open the pipe
    let random = RandomState::new().build_hasher().finish();
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let name = format!(
        r"\\.\pipe\netdata-child-{}-{count}-{random:016x}",
        std::process::id()
    );
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // the other end gets the rights that `CreatePipe` gives; the runtimes of some languages ask what it is
    let (ours, theirs) = match direction {
        Direction::ToChild => (PIPE_ACCESS_OUTBOUND, GENERIC_READ | FILE_WRITE_ATTRIBUTES),
        Direction::FromChild => (PIPE_ACCESS_INBOUND, GENERIC_WRITE | FILE_READ_ATTRIBUTES),
    };
    let ours = with_private_access(|access| {
        // SAFETY: the name ends in zero, `access` are `SECURITY_ATTRIBUTES`, and the new handle is nobody else's
        let ours = unsafe {
            HandleOrInvalid::from_raw_handle(CreateNamedPipeW(
                wide.as_ptr(),
                ours | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                BUFFER,
                BUFFER,
                0,
                access.cast(),
            ))
        };
        OwnedHandle::try_from(ours).map_err(|_| io::Error::last_os_error())
    })?;
    let theirs = OpenOptions::new().access_mode(theirs).open(&name)?;
    Ok(Pipe {
        ours,
        theirs: inheritable(theirs.into())?,
    })
}

/// Reads nothing and forgets what is written.
pub(super) fn null() -> io::Result<OwnedHandle> {
    let null: File = OpenOptions::new().read(true).write(true).open("NUL")?;
    inheritable(null.into())
}

/// A copy of a standard handle of the daemon. A service has none, and its children get [`null`].
pub(super) fn copy(stream: &impl AsHandle) -> io::Result<OwnedHandle> {
    let handle = stream.as_handle();
    if handle.as_raw_handle().is_null() {
        return null();
    }
    inheritable(handle.try_clone_to_owned()?)
}

fn inheritable(handle: OwnedHandle) -> io::Result<OwnedHandle> {
    // SAFETY: the handle is open
    let result = unsafe {
        SetHandleInformation(
            handle.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    };
    match result {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(handle),
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, GetKernelObjectSecurity};

    use super::*;

    /// By default everybody may read from a pipe, and take it before the child does.
    #[test]
    fn other_users_may_not_open_a_pipe() {
        const EVERYONE: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];
        const ANONYMOUS: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 5, 7, 0, 0, 0];
        const SYSTEM: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];

        let pipe = pipe(Direction::ToChild).unwrap();
        let (mut access, mut length) = ([0u8; 1024], 0);
        // SAFETY: the pipe is open, and the buffer has the size that is told
        let result = unsafe {
            GetKernelObjectSecurity(
                pipe.ours.as_raw_handle(),
                DACL_SECURITY_INFORMATION,
                access.as_mut_ptr().cast(),
                access.len() as u32,
                &raw mut length,
            )
        };
        assert_ne!(result, 0, "{}", io::Error::last_os_error());
        let names = |user: [u8; 12]| access.windows(user.len()).any(|bytes| bytes == user);
        assert!(names(SYSTEM));
        assert!(!names(EVERYONE) && !names(ANONYMOUS));
    }
}
