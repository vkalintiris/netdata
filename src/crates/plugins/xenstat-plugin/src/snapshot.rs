// SPDX-License-Identifier: GPL-3.0-or-later
//! What one look at a Xen host gives. Plain values, copied out of the libraries.

/// The host and its domains at one moment.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub host: Host,
    pub domains: Vec<Domain>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Host {
    pub cpus: u32,
    pub cpu_hz: u64,
    pub total_memory: u64,
    pub free_memory: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Domain {
    /// The number of the running domain. A reboot changes it, the name and the UUID stay.
    pub id: u32,
    /// As xenstore has it, so with any byte but NUL.
    pub name: Vec<u8>,
    /// In the usual form of 36 characters. `None` while it is not known: the domain is counted and has no charts.
    pub uuid: Option<String>,
    pub states: States,
    /// Time on all processors since the domain started.
    pub cpu_ns: u64,
    pub memory: Memory,
    /// By number of the virtual processor.
    pub vcpus: Vec<Vcpu>,
    /// In no particular order.
    pub disks: Vec<Disk>,
    /// In no particular order.
    pub nics: Vec<Nic>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct States {
    pub running: bool,
    pub blocked: bool,
    pub paused: bool,
    pub shutdown: bool,
    pub crashed: bool,
    pub dying: bool,
}

/// Bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Memory {
    pub current: u64,
    /// `None` for a domain without a limit.
    pub maximum: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Vcpu {
    pub online: bool,
    pub ns: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Disk {
    /// The device number of the backend, such as 51712 for `xvda`.
    pub device: u32,
    /// `None` when the statistics of the disk could not be read.
    pub counters: Option<DiskCounters>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DiskCounters {
    /// Requests that had to wait because the backend was out of resources.
    pub out_of_requests: u64,
    pub read_requests: u64,
    pub write_requests: u64,
    pub read_sectors: u64,
    pub write_sectors: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Nic {
    /// The number of the interface in its domain.
    pub number: u32,
    /// As the interface of dom0 counts, which is the backend of the one of the guest.
    pub received: Traffic,
    pub sent: Traffic,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Traffic {
    pub bytes: u64,
    pub packets: u64,
    pub errors: u64,
    pub drops: u64,
}

/// Where snapshots come from: the libraries of Xen, or a test.
pub trait Source {
    /// `None` when nothing could be read this time.
    fn snapshot(&mut self) -> Option<Snapshot>;
}
