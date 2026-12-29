// SPDX-License-Identifier: GPL-3.0-or-later
//! What the machine and the build are: system information, hardware identity, build information, machine GUID.

mod info;

pub use info::{FieldDescription, SYSTEM_FIELDS, SystemField, SystemInfo};
