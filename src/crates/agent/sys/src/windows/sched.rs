// SPDX-License-Identifier: GPL-3.0-or-later
//! The priority class of the process as a nice level, divided as MSYS and Cygwin do it, with which the C agent runs.

use std::io;

use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass,
    HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, REALTIME_PRIORITY_CLASS,
    SetPriorityClass,
};

use super::check;

pub fn nice_level() -> i32 {
    // SAFETY: always safe to call for the process itself
    match unsafe { GetPriorityClass(GetCurrentProcess()) } {
        REALTIME_PRIORITY_CLASS => -20,
        HIGH_PRIORITY_CLASS => -16,
        ABOVE_NORMAL_PRIORITY_CLASS => -8,
        BELOW_NORMAL_PRIORITY_CLASS => 8,
        IDLE_PRIORITY_CLASS => 16,
        _ => 0,
    }
}

/// Sets the class for this level; [`nice_level`] then tells that of the class. The class above all others is not used, with
/// which a busy process stops the mouse and the disks.
pub fn set_nice_level(level: i32) -> io::Result<()> {
    let class = match level {
        ..=-13 => HIGH_PRIORITY_CLASS,
        -12..=-5 => ABOVE_NORMAL_PRIORITY_CLASS,
        -4..=3 => NORMAL_PRIORITY_CLASS,
        4..=11 => BELOW_NORMAL_PRIORITY_CLASS,
        12.. => IDLE_PRIORITY_CLASS,
    };
    // SAFETY: always safe to call for the process itself
    check(unsafe { SetPriorityClass(GetCurrentProcess(), class) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_level_becomes_a_class() {
        // the priority is that of the whole process
        nd_test::alone!(|| {
            let before = nice_level();
            set_nice_level(before + 9).unwrap();
            assert_eq!(nice_level(), if before == 0 { 8 } else { 16 });
            set_nice_level(19).unwrap();
            assert_eq!(nice_level(), 16);
            set_nice_level(before).unwrap();
            assert_eq!(nice_level(), before);
        });
    }
}
