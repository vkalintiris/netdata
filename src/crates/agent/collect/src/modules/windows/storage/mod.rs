// SPDX-License-Identifier: GPL-3.0-or-later
//! Disks: [`disks`] are the physical ones, [`volumes`] is the space on what is mounted, whose names come from the
//! [`registry`]. Users have one option and one section for both, but the volumes have a thread of their own, as they wait a
//! moment for one that is slow.

mod disks;
mod registry;
#[cfg(test)]
mod tests;
mod volumes;

#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub(super) use windows::{DISKS, VOLUMES};
