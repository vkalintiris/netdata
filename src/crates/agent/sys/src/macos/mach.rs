// SPDX-License-Identifier: GPL-3.0-or-later
//! The calls of Mach: memory of the machine and of this process, and its threads.

// `libc` wants the crate `mach2` to be used instead, for the same declarations
#![allow(deprecated)]

use std::ptr;
use std::sync::OnceLock;

use libc::{mach_msg_type_number_t, mach_port_t};

use super::ffi;

/// The answer to a question of Mach: `call` gets the place for it, and its size in numbers of 32 bits.
fn ask<T: Copy>(
    empty: T,
    call: impl FnOnce(*mut T, *mut mach_msg_type_number_t) -> libc::kern_return_t,
) -> Option<T> {
    let mut answer = empty;
    let mut size = u32::try_from(size_of::<T>() / size_of::<u32>()).ok()?;
    (call(&raw mut answer, &raw mut size) == libc::KERN_SUCCESS).then_some(answer)
}

/// The right to ask about the machine. Each call for it makes one more, so it is asked for once.
pub(super) fn host() -> mach_port_t {
    static HOST: OnceLock<mach_port_t> = OnceLock::new();
    // SAFETY: always safe to call.
    *HOST.get_or_init(|| unsafe { libc::mach_host_self() })
}

fn this_task() -> mach_port_t {
    // SAFETY: it reads a variable that is set before main().
    unsafe { libc::mach_task_self() }
}

/// Nanoseconds of a time that the kernel counts in ticks of its clock, whose length depends on the machine.
pub fn nanoseconds(ticks: u64) -> u64 {
    static TICK: OnceLock<(u32, u32)> = OnceLock::new();
    let (numerator, denominator) = *TICK.get_or_init(|| {
        let mut tick = libc::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: there is a place for the answer
        unsafe { libc::mach_timebase_info(&raw mut tick) };
        (tick.numer.max(1), tick.denom.max(1))
    });
    let product = u128::from(ticks) * u128::from(numerator);
    u64::try_from(product / u128::from(denominator)).unwrap_or(u64::MAX)
}

/// The pages of the machine.
pub fn vm_statistics() -> Option<libc::vm_statistics64> {
    // SAFETY: plain numbers, for which zero is valid
    let empty: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    ask(empty, |answer, size| {
        // SAFETY: there is room for `size` numbers. An older kernel, which knows fewer fields, fills fewer.
        unsafe { libc::host_statistics64(host(), libc::HOST_VM_INFO64, answer.cast(), size) }
    })
}

/// The memory of this process.
pub fn task_vm_info() -> Option<ffi::TaskVmInfo> {
    ask(ffi::TaskVmInfo::default(), |answer, size| {
        // SAFETY: there is room for `size` numbers
        unsafe { libc::task_info(this_task(), ffi::TASK_VM_INFO, answer.cast(), size) }
    })
}

fn about_thread<T: Copy>(thread: mach_port_t, flavour: libc::c_int) -> Option<T> {
    // SAFETY: the callers below ask for structures of plain numbers, for which zero is valid
    let empty: T = unsafe { std::mem::zeroed() };
    ask(empty, |answer, size| {
        // SAFETY: there is room for `size` numbers; a thread that is gone gives an error
        unsafe { libc::thread_info(thread, flavour.cast_unsigned(), answer.cast(), size) }
    })
}

/// The time that the calling thread used, in user mode and in the kernel, in microseconds.
pub fn time_of_this_thread() -> Option<(u64, u64)> {
    // SAFETY: always safe to call for the calling thread. The right stays that of the library: it is not given back.
    let thread = unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) };
    let info: libc::thread_basic_info = about_thread(thread, libc::THREAD_BASIC_INFO)?;
    let microseconds = |time: libc::time_value_t| {
        let seconds = u64::try_from(time.seconds).unwrap_or(0);
        seconds * 1_000_000 + u64::try_from(time.microseconds).unwrap_or(0)
    };
    Some((microseconds(info.user_time), microseconds(info.system_time)))
}

/// The threads of this process. They are given back when it is dropped.
pub struct Threads {
    list: *mut mach_port_t,
    count: mach_msg_type_number_t,
}

impl Threads {
    pub fn list() -> Option<Self> {
        let (mut list, mut count) = (ptr::null_mut(), 0);
        // SAFETY: both are places of ours, for a list that is ours from then on
        let result = unsafe { libc::task_threads(this_task(), &raw mut list, &raw mut count) };
        (result == libc::KERN_SUCCESS && !list.is_null()).then_some(Self { list, count })
    }

    fn ports(&self) -> &[mach_port_t] {
        // SAFETY: the kernel made the list with as many entries, and it lives as long as `self`
        unsafe { std::slice::from_raw_parts(self.list, self.count as usize) }
    }

    /// The number of each thread, and its name and times, in nanoseconds. What ended meanwhile is left out.
    pub fn iter(&self) -> impl Iterator<Item = (u64, libc::thread_extended_info)> {
        self.ports().iter().filter_map(|port| {
            let id: libc::thread_identifier_info =
                about_thread(*port, libc::THREAD_IDENTIFIER_INFO)?;
            let more = about_thread(*port, libc::THREAD_EXTENDED_INFO)?;
            Some((id.thread_id, more))
        })
    }
}

impl Drop for Threads {
    fn drop(&mut self) {
        for port in self.ports() {
            // SAFETY: the list came with one right for each, which nobody else gives back
            unsafe { ffi::mach_port_deallocate(this_task(), *port) };
        }
        // SAFETY: the kernel mapped the list for us, with this size, and nobody uses it any more
        unsafe {
            libc::vm_deallocate(
                this_task(),
                self.list as libc::vm_address_t,
                size_of_val(self.ports()),
            )
        };
    }
}
