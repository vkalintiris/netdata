// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::info::SystemField;

fn applied(output: &str) -> (SystemInfo, usize) {
    let mut info = SystemInfo::default();
    let count = info.apply_startup(output.as_bytes()).applied.len();
    (info, count)
}

// the results are those of system_info_parse_startup() on the same outputs
#[test]
fn startup_lines_are_read_as_in_c() {
    let (info, count) = applied(
        "malformed\n=empty-name\nUNKNOWN_SYSTEM_INFO_KEY=value\nNETDATA_SYSTEM_TOTAL_RAM=\n",
    );
    assert_eq!((info, count), (SystemInfo::default(), 0));
    assert_eq!(applied("\n").1, 0);
    assert_eq!(applied("NETDATA_PROTOCOL_VERSION=1.1\n").1, 1);

    let (info, _) = applied(
        "NETDATA_HOST_OS_NAME=\"A  B\"\r\nNETDATA_SYSTEM_KERNEL_NAME=a=b\rjunk\n\
         NETDATA_SYSTEM_KERNEL_VERSION=\r\n",
    );
    assert_eq!(info.get(SystemField::HostOsName), Some("'A B'"));
    assert_eq!(info.get(SystemField::KernelName), Some("a=b"));
    assert_eq!(info.get(SystemField::KernelVersion), None);

    let (info, _) = applied(
        "NETDATA_SYSTEM_TOTAL_RAM=unknown\nNETDATA_SYSTEM_TOTAL_RAM=5\nNETDATA_SYSTEM_ARCHITECTURE=x",
    );
    assert_eq!(info.get(SystemField::HostRamTotal), Some("5"));
    assert_eq!(info.get(SystemField::Architecture), Some("x"));
}

#[test]
fn a_route_without_an_interface_is_no_network() {
    let (info, count) = applied(
        "NETDATA_SYSTEM_DEFAULT_INTERFACE_NAME=unknown\nNETDATA_SYSTEM_DEFAULT_INTERFACE_IP=unknown\n\
         NETDATA_SYSTEM_DEFAULT_INTERFACE_DETECTION=route\n",
    );
    // the plugins still get what the script said
    assert_eq!((info, count), (SystemInfo::default(), 3));

    let (info, _) = applied(
        "NETDATA_SYSTEM_DEFAULT_INTERFACE_NAME=unknown\nNETDATA_SYSTEM_DEFAULT_INTERFACE_IP=1.2.3.4\n",
    );
    assert_eq!(info.get(SystemField::NetworkDefaultIface), Some("unknown"));
}
