// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Windows; `unix.rs` has the same names.
//!
//! There are no signals: the daemon ends a plugin by `QUIT` and by closing its stdin, and after some seconds ends all that
//! is in the job of the plugin. A caller has no fewer rights than the program, so the environment stays: Windows and its
//! libraries need it. What a plugin does need to do is keep its pipes from the programs it starts.
#![allow(unsafe_code)]

use std::{
    ffi::OsString,
    fs::File,
    io,
    os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, IntoRawHandle, RawHandle},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use nd_collect_framework::Stop;
use windows_sys::Win32::{
    Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation},
    Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType},
    System::Console::{STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle},
};

use crate::environment::below_install_directory;

/// The stdin that [`leave_nothing_of_the_caller`] took.
static STDIN: Mutex<Option<File>> = Mutex::new(None);

pub(crate) fn is_privileged() -> bool {
    false
}

/// Takes stdin for the program itself: what it starts reads nothing. A program that shares the pipe of a pending read can
/// hang when it looks at its stdin.
pub(crate) fn leave_nothing_of_the_caller(_: bool) -> io::Result<()> {
    let nul = File::open("NUL")?;
    // without a stdin there is nothing to read
    let own = match take(io::stdin().as_handle()) {
        Ok(own) => own,
        Err(_) => File::open("NUL")?,
    };
    // SAFETY: the handle is open, and `into_raw_handle` leaves it so for as long as the process lives
    unsafe { replace(STD_INPUT_HANDLE, nul.into_raw_handle()) }?;
    *STDIN.lock().unwrap_or_else(PoisonError::into_inner) = Some(own);
    Ok(())
}

/// A handle of its own for the same file, which no program that is started inherits; the given one is not inherited either.
fn take(given: BorrowedHandle<'_>) -> io::Result<File> {
    let own = File::from(given.try_clone_to_owned()?);
    // SAFETY: the handle is borrowed, so it is open
    let done = unsafe { SetHandleInformation(given.as_raw_handle(), HANDLE_FLAG_INHERIT, 0) };
    // a console of old Windows takes no flags, and is no pipe that anybody waits on
    if done == 0 {
        tracing::debug!(
            "cannot keep a handle to the program: {}",
            io::Error::last_os_error()
        );
    }
    Ok(own)
}

/// # Safety
///
/// `handle` stays open as long as it is a standard handle of the process.
unsafe fn replace(which: STD_HANDLE, handle: RawHandle) -> io::Result<()> {
    // SAFETY: the caller vouches for the handle
    match unsafe { SetStdHandle(which, handle) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// The stdout of the program, written as bytes, so that nothing changes the ends of lines. From now on the standard output
/// of the process is stderr, so that nothing that a library prints gets between the lines of the protocol.
pub(crate) fn take_stdout() -> io::Result<File> {
    let own = take(io::stdout().as_handle())?;
    // SAFETY: the handle of stderr is never closed
    unsafe { replace(STD_OUTPUT_HANDLE, io::stderr().as_raw_handle()) }?;
    Ok(own)
}

pub(crate) fn take_stdin() -> io::Result<File> {
    let taken = STDIN.lock().unwrap_or_else(PoisonError::into_inner).take();
    taken.ok_or_else(|| io::Error::other("stdin is read already"))
}

/// Whether the end of stdin ends a program without Functions. From a pipe it does: the daemon, or whoever stands for it, is
/// gone. Somebody who runs the program by hand has a console or nothing there.
pub(crate) fn end_of_input_stops(stdin: &File) -> bool {
    // SAFETY: the handle is open
    unsafe { GetFileType(stdin.as_raw_handle()) == FILE_TYPE_PIPE }
}

/// There are none. Ctrl-C ends a program that is run by hand.
pub(crate) fn stop_at_signals(_: &Arc<Stop>) -> io::Result<()> {
    Ok(())
}

pub(crate) fn stderr_is_journal(_: Option<&str>) -> bool {
    false
}

/// A directory of the build, which is written as on Unix, is below the install directory.
pub(crate) fn build_dir(path: PathBuf) -> PathBuf {
    let program = std::env::current_exe().ok();
    let program = program.as_ref().and_then(|program| program.to_str());
    let below = program
        .zip(path.to_str())
        .and_then(|(program, path)| below_install_directory(program, path));
    below.map_or(path, PathBuf::from)
}

/// Nobody asks: no caller has fewer rights than the program.
pub(crate) fn only_root_changes(_: &Path) -> bool {
    false
}

/// Nothing: they inherit the environment.
pub(crate) fn add_for_children(_: &mut Vec<(String, OsString)>, _: Option<&str>) {}
