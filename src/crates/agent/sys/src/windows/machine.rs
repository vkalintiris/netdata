// SPDX-License-Identifier: GPL-3.0-or-later
//! Memory, processors, clocks and identity of the machine.

use std::io;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::NetworkManagement::IpHelper::{
    ConvertInterfaceAliasToLuid, ConvertInterfaceLuidToIndex, ConvertInterfaceNameToLuidW,
};
use windows_sys::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows_sys::Win32::System::SystemInformation::{
    GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{ALL_PROCESSOR_GROUPS, GetActiveProcessorCount};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};

use super::registry;
use super::text::wide;
use crate::Memory;

fn memory_status() -> Option<MEMORYSTATUSEX> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure is ours and tells its size
    (unsafe { GlobalMemoryStatusEx(&raw mut status) } != 0).then_some(status)
}

/// The memory of the machine.
pub fn memory() -> Option<Memory> {
    memory_status().map(|status| Memory {
        total: status.ullTotalPhys,
        available: status.ullAvailPhys,
    })
}

/// The memory that this process can still take. Windows promises no more than memory and page files hold together, so an
/// allocation can fail while much is free.
pub fn memory_in_reach() -> Option<Memory> {
    memory_status().map(|status| Memory {
        total: status.ullTotalPhys,
        available: status.ullAvailPhys.min(status.ullAvailPageFile),
    })
}

/// What Windows promises to programs: the commit limit, which is memory and page files together, and what is left of it.
pub fn commit() -> Option<Memory> {
    memory_status().map(|status| Memory {
        total: status.ullTotalPageFile,
        available: status.ullAvailPageFile,
    })
}

/// Bytes of memory that the system can use.
pub fn physical_memory() -> u64 {
    memory_status().map_or(0, |status| status.ullTotalPhys)
}

/// The processors that the machine uses, in all groups: a group has 64 at most.
pub fn cpus() -> Option<usize> {
    // SAFETY: always safe to call
    let count = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
    usize::try_from(count).ok().filter(|count| *count > 0)
}

/// The processors that a container may use: there are no control groups.
pub fn cpuset() -> Option<usize> {
    None
}

/// How long the machine runs, with the time that it slept. It grows in steps of 10 to 16 ms.
#[inline]
pub fn since_boot() -> Duration {
    // SAFETY: always safe to call
    Duration::from_millis(unsafe { GetTickCount64() })
}

/// The DNS name of the machine.
pub fn host_name() -> io::Result<String> {
    registry::text(
        r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters",
        "Hostname",
    )
}

/// Where Windows is installed: `C:\Windows`.
pub fn windows_directory() -> PathBuf {
    std::env::var_os("SystemRoot").map_or_else(|| r"C:\Windows".into(), PathBuf::from)
}

/// The file with the names of ports, `/etc/services` of other systems.
pub fn services_file() -> PathBuf {
    windows_directory().join(r"System32\drivers\etc\services")
}

/// The UUID of the machine, which the setup of Windows made.
pub fn machine_id() -> impl Iterator<Item = String> {
    registry::text(r"SOFTWARE\Microsoft\Cryptography", "MachineGuid")
        .into_iter()
        .map(|text| text.trim().to_owned())
}

/// An id made from the second in which the machine started, since the kernel has none. That second moves when the clock is
/// set: two ids of one boot can differ by a little.
///
/// Its first half is zero, which tells it from a UUID, and the second is the number.
pub fn boot_id() -> Option<[u8; 16]> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    let second = now.checked_sub(since_boot())?.as_secs();
    let mut id = [0; 16];
    let (_, half) = id.split_at_mut(8);
    half.copy_from_slice(&second.to_ne_bytes());
    Some(id)
}

/// Whether the files of the host can be below a directory: a container of Windows has no such mounts.
pub fn check_host_prefix(prefix: &str) -> Result<(), String> {
    Err(format!(
        "path '{prefix}' cannot have the files of another system on Windows"
    ))
}

/// The index of a network interface, whose name is that of the settings (`Ethernet 2`) or that of the system
/// (`ethernet_32769`).
pub fn interface_index(name: &str) -> Option<u32> {
    let name = wide(name).ok()?;
    let mut luid = NET_LUID_LH::default();
    // SAFETY: the name ends in zero, and there is room for the id
    let unknown = unsafe {
        ConvertInterfaceAliasToLuid(name.as_ptr(), &raw mut luid) != 0
            && ConvertInterfaceNameToLuidW(name.as_ptr(), &raw mut luid) != 0
    };
    if unknown {
        return None;
    }
    let mut index = 0;
    // SAFETY: both are ours
    let result = unsafe { ConvertInterfaceLuidToIndex(&raw const luid, &raw mut index) };
    (result == 0).then_some(index)
}

/// Whether the machine goes down.
pub fn system_is_shutting_down() -> bool {
    // SAFETY: always safe to call
    unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;
    use crate::{Hardware, HardwareValue};

    #[test]
    fn windows_management_says_the_same() {
        let script = "$c = Get-CimInstance Win32_ComputerSystem; $o = Get-CimInstance Win32_OperatingSystem; \
            $p = Get-CimInstance Win32_ComputerSystemProduct; $b = Get-CimInstance Win32_BIOS; \
            $c.TotalPhysicalMemory; $c.NumberOfLogicalProcessors; \
            ([DateTimeOffset]$o.LastBootUpTime).ToUnixTimeSeconds(); $c.Model; $p.UUID; $b.SMBIOSBIOSVersion";
        let output = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let mut lines = text.lines().map(str::trim);
        let mut next = || lines.next().unwrap().to_owned();

        assert_eq!(memory().unwrap().total, next().parse::<u64>().unwrap());
        assert_eq!(cpus().unwrap(), next().parse::<usize>().unwrap());
        let id = boot_id().unwrap();
        assert_eq!(id[..8], [0; 8]);
        let started = u64::from_ne_bytes(id[8..].try_into().unwrap());
        assert!(started.abs_diff(next().parse().unwrap()) <= 3, "{text}");

        let hardware = Hardware::new("");
        let value = |value| {
            let value = hardware.value(value).unwrap_or_default();
            String::from_utf8(value).unwrap()
        };
        assert_eq!(value(HardwareValue::ProductName).trim(), next());
        let uuid = next().to_lowercase();
        // of zeros where the firmware was not given one, which is none for us
        let uuid = uuid.as_str();
        let uuid = if uuid.trim_matches(['0', '-']).is_empty() {
            ""
        } else {
            uuid
        };
        assert_eq!(value(HardwareValue::SystemUuid), uuid);
        assert_eq!(value(HardwareValue::BiosVersion).trim(), next());
    }

    #[test]
    fn the_machine_has_an_id_and_an_interface_for_itself() {
        let id = machine_id().next().unwrap();
        assert_eq!((id.len(), id.matches('-').count()), (36, 4));
        // the name of the settings is in the language of the machine, this one is not
        assert_eq!(interface_index("loopback_0"), Some(1));
        assert!(!system_is_shutting_down());
    }
}
