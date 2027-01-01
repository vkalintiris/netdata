// SPDX-License-Identifier: GPL-3.0-or-later
//! The types in which every system answers.

/// In bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    pub total: u64,
    /// What programs can get without swapping.
    pub available: u64,
}

/// What a file system has room for. Sizes are in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    pub total: u64,
    /// What this user can still write.
    pub available: u64,
    pub files: u64,
    pub files_available: u64,
    pub read_only: bool,
}

/// A value that the firmware tells about the machine (SMBIOS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardwareValue {
    SystemVendor,
    SystemUuid,
    /// What the maker calls the model inside, where [`Self::ProductName`] is a name for people: only macOS has both.
    ProductId,
    ProductName,
    ProductVersion,
    ProductSku,
    ProductFamily,
    BoardName,
    BoardVersion,
    BoardVendor,
    ChassisType,
    ChassisVendor,
    ChassisVersion,
    BiosDate,
    BiosRelease,
    BiosVersion,
    BiosVendor,
}

/// What the kernel says about the clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockState {
    pub synchronized: bool,
    /// The `STA_*` bits.
    pub status: i32,
    /// In microseconds, or nanoseconds with `STA_NANO`.
    pub offset: i64,
}

/// Bytes of this process in memory, and its threads. `None` for what the system does not tell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessMemory {
    pub resident: Option<u64>,
    pub anonymous: Option<u64>,
    pub file: Option<u64>,
    pub shared: Option<u64>,
    pub swap: Option<u64>,
    pub threads: Option<u64>,
}

/// A thread of this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thread<'a> {
    pub id: u64,
    /// As much as the kernel keeps of it.
    pub name: &'a str,
    /// Microseconds of processor since its start, in user mode.
    pub user: u64,
    /// The same for the kernel.
    pub system: u64,
}

/// Bytes that the allocator holds.
pub struct Allocator {
    /// In arenas, used or free.
    pub arenas: usize,
    /// Free in arenas.
    pub free: usize,
    /// Free at the top, so that it could be given back.
    pub releasable: usize,
    /// Mapped for large buffers.
    pub mapped: usize,
}
