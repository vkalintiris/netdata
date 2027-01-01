// SPDX-License-Identifier: GPL-3.0-or-later
//! What Linux and FreeBSD have in common, and macOS has not: `O_PATH`, scheduling policies, changes of all three ids at once,
//! the processor time of one thread, and an unwinder that can pass the frame of a signal.

pub(crate) mod interrupted;
pub(crate) mod pinned;
pub(crate) mod policy;
pub(crate) mod process;
pub(crate) mod storage;
pub(crate) mod user;
