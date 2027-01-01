// SPDX-License-Identifier: GPL-3.0-or-later
//! The resource limits of the process. The type of a limit differs between systems; here it is `u64`, and a limit that does
//! not exist is a very large number.

use std::io;

use nix::sys::resource::{RLIM_INFINITY, Resource, getrlimit, rlim_t, setrlimit};

// `rlim_t` is `u64` on some systems and `i64` on others
#[allow(clippy::useless_conversion)]
fn number(limit: rlim_t) -> u64 {
    u64::try_from(limit).unwrap_or(u64::MAX)
}

#[allow(clippy::useless_conversion)]
fn limit(number: u64) -> rlim_t {
    rlim_t::try_from(number).unwrap_or(RLIM_INFINITY)
}

/// How many files the process may have open: what holds now, and to what it may be raised. Where the kernel keeps to a lower
/// number than it was asked for, it is that one.
pub fn open_files_limits() -> io::Result<(u64, u64)> {
    let (soft, hard) = getrlimit(Resource::RLIMIT_NOFILE)?;
    let most = crate::system::most_open_files();
    Ok((number(soft).min(most), number(hard).min(most)))
}

pub fn set_open_files_limits(soft: u64, hard: u64) -> io::Result<()> {
    Ok(setrlimit(
        Resource::RLIMIT_NOFILE,
        limit(soft),
        limit(hard),
    )?)
}
