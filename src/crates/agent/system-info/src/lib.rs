// SPDX-License-Identifier: GPL-3.0-or-later
//! What the machine and the build are: system information, build information, machine GUID and timezone.
//!
//! The hardware and product names of DMI belong to the status file, which hands them to
//! [`SystemInfo::set_hardware`].
//!
//! Some answers change while the daemon runs. Ask again from time to time: a [`RuntimeDetection`] goes to
//! [`SystemInfo::update`], and the timezone is detected again in [`timezone`]. Tell whoever keeps a copy.

#![forbid(unsafe_code)]

mod buildinfo;
mod export;
mod guid;
mod info;
mod runtime;
mod script;
pub mod timezone;

pub use buildinfo::{
    BuildInfo, BuildInputs, BuildSlot, Directories, InstallType, Runtime, SystemMemory,
};
pub use export::{NodeInfo, STREAMING_COLUMNS, StreamingColumn};
pub use guid::{MachineGuid, machine_guid};
pub use info::{
    FieldDescription, SYSTEM_FIELDS, SystemField, SystemInfo, label_is_owned, label_is_runtime,
};
pub use runtime::RuntimeDetection;
pub use script::{SCRIPT_OUTPUT_MAX, SCRIPT_TIMEOUT, ScriptError, StartupAnswer};
