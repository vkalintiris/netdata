// SPDX-License-Identifier: GPL-3.0-or-later
//! Stack traces: the walk over the frames, and the list of the loaded modules.

use std::ffi::c_void;
use std::ptr;

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, ReadProcessMemory, RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32EnumProcessModules, K32GetModuleBaseNameW, K32GetModuleInformation, MODULEINFO,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::pdb_id::pdb_id;
use crate::trace::Module;

/// The registers of a thread. Windows wants them aligned, which `windows-sys` does not say.
#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
pub(super) struct Registers(pub(super) CONTEXT);

/// Gives the instruction pointers of the calling thread to `frame`, innermost first, until it returns `false`.
pub(crate) fn walk(mut frame: impl FnMut(u64) -> bool) {
    // SAFETY: what "unsynchronized" leaves out is a lock of the `backtrace` crate, which guards the debug library; the walk
    // itself does not use that on 64 bits.
    unsafe { backtrace::trace_unsynchronized(|f| frame(f.ip() as u64)) };
}

/// Copies memory of this process, or says that it cannot be read.
fn read(address: u64, out: &mut [u8]) -> bool {
    // SAFETY: the kernel checks the address, and there is room for the copy
    unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as usize as *const c_void,
            out.as_mut_ptr().cast(),
            out.len(),
            ptr::null_mut(),
        ) != 0
    }
}

/// Gives the addresses that the calls of a stopped thread return to, innermost first, until `frame` returns `false`. It takes
/// no memory.
///
/// # Safety
///
/// `registers` are those of a thread of this process that stands still meanwhile. A stack that the thread has overwritten can
/// make the walk crash: what is worth more than the trace has to be done before.
pub(super) unsafe fn walk_stopped(mut registers: Registers, mut frame: impl FnMut(u64) -> bool) {
    let mut is_first = true;
    loop {
        let (pc, sp) = (registers.0.Rip, registers.0.Rsp);
        let mut base = 0;
        // SAFETY: any address may be asked about, and there is room for the base
        let function = unsafe { RtlLookupFunctionEntry(pc, &raw mut base, ptr::null_mut()) };
        if !function.is_null() {
            let (mut data, mut establisher) = (ptr::null_mut(), 0);
            // SAFETY: the entry is the one of this address, and the registers are a copy; for the stack the caller vouches
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    base,
                    pc,
                    function,
                    &raw mut registers.0,
                    &raw mut data,
                    &raw mut establisher,
                    ptr::null_mut(),
                )
            };
        } else if is_first {
            // a function that calls none has no entry, and neither has the target of a bad call: the return address is on top
            let mut top = [0; 8];
            if !read(sp, &mut top) {
                return;
            }
            registers.0.Rip = u64::from_ne_bytes(top);
            registers.0.Rsp = sp.wrapping_add(8);
        } else {
            return;
        }
        is_first = false;
        // the stack grows down, so a way back that does not lead up is broken
        if registers.0.Rip == 0 || registers.0.Rsp <= sp || !frame(registers.0.Rip) {
            return;
        }
    }
}

fn module(handle: HMODULE, is_program: bool) -> Option<Module> {
    let mut information = MODULEINFO::default();
    // SAFETY: the structure is ours, and a module that is gone gives an error
    let found = unsafe {
        K32GetModuleInformation(
            GetCurrentProcess(),
            handle,
            &raw mut information,
            size_of::<MODULEINFO>() as u32,
        )
    };
    if found == 0 {
        return None;
    }
    let mut name = [0; 260];
    // SAFETY: the buffer has as many characters as is said
    let length = unsafe {
        K32GetModuleBaseNameW(
            GetCurrentProcess(),
            handle,
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    let base = information.lpBaseOfDll as u64;
    Some(Module {
        name: if is_program {
            "netdata".to_owned()
        } else {
            String::from_utf16_lossy(name.get(..length as usize).unwrap_or_default())
        },
        base,
        code: vec![(base, base.saturating_add(information.SizeOfImage.into()))],
        build_id: pdb_id(|at, out| read(base.wrapping_add(at.into()), out)).unwrap_or_default(),
    })
}

/// The modules loaded now, the program first. It allocates and takes locks: not for a process that dies.
pub(crate) fn modules() -> Vec<Module> {
    let mut handles: Vec<HMODULE> = vec![ptr::null_mut(); 64];
    loop {
        let size = size_of_val(handles.as_slice()) as u32;
        let mut needed = 0;
        // SAFETY: the buffer has `size` bytes, and there is room for the number
        let listed = unsafe {
            K32EnumProcessModules(
                GetCurrentProcess(),
                handles.as_mut_ptr(),
                size,
                &raw mut needed,
            )
        };
        if listed == 0 {
            return Vec::new();
        }
        let count = needed as usize / size_of::<HMODULE>();
        let is_complete = count <= handles.len();
        handles.resize(count, ptr::null_mut());
        if is_complete {
            break;
        }
    }
    handles
        .into_iter()
        .enumerate()
        .filter_map(|(number, handle)| module(handle, number == 0))
        .collect()
}
