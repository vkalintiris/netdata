// SPDX-License-Identifier: GPL-3.0-or-later
//! What an exception of Windows is in the words of the status file, which are those of signals: the C daemon reads no others,
//! and reports of all systems are compared by them.

use std::fmt;

use crate::exit::ExitReason;

/// Not an exception: what the process ends with after `abort()`, and so what other tools show.
pub(crate) const ABORT: u32 = 0xC000_0409;

/// An exception that ended the process.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SignalCode {
    exception: u32,
    mapped: bool,
}

/// What an exception tells about its address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Address {
    /// It is the second parameter: what could not be accessed.
    Accessed,
    /// The instruction itself is at fault.
    Instruction,
    None,
}

struct Meaning {
    reason: ExitReason,
    signal: &'static str,
    code: &'static str,
    /// As Windows calls it.
    text: &'static str,
    address: Address,
}

impl SignalCode {
    /// `mapped` tells whether there is memory at the address that could not be accessed.
    pub fn of_exception(exception: u32, mapped: bool) -> Self {
        Self { exception, mapped }
    }

    fn meaning(&self) -> Meaning {
        use Address::{Accessed, Instruction};
        use ExitReason as Reason;

        let (reason, signal, code, text, address) = match self.exception {
            0xC000_0005 if self.mapped => (
                Reason::SIGSEGV,
                "SIGSEGV",
                "SEGV_ACCERR",
                "access violation",
                Accessed,
            ),
            0xC000_0005 => (
                Reason::SIGSEGV,
                "SIGSEGV",
                "SEGV_MAPERR",
                "access violation",
                Accessed,
            ),
            0xC000_00FD => (
                Reason::SIGSEGV,
                "SIGSEGV",
                "SEGV_ACCERR",
                "stack overflow",
                Accessed,
            ),
            // such as a mapped file on a disk that fails
            0xC000_0006 => (
                Reason::SIGBUS,
                "SIGBUS",
                "BUS_ADRERR",
                "in page error",
                Accessed,
            ),
            0x8000_0002 => (
                Reason::SIGBUS,
                "SIGBUS",
                "BUS_ADRALN",
                "datatype misalignment",
                Instruction,
            ),
            0xC000_001D => (
                Reason::SIGILL,
                "SIGILL",
                "ILL_ILLOPC",
                "illegal instruction",
                Instruction,
            ),
            0xC000_0096 => (
                Reason::SIGILL,
                "SIGILL",
                "ILL_PRVOPC",
                "privileged instruction",
                Instruction,
            ),
            code @ 0xC000_008D..=0xC000_0095 => {
                let (code, text) = match code {
                    0xC000_008D => ("FPE_FLTUND", "denormal operand"),
                    0xC000_008E => ("FPE_FLTDIV", "floating-point division by zero"),
                    0xC000_008F => ("FPE_FLTRES", "inexact floating-point result"),
                    0xC000_0091 => ("FPE_FLTOVF", "floating-point overflow"),
                    0xC000_0093 => ("FPE_FLTUND", "floating-point underflow"),
                    0xC000_0094 => ("FPE_INTDIV", "integer division by zero"),
                    0xC000_0095 => ("FPE_INTOVF", "integer overflow"),
                    _ => ("FPE_FLTINV", "invalid floating-point operation"),
                };
                (Reason::SIGFPE, "SIGFPE", code, text, Instruction)
            }
            0x8000_0003 => (
                Reason::SIGABRT,
                "SIGTRAP",
                "TRAP_BRKPT",
                "breakpoint",
                Address::None,
            ),
            ABORT => (
                Reason::SIGABRT,
                "SIGABRT",
                "SI_TKILL",
                "abort",
                Address::None,
            ),
            // somebody raised it, and nobody wanted it
            _ => (
                Reason::SIGABRT,
                "SIGABRT",
                "SI_USER",
                "unhandled exception",
                Address::None,
            ),
        };
        Meaning {
            reason,
            signal,
            code,
            text,
            address,
        }
    }

    // on other systems only tests need the next two
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn reason(&self) -> ExitReason {
        self.meaning().reason
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn address(&self) -> Address {
        self.meaning().address
    }

    /// The exception itself, for the message: signals have no words for a full stack, for example. Does not allocate.
    pub(crate) fn describe(&self, out: &mut impl fmt::Write) -> fmt::Result {
        write!(
            out,
            "exception 0x{:08X} ({})",
            self.exception,
            self.meaning().text
        )
    }
}

impl fmt::Display for SignalCode {
    /// Such as `SIGSEGV/SEGV_MAPERR`. Does not allocate.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let meaning = self.meaning();
        write!(f, "{}/{}", meaning.signal, meaning.code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exceptions_have_the_names_of_signals() {
        for (exception, mapped, reason, signal, text) in [
            (
                0xC000_0005,
                false,
                ExitReason::SIGSEGV,
                "SIGSEGV/SEGV_MAPERR",
                "access violation",
            ),
            (
                0xC000_0005,
                true,
                ExitReason::SIGSEGV,
                "SIGSEGV/SEGV_ACCERR",
                "access violation",
            ),
            (
                0xC000_00FD,
                true,
                ExitReason::SIGSEGV,
                "SIGSEGV/SEGV_ACCERR",
                "stack overflow",
            ),
            (
                0xC000_0094,
                false,
                ExitReason::SIGFPE,
                "SIGFPE/FPE_INTDIV",
                "integer division by zero",
            ),
            (
                ABORT,
                false,
                ExitReason::SIGABRT,
                "SIGABRT/SI_TKILL",
                "abort",
            ),
            (
                0xE06D_7363,
                false,
                ExitReason::SIGABRT,
                "SIGABRT/SI_USER",
                "unhandled exception",
            ),
        ] {
            let code = SignalCode::of_exception(exception, mapped);
            let mut message = String::new();
            code.describe(&mut message).unwrap();
            assert_eq!(code.reason(), reason);
            assert_eq!(code.to_string(), signal);
            assert_eq!(message, format!("exception 0x{exception:08X} ({text})"));
        }
    }

    #[test]
    fn an_address_is_told_where_there_is_one() {
        let address = |exception| SignalCode::of_exception(exception, false).address();
        assert_eq!(address(0xC000_0005), Address::Accessed);
        assert_eq!(address(0xC000_001D), Address::Instruction);
        assert_eq!(address(ABORT), Address::None);
    }
}
