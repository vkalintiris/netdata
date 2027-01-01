// SPDX-License-Identifier: GPL-3.0-or-later
//! This process, its threads, and how it ends.

use std::ffi::c_int;
use std::io;
use std::os::windows::io::{AsRawHandle, HandleOrInvalid, HandleOrNull, OwnedHandle};

use windows_sys::Win32::Foundation::{FILETIME, HANDLE, LocalFree};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId,
    GetProcessHandleCount, GetThreadDescription, GetThreadTimes, OpenThread,
    THREAD_QUERY_LIMITED_INFORMATION, TerminateProcess,
};

use crate::{ProcessMemory, Thread};

/// The ids of the threads of this process. Windows lists those of all processes, so it is some work.
fn thread_ids() -> io::Result<Vec<u32>> {
    // SAFETY: the call makes a new handle, which nobody else has
    let list =
        unsafe { HandleOrInvalid::from_raw_handle(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)) };
    let list = OwnedHandle::try_from(list).map_err(|_| io::Error::last_os_error())?;
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    // SAFETY: always safe to call
    let own = unsafe { GetCurrentProcessId() };
    let mut ids = Vec::new();
    // SAFETY: the list is open, and the entry is ours and tells its size
    let mut more = unsafe { Thread32First(list.as_raw_handle(), &raw mut entry) };
    while more != 0 {
        if entry.th32OwnerProcessID == own {
            ids.push(entry.th32ThreadID);
        }
        // SAFETY: as above
        more = unsafe { Thread32Next(list.as_raw_handle(), &raw mut entry) };
    }
    Ok(ids)
}

/// `false` also when it cannot be known. Windows itself starts threads in a process.
pub fn is_single_threaded() -> bool {
    thread_ids().is_ok_and(|ids| ids.len() == 1)
}

/// The number that the system gives to the calling thread.
pub fn thread_id() -> u64 {
    // SAFETY: always safe to call
    unsafe { GetCurrentThreadId() }.into()
}

/// Shows the characters of the name of a thread to `visit`; there are none when it has no name.
///
/// # Safety
///
/// `thread` is a handle of a thread that may be asked.
unsafe fn with_name<T>(thread: HANDLE, visit: impl FnOnce(&[u16]) -> T) -> T {
    let mut name = std::ptr::null_mut();
    // SAFETY: the caller vouches for the handle, and there is room for the pointer
    let result = unsafe { GetThreadDescription(thread, &raw mut name) };
    if result < 0 || name.is_null() {
        return visit(&[]);
    }
    let mut length = 0;
    // SAFETY: the text ends in zero, and nobody else has it
    let units = unsafe {
        while *name.add(length) != 0 {
            length += 1;
        }
        std::slice::from_raw_parts(name, length)
    };
    let seen = visit(units);
    // SAFETY: the call above allocated it, and `seen` cannot borrow from it
    unsafe { LocalFree(name.cast()) };
    seen
}

/// As much of a name as fits, in UTF-8.
fn fill<'a>(buffer: &'a mut [u8], name: &[u16]) -> &'a str {
    let mut length = 0;
    for character in char::decode_utf16(name.iter().copied()) {
        let character = character.unwrap_or(char::REPLACEMENT_CHARACTER);
        let end = length + character.len_utf8();
        match buffer.get_mut(length..end) {
            Some(place) => character.encode_utf8(place),
            None => break,
        };
        length = end;
    }
    let text = buffer.get(..length).unwrap_or_default();
    std::str::from_utf8(text).unwrap_or("")
}

/// The name of the calling thread, written to `buffer`. The first thread has none, unless somebody gave it one.
pub fn thread_name(buffer: &mut [u8; 32]) -> &str {
    // SAFETY: the handle stands for the calling thread
    unsafe { with_name(GetCurrentThread(), |name| fill(buffer, name)) }
}

/// Bytes of stack that a new thread gets when nobody says otherwise, as the standard library has it.
pub fn thread_stack_size() -> u64 {
    2 << 20
}

/// User and kernel time in microseconds.
fn thread_times(thread: &OwnedHandle) -> Option<(u64, u64)> {
    let mut times = [FILETIME::default(); 4];
    let [created, ended, kernel, user] = &mut times;
    // SAFETY: the thread is open, and there is room for the four times
    let result = unsafe { GetThreadTimes(thread.as_raw_handle(), created, ended, kernel, user) };
    // in steps of 100 ns
    let microseconds = |time: &FILETIME| {
        (u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)) / 10
    };
    (result != 0).then(|| (microseconds(user), microseconds(kernel)))
}

/// Shows each thread of this process to `visit`.
pub fn threads(mut visit: impl FnMut(Thread<'_>)) {
    for id in thread_ids().unwrap_or_default() {
        // SAFETY: the call makes a new handle, which nobody else has
        let thread = unsafe {
            HandleOrNull::from_raw_handle(OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id))
        };
        // it can be gone
        let Ok(thread) = OwnedHandle::try_from(thread) else {
            continue;
        };
        let Some((user, system)) = thread_times(&thread) else {
            continue;
        };
        // SAFETY: the handle is open and may ask
        let name = unsafe { with_name(thread.as_raw_handle(), String::from_utf16_lossy) };
        visit(Thread {
            id,
            name: &name,
            user,
            system,
        });
    }
}

fn memory_counters() -> Option<PROCESS_MEMORY_COUNTERS_EX2> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX2::default();
    // Windows before 10 22H2 knows only the first of these structure's fields, all but the last two
    [
        size_of::<PROCESS_MEMORY_COUNTERS_EX2>(),
        size_of::<PROCESS_MEMORY_COUNTERS_EX>(),
    ]
    .into_iter()
    .any(|size| {
        // SAFETY: the structure is ours and has at least `size` bytes
        let result = unsafe {
            K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), size as u32)
        };
        result != 0
    })
    .then_some(counters)
}

/// What only this process has in memory, which an older Windows does not tell.
fn private(counters: &PROCESS_MEMORY_COUNTERS_EX2) -> Option<usize> {
    Some(counters.PrivateWorkingSetSize).filter(|bytes| *bytes > 0)
}

/// Windows does not tell files from memory that is shared.
pub fn memory_of_process() -> ProcessMemory {
    let counters = memory_counters();
    let counters = counters.as_ref();
    ProcessMemory {
        resident: counters.map(|counters| counters.WorkingSetSize as u64),
        anonymous: counters.and_then(private).map(|bytes| bytes as u64),
        threads: thread_ids().ok().map(|ids| ids.len() as u64),
        ..ProcessMemory::default()
    }
}

/// The most bytes that this process ever had in memory, 0 when it is not known.
pub fn peak_memory() -> u64 {
    memory_counters().map_or(0, |counters| counters.PeakWorkingSetSize as u64)
}

/// Bytes in memory that belong to no file: less work than [`memory_of_process`].
pub fn anonymous_memory() -> Option<usize> {
    private(&memory_counters()?)
}

/// How many handles are open, of files and all else.
pub fn open_files() -> Option<u64> {
    let mut count = 0;
    // SAFETY: the handle stands for this process, and there is room for the number
    let result = unsafe { GetProcessHandleCount(GetCurrentProcess(), &raw mut count) };
    (result != 0).then_some(count.into())
}

/// Ends the process at once: no exit handlers, which could wait for what a dying process holds, or for threads that
/// still run.
pub fn exit_now(code: i32) -> ! {
    // SAFETY: it ends this process, and nothing of it runs afterwards
    unsafe { TerminateProcess(GetCurrentProcess(), code.cast_unsigned()) };
    // not reached
    std::process::abort()
}

/// Has `handler` called when the process ends by the return of `main()` or by `exit()` of C. `false` when it will not be.
/// [`std::process::exit`] goes past it here: the standard library ends the process by a call of Windows.
pub fn at_exit(handler: extern "C" fn()) -> bool {
    unsafe extern "C" {
        fn atexit(handler: extern "C" fn()) -> c_int;
    }
    // SAFETY: a function of this program stays valid until the end, and `extern "C"` lets no panic out of it.
    unsafe { atexit(handler) == 0 }
}
