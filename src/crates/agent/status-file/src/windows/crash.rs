// SPDX-License-Identifier: GPL-3.0-or-later
//! The handler of crashes.
//!
//! A thread of its own waits for a crash and writes the record: the one that crashed may have no stack left, and what it
//! interrupted may hold any lock. So the handler in the crashed thread only wakes the other one and waits for it, for a
//! limited time. Then it lets the process die of its exception as if nobody had handled it: the service manager, the event
//! log and dumps of Windows show what they always show.
//!
//! Two ends of a process pass no handler, because Windows ends it at once ("fast fail"): [`std::process::abort`], and a heap
//! that Windows finds damaged. So `abort()` of C is caught here before it gets there, and [`abort`] is for Rust.

use std::ffi::c_int;
use std::io;
use std::os::windows::io::{AsRawHandle, HandleOrNull, OwnedHandle};
use std::panic::PanicHookInfo;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

use windows_sys::Wdk::System::Threading::{NtQueryInformationThread, ThreadNameInformation};
use windows_sys::Win32::Foundation::UNICODE_STRING;
use windows_sys::Win32::System::Diagnostics::Debug::{
    EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, EXCEPTION_RECORD, RtlCaptureContext,
    SetUnhandledExceptionFilter,
};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentThreadId, INFINITE, OpenThread, SetEvent, Sleep,
    THREAD_QUERY_LIMITED_INFORMATION, WaitForMultipleObjects, WaitForSingleObject,
};

use super::trace::{Registers, walk_stopped};
use crate::crash::{Crash, CrashWriter, Recorded};
use crate::exception::{ABORT, Address, SignalCode};
use crate::status::TRACE_MAX;
use crate::trace::{FRAMES_MAX, Tracer};

/// How long the record of a crash may take. A walk over a broken stack must not keep the daemon from dying.
const RECORD_MS: u32 = 10_000;
/// How long other threads that crash leave the end of the process to the first.
const GIVE_WAY_MS: u32 = 5_000;
/// How long Windows may take to end the process after that, with a dump if an administrator wants one.
const DUMP_MS: u32 = 5 * 60 * 1000;

const SIGABRT: c_int = 22;

mod runtime {
    use std::ffi::c_int;

    unsafe extern "C" {
        pub(super) fn signal(signal: c_int, handler: extern "C" fn(c_int)) -> usize;
        pub(super) safe fn abort() -> !;
    }
}

/// Something that happens once.
struct Event(OwnedHandle);

impl Event {
    fn new() -> io::Result<Self> {
        // SAFETY: no attributes and no name are given, and the new handle is nobody else's
        let handle =
            unsafe { HandleOrNull::from_raw_handle(CreateEventW(ptr::null(), 1, 0, ptr::null())) };
        OwnedHandle::try_from(handle)
            .map(Self)
            .map_err(|_| io::Error::last_os_error())
    }

    fn happens(&self) {
        // SAFETY: the handle is open
        unsafe { SetEvent(self.0.as_raw_handle()) };
    }

    fn wait(&self) {
        // SAFETY: the handle is open
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), INFINITE) };
    }
}

struct Events {
    crashed: Event,
    recorded: Event,
}

struct Watch {
    events: Arc<Events>,
    /// The thread that writes the record.
    writer: OwnedHandle,
    writer_id: u32,
}

impl Watch {
    /// Waits for the record. When the process is at its end already, Windows has ended the thread that would write it.
    fn wait_for_record(&self) {
        let handles = [
            self.events.recorded.0.as_raw_handle(),
            self.writer.as_raw_handle(),
        ];
        // SAFETY: both handles are open
        unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, RECORD_MS) };
    }
}

/// Handlers get no argument of ours, so these have to be global.
static WATCH: OnceLock<Watch> = OnceLock::new();
/// The first thread that crashed, 0 while there is none.
static FIRST: AtomicU32 = AtomicU32::new(0);
/// What happened to it. It is on its stack, and stays there while it waits.
static WHAT: AtomicPtr<EXCEPTION_POINTERS> = AtomicPtr::new(ptr::null_mut());

fn sleep(ms: u32) {
    // SAFETY: always safe to call
    unsafe { Sleep(ms) };
}

/// Returns when the process may die. There may be little stack: no large variables here.
fn report(what: *const EXCEPTION_POINTERS) {
    let Some(watch) = WATCH.get() else {
        return;
    };
    // SAFETY: always safe to call
    let this = unsafe { GetCurrentThreadId() };
    if this == watch.writer_id {
        // what it has saved is all there will be. The process has to die of the first crash, not of this one
        watch.events.recorded.happens();
        sleep(INFINITE);
    }
    match FIRST.compare_exchange(0, this, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => {
            WHAT.store(what.cast_mut(), Ordering::Release);
            watch.events.crashed.happens();
            watch.wait_for_record();
        }
        // the handler crashed
        Err(first) if first == this => {}
        Err(_) => {
            watch.wait_for_record();
            sleep(GIVE_WAY_MS);
        }
    }
}

unsafe extern "system" fn on_exception(what: *const EXCEPTION_POINTERS) -> i32 {
    report(what);
    EXCEPTION_CONTINUE_SEARCH
}

/// The C runtime ends the process when this returns.
extern "C" fn on_abort(signal: c_int) {
    // the runtime calls a handler once. Without one, the abort of another thread would end the process during the record
    // SAFETY: as in `watch_crashes`
    unsafe { runtime::signal(signal, on_abort) };
    let mut registers = Registers::default();
    // SAFETY: they are ours, and aligned
    unsafe { RtlCaptureContext(&raw mut registers.0) };
    let mut record = EXCEPTION_RECORD {
        ExceptionCode: ABORT.cast_signed(),
        ..Default::default()
    };
    report(&EXCEPTION_POINTERS {
        ExceptionRecord: &raw mut record,
        ContextRecord: &raw mut registers.0,
    });
}

/// Writes the name of a thread to `out`, as much as fits. [`nd_sys::thread_name`] takes memory for it.
fn name_of_thread(id: u32, out: &mut [u8; 64]) -> &str {
    // aligned for the structure, which the characters follow
    let mut buffer = [0u64; 64];
    // SAFETY: the new handle is nobody else's
    let thread = unsafe {
        HandleOrNull::from_raw_handle(OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id))
    };
    let Ok(thread) = OwnedHandle::try_from(thread) else {
        return "";
    };
    // SAFETY: the thread is open, and the buffer has the size that is said
    let status = unsafe {
        NtQueryInformationThread(
            thread.as_raw_handle(),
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
    // SAFETY: the characters are in the buffer, behind the structure
    let units = unsafe { std::slice::from_raw_parts(name.Buffer, usize::from(name.Length) / 2) };
    let mut length = 0;
    for character in char::decode_utf16(units.iter().copied()) {
        let character = character.unwrap_or(char::REPLACEMENT_CHARACTER);
        let end = length + character.len_utf8();
        let Some(place) = out.get_mut(length..end) else {
            break;
        };
        character.encode_utf8(place);
        length = end;
    }
    let text = out.get(..length).unwrap_or_default();
    std::str::from_utf8(text).unwrap_or("")
}

/// Whether there is memory at an address, be it protected.
fn is_mapped(address: usize) -> bool {
    let mut found = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: any address may be asked about, and the structure is ours
    let size = unsafe {
        VirtualQuery(
            address as *const _,
            &raw mut found,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    size != 0 && found.State == MEM_COMMIT
}

fn signal_and_address(record: &EXCEPTION_RECORD) -> (SignalCode, u64) {
    let [_, accessed, ..] = record.ExceptionInformation;
    let signal =
        SignalCode::of_exception(record.ExceptionCode.cast_unsigned(), is_mapped(accessed));
    let address = match signal.address() {
        Address::Accessed => accessed,
        Address::Instruction => record.ExceptionAddress as usize,
        Address::None => 0,
    };
    (signal, address as u64)
}

/// The life of the thread that writes the record. From the crash on it takes no memory and no lock. It never returns: to
/// threads that crash later, its end would mean that the process is at its end.
fn write_record(
    events: &Events,
    writer: &CrashWriter,
    tracer: &Tracer,
    trace: &mut [u8],
    afterwards: impl Fn(&Crash<'_>),
) -> ! {
    events.crashed.wait();
    let what = WHAT.load(Ordering::Acquire);
    // SAFETY: the thread that crashed has stored them, and waits while they are in use
    let (record, registers) =
        unsafe { (&*(*what).ExceptionRecord, Registers(*(*what).ContextRecord)) };
    let thread = FIRST.load(Ordering::Acquire);
    let mut name = [0; 64];
    let (signal, fault_address) = signal_and_address(record);
    let crash = Crash {
        reason: signal.reason(),
        signal: Some(signal),
        fault_address,
        thread_id: thread.into(),
        thread_name: name_of_thread(thread, &mut name),
        worker_job_id: 0,
        will_capture_stack_trace: true,
    };
    // the record is saved first: whatever the walk over the stack does, it stays
    if let Recorded::Saved(record) = writer.record(&crash)
        && record.wants_stack_trace()
    {
        let mut frames = [0; FRAMES_MAX];
        let mut count = 0;
        // SAFETY: the thread waits, and the record is saved
        unsafe {
            walk_stopped(registers, |address| {
                let Some(frame) = frames.get_mut(count) else {
                    return false;
                };
                *frame = address;
                count += 1;
                true
            });
        }
        let below = frames.get(..count).unwrap_or_default();
        record.stack_trace(tracer.write_raw(registers.0.Rip, below, trace), "");
    }
    afterwards(&crash);
    let code = record.ExceptionCode;
    events.recorded.happens();
    // the crashed thread ends the process now. A service that hangs there would never be started again
    sleep(DUMP_MS);
    nd_sys::exit_now(code)
}

/// Makes crashes leave a record: bad addresses, full stacks, bad instructions and `abort()` of C and of this module. Call it
/// once, when the writer is known.
///
/// `afterwards` is called when the record is written, to say a last word in a log. It must not allocate or lock. When it
/// crashes, or all of it takes longer than 10 seconds, the process dies of the first crash all the same.
///
/// # Errors
///
/// When the thread cannot be made, or on a second call.
pub fn watch_crashes(
    writer: Arc<CrashWriter>,
    afterwards: impl Fn(&Crash<'_>) + Send + 'static,
) -> io::Result<()> {
    if WATCH.get().is_some() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let events = Arc::new(Events {
        crashed: Event::new()?,
        recorded: Event::new()?,
    });
    // everything that the record needs is made now
    let tracer = Tracer::new();
    let mut trace = vec![0; TRACE_MAX];
    let (tell, told) = mpsc::channel();
    let watched = events.clone();
    let thread = std::thread::Builder::new()
        .name("CRASHES".to_owned())
        .spawn(move || {
            // SAFETY: always safe to call
            let _ = tell.send(unsafe { GetCurrentThreadId() });
            write_record(&watched, &writer, &tracer, &mut trace, afterwards)
        })?;
    let watch = Watch {
        events,
        writer: thread.into(),
        writer_id: told.recv().map_err(io::Error::other)?,
    };
    WATCH
        .set(watch)
        .map_err(|_| io::Error::from(io::ErrorKind::AlreadyExists))?;
    // SAFETY: both handlers only wait for the thread above, which makes calls of the system alone
    unsafe {
        SetUnhandledExceptionFilter(Some(on_exception));
        runtime::signal(SIGABRT, on_abort);
    }
    Ok(())
}

/// Ends the process as [`std::process::abort`] does, but leaves the record of a crash, which that one cannot.
pub fn abort() -> ! {
    runtime::abort()
}

/// Whether the process ends when the hook of this panic returns, because nothing can unwind it: then the hook has to call
/// [`abort`], or there is no record. The standard library tells it only by its message.
pub fn ends_in_abort(panic: &PanicHookInfo<'_>) -> bool {
    const MESSAGES: [&str; 3] = [
        "panic in a function that cannot unwind",
        "panic in a destructor during cleanup",
        "unsafe precondition(s) violated",
    ];
    panic
        .payload_as_str()
        .is_some_and(|text| MESSAGES.iter().any(|message| text.starts_with(message)))
}
