// SPDX-License-Identifier: GPL-3.0-or-later
//! The load of the machine: `vm.loadavg`, a `struct loadavg`.

use std::io;

use super::sysctl::{self, kernel_structures};

#[repr(C)]
struct LoadAverage {
    load: [u32; 3],
    scale: libc::c_long,
}

kernel_structures!(LoadAverage);

/// The load of the last 1, 5 and 15 minutes.
pub fn load_average() -> io::Result<[f64; 3]> {
    let average: LoadAverage = sysctl::structure(c"vm.loadavg")?;
    if average.scale <= 0 {
        return Err(io::Error::other("vm.loadavg has no scale"));
    }
    Ok(average
        .load
        .map(|one| f64::from(one) / average.scale as f64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kernel_answers() {
        assert_eq!(size_of::<LoadAverage>(), 24);
        assert!(load_average().is_ok_and(|load| load.iter().all(|l| *l >= 0.0)));
    }
}
