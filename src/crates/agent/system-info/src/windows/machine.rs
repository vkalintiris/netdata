// SPDX-License-Identifier: GPL-3.0-or-later
//! The questions to the machine.

use std::env;
use std::path::Path;

use nd_sys::HardwareValue;
use nd_sys::windows::registry::{number, text};
use nd_sys::windows::{DriveKind, drive_kind, network_adapters, volume_length};
use windows_sys::Win32::Foundation::{
    ERROR_HOST_UNREACHABLE, ERROR_NETWORK_UNREACHABLE, ERROR_NO_DATA, ERROR_SUCCESS,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{GetBestRoute, MIB_IPFORWARDROW};
use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
use windows_sys::Win32::System::SystemInformation::GetPhysicallyInstalledSystemMemory;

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
        let kind = drive_kind(Path::new(&format!(r"{letter}:\")));
        let kind = kind.unwrap_or(DriveKind::Unknown);
        disks.is_complete &= kind != DriveKind::Unknown;
        if kind != DriveKind::Fixed {
            continue;
        }
        match volume_length(letter) {
            Ok(length) if length > 0 => disks.bytes = disks.bytes.saturating_add(length),
            _ => disks.is_complete = false,
        }
    }
    Some(disks)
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
    let Ok(adapters) = network_adapters() else {
        return Route::Unknown;
    };
    if adapters.is_empty() {
        return Route::Absent;
    }
    // the route can go to an adapter that is not there any more
    let Some(adapter) = adapters.into_iter().find(|adapter| adapter.index == index) else {
        return Route::Unknown;
    };
    match adapter.addresses.iter().find(|address| address.is_ipv4()) {
        Some(_) if adapter.friendly_name.is_empty() => Route::Unknown,
        Some(address) => Route::Through {
            address: address.to_string(),
            interface: adapter.friendly_name,
        },
        None => Route::Absent,
    }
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
