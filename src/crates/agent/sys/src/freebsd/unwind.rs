// SPDX-License-Identifier: GPL-3.0-or-later
//! The walk over the stack of a thread that a signal interrupted.
//!
//! The unwinder of the system (`libgcc_s`, LLVM's `libunwind`) does not get past the frame of a signal: it refuses the
//! description of that frame that the kernel gives ("malformed DW_CFA_offset_extended_sf DWARF unwind, reg too big", seen
//! with release 15.2). So a function of ours stands between the handler and the walk, which says that its caller is the
//! interrupted code.

use std::ffi::c_void;
#[cfg(target_arch = "x86_64")]
use std::mem::offset_of;

/// Where the context of a signal has a register.
#[cfg(target_arch = "x86_64")]
macro_rules! at {
    ($register:ident) => {
        offset_of!(libc::ucontext_t, uc_mcontext) + offset_of!(libc::mcontext_t, $register)
    };
}

/// Calls `call(data)` with a frame whose caller is what `context` says. In DWARF: the stack pointer and the registers that
/// a function keeps are at places relative to `rbx`, which has `context`. The return address is the interrupted
/// instruction and one byte more. As for a call, the unwinder then uses what holds before that byte. With the mark of a
/// signal frame and the exact address, it misses a change of the stack pointer by the instruction before. An offset has always two bytes here, so that
/// the lengths are fixed.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn call_below(
    context: *mut c_void,
    call: unsafe extern "C" fn(*mut c_void),
    data: *mut c_void,
) {
    std::arch::naked_asm!(
        ".cfi_startproc",
        "push rbx",
        "mov rbx, rdi",
        "mov rdi, rdx",
        // DW_CFA_def_cfa_expression: DW_OP_breg3 offset, DW_OP_deref
        ".cfi_escape 0x0f, 4, 0x73, ({rsp} & 0x7f) | 0x80, {rsp} >> 7, 0x06",
        // DW_CFA_expression for each register: DW_OP_breg3 offset
        ".cfi_escape 0x10, 3, 3, 0x73, ({rbx} & 0x7f) | 0x80, {rbx} >> 7",
        ".cfi_escape 0x10, 6, 3, 0x73, ({rbp} & 0x7f) | 0x80, {rbp} >> 7",
        ".cfi_escape 0x10, 12, 3, 0x73, ({r12} & 0x7f) | 0x80, {r12} >> 7",
        ".cfi_escape 0x10, 13, 3, 0x73, ({r13} & 0x7f) | 0x80, {r13} >> 7",
        ".cfi_escape 0x10, 14, 3, 0x73, ({r14} & 0x7f) | 0x80, {r14} >> 7",
        ".cfi_escape 0x10, 15, 3, 0x73, ({r15} & 0x7f) | 0x80, {r15} >> 7",
        // DW_CFA_val_expression: DW_OP_breg3 offset, DW_OP_deref, DW_OP_plus_uconst 1
        ".cfi_escape 0x16, 16, 6, 0x73, ({rip} & 0x7f) | 0x80, {rip} >> 7, 0x06, 0x23, 1",
        "call rsi",
        "pop rbx",
        "ret",
        ".cfi_endproc",
        rsp = const at!(mc_rsp),
        rbx = const at!(mc_rbx),
        rbp = const at!(mc_rbp),
        r12 = const at!(mc_r12),
        r13 = const at!(mc_r13),
        r14 = const at!(mc_r14),
        r15 = const at!(mc_r15),
        rip = const at!(mc_rip),
    )
}

/// Runs `walk` so that an unwinder that it calls finds the interrupted code of a signal behind the frames of `walk`.
/// Async-signal-safe when `walk` is. On other architectures than AMD64 the walk begins without that help, and may end at
/// the frame of the signal.
///
/// # Safety
///
/// `context` is the third argument of a signal handler with `SA_SIGINFO` that still runs. `walk` does not unwind.
pub(crate) unsafe fn below_signal<F: FnMut()>(context: *mut c_void, mut walk: F) {
    #[cfg(target_arch = "x86_64")]
    if !context.is_null() {
        unsafe extern "C" fn call<F: FnMut()>(walk: *mut c_void) {
            // SAFETY: it is the closure below, which nobody else uses meanwhile
            unsafe { (*walk.cast::<F>())() };
        }
        // SAFETY: `call` gets the closure of its type. The context is only read, and only by an unwinder.
        unsafe { call_below(context, call::<F>, (&raw mut walk).cast()) };
        return;
    }
    let _ = context;
    walk();
}
