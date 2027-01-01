// SPDX-License-Identifier: GPL-3.0-or-later
//! The questions to the machine.

use std::env;
use std::fs::File;
use std::net::Ipv4Addr;
use std::os::windows::io::AsRawHandle;
use std::ptr;

use nd_sys::HardwareValue;
use nd_sys::windows::registry::{number, text};
use windows_sys::Win32::Foundation::{
    ERROR_BUFFER_OVERFLOW, ERROR_HOST_UNREACHABLE, ERROR_NETWORK_UNREACHABLE, ERROR_NO_DATA,
    ERROR_SUCCESS,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_INCLUDE_PREFIX, GetAdaptersAddresses, GetBestRoute, IP_ADAPTER_ADDRESSES_LH,
    MIB_IPFORWARDROW,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{GET_LENGTH_INFORMATION, IOCTL_DISK_GET_LENGTH_INFO};
use windows_sys::Win32::System::SystemInformation::GetPhysicallyInstalledSystemMemory;
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_UNKNOWN};

use super::registry::has_key;
use crate::windows_facts::{Disks, Facts, Firmware, Route, Version};

pub(super) fn facts() -> Facts {
    let variable = |name| env::var_os(name).is_some_and(|value| !value.is_empty());
    let processor = r"HARDWARE\DESCRIPTION\System\CentralProcessor\0";
    Facts {
        version: version(),
        firmware: firmware(),
        // as C, that of the program, which is not always that of the processor
        architecture: match env::consts::ARCH {
            "aarch64" => "ARM64",
            other => other,
        },
        cpus: nd_sys::cpus(),
        cpu_mhz: number(processor, "~MHz").ok(),
        cpu_model: text(processor, "ProcessorNameString")
            .ok()
            .filter(|model| !model.is_empty()),
        ram: installed_memory(),
        disks: disks(),
        is_kubernetes: variable("KUBERNETES_SERVICE_HOST") && variable("KUBERNETES_SERVICE_PORT"),
        is_windows_container: number(r"SYSTEM\CurrentControlSet\Control", "ContainerType").is_ok(),
        guest_tools: guest_tools(),
        route: default_route(),
    }
}

fn version() -> Version {
    let key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let string = |value| text(key, value).unwrap_or_default();
    let count = |value| number(key, value).unwrap_or(0);
    let kind = text(
        r"SYSTEM\CurrentControlSet\Control\ProductOptions",
        "ProductType",
    );
    Version {
        product_name: string("ProductName"),
        display_version: string("DisplayVersion"),
        edition_id: string("EditionID"),
        build: string("CurrentBuild").trim().parse().unwrap_or(0),
        revision: number(key, "UBR").ok(),
        major: count("CurrentMajorVersionNumber"),
        minor: count("CurrentMinorVersionNumber"),
        // as IsWindowsServer(): all that is not a workstation
        is_server: kind.is_ok_and(|kind| !kind.eq_ignore_ascii_case("WinNT")),
    }
}

fn firmware() -> Firmware {
    let hardware = nd_sys::Hardware::new("");
    let string = |which| {
        let bytes = hardware.value(which).unwrap_or_default();
        String::from_utf8_lossy(&bytes).trim().to_owned()
    };
    Firmware {
        product_name: string(HardwareValue::ProductName),
        product_family: string(HardwareValue::ProductFamily),
        vendor: string(HardwareValue::SystemVendor),
        board_name: string(HardwareValue::BoardName),
    }
}

fn guest_tools() -> Option<&'static str> {
    [
        (r"SOFTWARE\VMware, Inc.\VMware Tools", "vmware"),
        (r"SOFTWARE\Oracle\VirtualBox Guest Additions", "oracle"),
        (r"SOFTWARE\Parallels\Parallels Tools", "parallels"),
    ]
    .into_iter()
    .find(|(key, _)| has_key(key))
    .map(|(_, name)| name)
}

fn installed_memory() -> Option<u64> {
    let mut kib = 0;
    // SAFETY: there is room for the number
    let done = unsafe { GetPhysicallyInstalledSystemMemory(&raw mut kib) };
    (done != 0).then(|| kib.saturating_mul(1024))
}

fn disks() -> Option<Disks> {
    // SAFETY: always safe to call
    let letters = unsafe { GetLogicalDrives() };
    if letters == 0 {
        return None;
    }
    let mut disks = Disks {
        bytes: 0,
        is_complete: true,
    };
    let present = ('A'..='Z')
        .enumerate()
        .filter(|(at, _)| letters & (1 << at) != 0);
    for (_, letter) in present {
        let root = [
            u16::try_from(u32::from(letter)).unwrap_or(0),
            b':'.into(),
            b'\\'.into(),
            0,
        ];
        // SAFETY: the name ends in zero
        let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
        disks.is_complete &= kind != DRIVE_UNKNOWN;
        if kind != DRIVE_FIXED {
            continue;
        }
        match volume_length(letter) {
            Some(length) if length > 0 => disks.bytes = disks.bytes.saturating_add(length),
            _ => disks.is_complete = false,
        }
    }
    Some(disks)
}

/// Bytes of a volume. Only who may read the volume is told: SYSTEM and administrators.
fn volume_length(letter: char) -> Option<u64> {
    let volume = File::open(format!(r"\\.\{letter}:")).ok()?;
    let mut length = GET_LENGTH_INFORMATION { Length: 0 };
    let mut returned = 0;
    // SAFETY: the handle is open, the call takes no input, and the answer has the room that is said
    let done = unsafe {
        DeviceIoControl(
            volume.as_raw_handle(),
            IOCTL_DISK_GET_LENGTH_INFO,
            ptr::null(),
            0,
            (&raw mut length).cast(),
            size_of::<GET_LENGTH_INFORMATION>() as u32,
            &raw mut returned,
            ptr::null_mut(),
        )
    };
    (done != 0)
        .then(|| u64::try_from(length.Length).ok())
        .flatten()
}

/// `netdata_win_default_network()`: the adapter of the best route to 0.0.0.0, and its first address of IPv4.
fn default_route() -> Route {
    let mut route = MIB_IPFORWARDROW::default();
    // SAFETY: there is room for the row
    match unsafe { GetBestRoute(0, 0, &raw mut route) } {
        ERROR_SUCCESS => adapter(route.dwForwardIfIndex),
        ERROR_HOST_UNREACHABLE | ERROR_NETWORK_UNREACHABLE | ERROR_NO_DATA => Route::Absent,
        _ => Route::Unknown,
    }
}

fn adapter(index: u32) -> Route {
    // as 64-bit words, for the alignment of the records
    let mut buffer = vec![0u64; 2048];
    for _ in 0..4 {
        let mut size = u32::try_from(size_of_val(buffer.as_slice())).unwrap_or(u32::MAX);
        let first = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `size` is that of the buffer, which is aligned for the records
        let result = unsafe {
            GetAdaptersAddresses(
                AF_INET.into(),
                GAA_FLAG_INCLUDE_PREFIX,
                ptr::null(),
                first,
                &raw mut size,
            )
        };
        match result {
            // SAFETY: the call wrote a list that lies in the buffer
            ERROR_SUCCESS => return unsafe { find_adapter(first, index) },
            ERROR_NO_DATA => return Route::Absent,
            ERROR_BUFFER_OVERFLOW => buffer.resize((size as usize).div_ceil(8), 0),
            _ => break,
        }
    }
    Route::Unknown
}

/// # Safety
///
/// `next` is the start of a list that `GetAdaptersAddresses()` wrote and that still lives.
unsafe fn find_adapter(mut next: *const IP_ADAPTER_ADDRESSES_LH, index: u32) -> Route {
    // SAFETY: the pointers of the list are null or lead to its records, whose texts end in zero
    unsafe {
        while let Some(adapter) = next.as_ref() {
            next = adapter.Next;
            if adapter.Anonymous1.Anonymous.IfIndex != index {
                continue;
            }
            let mut unicast = adapter.FirstUnicastAddress.as_ref();
            while let Some(entry) = unicast {
                unicast = entry.Next.as_ref();
                let Some(address) = entry.Address.lpSockaddr.cast::<SOCKADDR_IN>().as_ref() else {
                    continue;
                };
                if address.sin_family != AF_INET {
                    continue;
                }
                let interface = from_pointer(adapter.FriendlyName);
                if interface.is_empty() {
                    return Route::Unknown;
                }
                let octets = address.sin_addr.S_un.S_addr.to_ne_bytes();
                return Route::Through {
                    interface,
                    address: Ipv4Addr::from(octets).to_string(),
                };
            }
            return Route::Absent;
        }
    }
    // the route went to an adapter that is not there any more
    Route::Unknown
}

/// # Safety
///
/// The address is null or that of a text that ends in zero.
unsafe fn from_pointer(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    let mut length = 0;
    // SAFETY: the caller vouches for a zero, and nothing behind it is read
    let units = unsafe {
        while *text.add(length) != 0 {
            length += 1;
        }
        std::slice::from_raw_parts(text, length)
    };
    String::from_utf16_lossy(units)
}

#[cfg(test)]
mod tests {
    use super::*;

    // a machine without a network has no default route, but always this adapter, which is the first
    #[test]
    fn an_adapter_is_found_with_its_address() {
        let Route::Through { interface, address } = adapter(1) else {
            panic!("no adapter 1");
        };
        assert!(interface.starts_with("Loopback"), "{interface}");
        assert_eq!(address, "127.0.0.1");
        assert!(matches!(adapter(u32::MAX), Route::Unknown));
    }
}
