// SPDX-License-Identifier: GPL-3.0-or-later

//! What the user of the Agent may do with a file. Only the kernel knows, because there are access lists too, so a process of
//! its own asks it as that user.

use crate::launcher::Account;
use crate::spawn::{set_groups, set_real_ids};
use crate::sys::{check, retry};
use std::ffi::CStr;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, RawFd};

/// In place of an error number.
const NOT_THE_USER: i32 = -1;

/// Reads a file, as `user` if there is one, and at most `most` bytes. The outer error means that this was not possible.
pub fn read(name: &CStr, user: Option<&Account>, most: u64) -> io::Result<io::Result<Vec<u8>>> {
    // SAFETY: the child makes only plain system calls on memory from before the fork, and does not return.
    let answer = ask(most, |out| unsafe { answer_text(name, user, out) })?;
    let (errno, text) = answer
        .split_first_chunk()
        .ok_or_else(|| io::Error::other("the process that reads it ended"))?;
    match i32::from_ne_bytes(*errno) {
        0 => Ok(Ok(text.to_vec())),
        NOT_THE_USER => Err(io::Error::other("a process cannot become this user")),
        errno => Ok(Err(io::Error::from_raw_os_error(errno))),
    }
}

/// Whether the user can make and remove files in a directory.
pub fn can_write(directory: &File, user: &Account) -> io::Result<bool> {
    // SAFETY: as above.
    let answer = ask(1, |out| unsafe { answer_access(directory, user, out) })?;
    match answer[..] {
        [answer] => Ok(answer == 1),
        // Somebody can have killed it.
        _ => Err(io::Error::other(
            "cannot find out whether the user of the Agent can write there",
        )),
    }
}

/// Has a process of its own write an answer, of which at most `most` bytes count.
fn ask(most: u64, child: impl FnOnce(RawFd)) -> io::Result<Vec<u8>> {
    let (reader, writer) = io::pipe()?;
    // SAFETY: see the callers.
    let pid = unsafe {
        let pid = check(libc::fork())?;
        if pid == 0 {
            // Otherwise it would never learn that nobody reads any more.
            libc::close(reader.as_raw_fd());
            child(writer.as_raw_fd());
            libc::_exit(0);
        }
        pid
    };
    drop(writer);
    let mut answer = Vec::new();
    // The child ends after this, because there is no reader any more.
    let result = reader.take(most).read_to_end(&mut answer);
    // SAFETY: the status is not asked for. It fails if this process ignores SIGCHLD, and then nothing is left to do.
    let _ = retry(|| check(unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) }));
    result.map(|_| answer)
}

/// Runs in the child.
unsafe fn answer_text(name: &CStr, user: Option<&Account>, out: RawFd) {
    let flags = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC;
    let mut text = [0u8; 4096];
    unsafe {
        let is_user = user.is_none_or(|user| look_as(user));
        let file = if is_user {
            libc::open(name.as_ptr(), flags)
        } else {
            -1
        };
        let mut size = match file {
            -1 => -1,
            _ => libc::read(file, text.as_mut_ptr().cast(), text.len()),
        };
        let errno = match size {
            _ if !is_user => NOT_THE_USER,
            -1 => *libc::__errno_location(),
            _ => 0,
        };
        libc::write(out, (&raw const errno).cast(), size_of::<i32>());
        while size > 0 && libc::write(out, text.as_ptr().cast(), size as usize) == size {
            size = libc::read(file, text.as_mut_ptr().cast(), text.len());
        }
    }
}

/// Runs in the child. No answer means that it could not find out.
unsafe fn answer_access(directory: &File, user: &Account, out: RawFd) {
    unsafe {
        // access() asks for the real user, and without the privileges of root if that is another one.
        if set_groups(&user.groups) && set_real_ids(user.uid, user.gid) {
            let how = libc::W_OK | libc::X_OK;
            let can = libc::faccessat(directory.as_raw_fd(), c".".as_ptr(), how, 0) == 0;
            let answer = u8::from(can);
            libc::write(out, (&raw const answer).cast(), 1);
        }
    }
}
/// Opens files as another user from now on. The process still belongs to root, so other processes of that user can neither
/// stop it nor look into it.
unsafe fn look_as(user: &Account) -> bool {
    unsafe {
        // Without root's number here, the kernel also takes away the capabilities that go beyond the bits of a file.
        set_groups(&user.groups) && {
            libc::setfsgid(user.gid);
            libc::setfsuid(user.uid);
            // They return the number from before, also after an error.
            libc::setfsgid(libc::gid_t::MAX) as libc::gid_t == user.gid
                && libc::setfsuid(libc::uid_t::MAX) as libc::uid_t == user.uid
        }
    }
}
