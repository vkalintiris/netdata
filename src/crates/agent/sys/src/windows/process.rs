// SPDX-License-Identifier: GPL-3.0-or-later
//! This process, its threads, and how it ends.

use std::ffi::c_int;
use std::os::windows::io::{AsRawHandle, HandleOrNull, OwnedHandle};
use std::ptr;

use windows_sys::Wdk::System::Threading::{NtQueryInformationThread, ThreadNameInformation};
use windows_sys::Win32::Foundation::{FILETIME, HANDLE, UNICODE_STRING};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetCurrentThreadId, GetProcessHandleCount,
    GetProcessTimes, GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    TerminateProcess,
};

use super::processes::thread_ids;
use crate::{ProcessMemory, Thread};

/// `false` also when it cannot be known. Windows itself starts threads in a process.
pub fn is_single_threaded() -> bool {
    thread_ids().is_ok_and(|ids| ids.len() == 1)
}

/// The number that the system gives to the calling thread.
pub fn thread_id() -> u64 {
    // SAFETY: always safe to call
    unsafe { GetCurrentThreadId() }.into()
}

/// Writes the name of a thread to `out`, as much as fits; empty when it has none, or one of more than 248 characters. It
/// takes no memory and no lock of the process, so that it works in one that dies.
///
/// `GetThreadDescription` is the usual call for it. But Windows Server 2016 has it in another library than later ones, and a
/// program that is linked to it does not start there.
///
/// # Safety
///
/// `thread` is a handle of a thread that may be asked.
unsafe fn name_of(thread: HANDLE, out: &mut [u8]) -> &str {
    // aligned for the structure, which the characters follow
    let mut buffer = [0u64; 64];
    // SAFETY: the caller vouches for the handle, and the buffer has the size that is given
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            ThreadNameInformation,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            ptr::null_mut(),
        )
    };
    if status < 0 {
        return "";
    }
    // SAFETY: the call wrote this structure to the start of the buffer, which is large enough and aligned
    let name = unsafe { buffer.as_ptr().cast::<UNICODE_STRING>().read() };
    if name.Buffer.is_null() {
        return "";
    }
    // SAFETY: the characters are in the buffer, behind the structure, and the length is in bytes
    let units = unsafe { std::slice::from_raw_parts(name.Buffer, usize::from(name.Length) / 2) };
    fill(out, units)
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
    unsafe { name_of(GetCurrentThread(), buffer) }
}

/// Names the calling thread for a test. The standard library does not do it on Server 2016: it looks for the call of Windows
/// in `kernel32.dll`, which that version has in `kernelbase.dll` only. So there no thread of a program in Rust has a name.
#[cfg(test)]
pub(crate) fn name_for_test(name: &str) {
    use windows_sys::Wdk::System::Threading::NtSetInformationThread;

    let mut units: Vec<u16> = name.encode_utf16().collect();
    let bytes = (units.len() * 2) as u16;
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: units.as_mut_ptr(),
    };
    // SAFETY: the handle stands for the calling thread, and the characters live over the call
    let status = unsafe {
        NtSetInformationThread(
            GetCurrentThread(),
            ThreadNameInformation,
            (&raw const name).cast(),
            size_of_val(&name) as u32,
        )
    };
    assert!(status >= 0);
}

/// The name of any thread, by the number that the system gives it, as much as fits into `buffer`; empty when it has none or
/// is gone. A process that dies may call it: it takes no memory and no lock.
pub fn name_of_thread(id: u32, buffer: &mut [u8]) -> &str {
    match open_thread(id) {
        // SAFETY: the handle is open and may ask
        Some(thread) => unsafe { name_of(thread.as_raw_handle(), buffer) },
        None => "",
    }
}

/// A thread with the right to ask about it. `None` when it is gone.
fn open_thread(id: u32) -> Option<OwnedHandle> {
    // SAFETY: the call makes a new handle, which nobody else has
    let thread = unsafe {
        HandleOrNull::from_raw_handle(OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id))
    };
    OwnedHandle::try_from(thread).ok()
}

/// Bytes of stack that a new thread gets when nobody says otherwise, as the standard library has it.
pub fn thread_stack_size() -> u64 {
    2 << 20
}

/// User and kernel time in microseconds, from a call that fills in when something was created, when it ended, and both of
/// these. It gives zero when it fails.
fn times(ask: impl FnOnce(&mut [FILETIME; 4]) -> i32) -> Option<(u64, u64)> {
    let mut times = [FILETIME::default(); 4];
    let result = ask(&mut times);
    let [_, _, kernel, user] = times;
    // in steps of 100 ns
    let microseconds = |time: FILETIME| {
        (u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)) / 10
    };
    (result != 0).then(|| (microseconds(user), microseconds(kernel)))
}

fn thread_times(thread: &OwnedHandle) -> Option<(u64, u64)> {
    times(|[created, ended, kernel, user]| {
        // SAFETY: the thread is open, and there is room for the four times
        unsafe { GetThreadTimes(thread.as_raw_handle(), created, ended, kernel, user) }
    })
}

/// The time that this process used, in user mode and in the kernel, in microseconds.
pub fn processor_time() -> Option<(u64, u64)> {
    times(|[created, ended, kernel, user]| {
        // SAFETY: the handle of this process is always valid, and there is room for the four times
        unsafe { GetProcessTimes(GetCurrentProcess(), created, ended, kernel, user) }
    })
}

/// The time that the calling thread used, as [`processor_time`]. Windows counts it in steps of its clock, about 16 ms.
pub fn thread_processor_time() -> Option<(u64, u64)> {
    times(|[created, ended, kernel, user]| {
        // SAFETY: the handle stands for the calling thread, and there is room for the four times
        unsafe { GetThreadTimes(GetCurrentThread(), created, ended, kernel, user) }
    })
}

/// Shows each thread of this process to `visit`.
pub fn threads(mut visit: impl FnMut(Thread<'_>)) {
    for id in thread_ids().unwrap_or_default() {
        let mut name = [0; 256];
        // it can be gone
        let Some(thread) = open_thread(id) else {
            continue;
        };
        let Some((user, system)) = thread_times(&thread) else {
            continue;
        };
        // SAFETY: the handle is open and may ask
        let name = unsafe { name_of(thread.as_raw_handle(), &mut name) };
        visit(Thread {
            id: id.into(),
            name,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_is_known_by_its_name() {
        let name = |length: usize, room: usize| {
            let asked = std::thread::Builder::new().spawn(move || {
                name_for_test(&"\u{e9}".repeat(length));
                let mut buffer = vec![0; room];
                name_of_thread(thread_id() as u32, &mut buffer).to_owned()
            });
            asked.unwrap().join().unwrap()
        };
        assert_eq!(name(3, 64), "\u{e9}\u{e9}\u{e9}");
        // no half characters
        assert_eq!(name(3, 5), "\u{e9}\u{e9}");
        assert_eq!(name(248, 1000).len(), 496);
        assert_eq!(name(249, 1000), "");
        // ids are multiples of four
        assert_eq!(name_of_thread(u32::MAX - 1, &mut [0; 8]), "");
    }

    #[test]
    fn the_time_of_this_process_grows() {
        let (user, kernel) = processor_time().unwrap();
        let start = std::time::Instant::now();
        while processor_time().unwrap().0 == user {
            assert!(start.elapsed().as_secs() < 30);
        }
        assert!(processor_time().unwrap().1 >= kernel);
    }
}
