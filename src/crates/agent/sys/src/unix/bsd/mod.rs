// SPDX-License-Identifier: GPL-3.0-or-later
//! What FreeBSD and macOS answer in the same way. Their modules give it out under the names of the interface.

pub(crate) mod files;
pub(crate) mod load;
pub(crate) mod machine;
pub mod mounts;
pub(crate) mod process;
pub mod sysctl;
