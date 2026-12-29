// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

const KEYS: [&str; 6] = [
    "NETDATA_SYSTEM_CPU_LOGICAL_CPU_COUNT",
    "NETDATA_SYSTEM_TOTAL_RAM",
    "NETDATA_SYSTEM_TOTAL_DISK_SIZE",
    "NETDATA_SYSTEM_DEFAULT_INTERFACE_NAME",
    "NETDATA_SYSTEM_DEFAULT_INTERFACE_IP",
    "NETDATA_SYSTEM_DEFAULT_INTERFACE_DETECTION",
];
const CPUS: &str = KEYS[0];
const RAM: &str = KEYS[1];
const DISK: &str = KEYS[2];
const NAME: &str = KEYS[3];
const IP: &str = KEYS[4];
const METHOD: &str = KEYS[5];

/// A whole response: the named records, and a failure for every other runtime field.
fn response(records: &[(&str, char, &str)]) -> String {
    let mut out = "NETDATA_SYSTEM_INFO_V1\n".to_string();
    for key in KEYS {
        let (status, value) = records
            .iter()
            .find(|r| r.0 == key)
            .map_or(('F', ""), |r| (r.1, r.2));
        out.push_str(&format!("{status}\t{key}\t{value}\n"));
    }
    out + "NETDATA_SYSTEM_INFO_END\n"
}

fn accepts(text: &str) -> bool {
    RuntimeDetection::parse(text.as_bytes()).is_some()
}

// the verdicts are those of system_info_parse_runtime(), run on the same responses
#[test]
fn accepts_what_c_accepts() {
    for value in ["18446744073709551615", "007"] {
        assert!(accepts(&response(&[(RAM, 'V', value)])), "{value:?}");
    }
    let bad = [
        "-1",
        "1.5",
        "18446744073709551616",
        "0",
        "unknown",
        "",
        "+1",
        "1 ",
    ];
    for value in bad {
        assert!(!accepts(&response(&[(RAM, 'V', value)])), "{value:?}");
    }
    assert!(accepts(&response(&[(CPUS, 'V', "4294967295")])));
    assert!(!accepts(&response(&[(CPUS, 'V', "4294967296")])));
    assert!(accepts(&response(&[(DISK, 'V', "0")])));
    for status in ['A', 'U', 'F'] {
        assert!(accepts(&response(&[(RAM, status, "")])), "{status}");
    }
    assert!(!accepts(&response(&[(RAM, 'F', "x")])));
    assert!(!accepts(&response(&[(RAM, 'X', "")])));
    // one route: all three or none
    assert!(!accepts(&response(&[(NAME, 'A', "")])));
    assert!(accepts(&response(&[
        (NAME, 'A', ""),
        (IP, 'A', ""),
        (METHOD, 'A', "")
    ])));
    for name in ["e\r", "a\tb"] {
        assert!(!accepts(&response(&[
            (NAME, 'V', name),
            (IP, 'V', "1"),
            (METHOD, 'V', "x")
        ])));
    }

    let whole = response(&[]);
    let header = "NETDATA_SYSTEM_INFO_V1\n";
    let extra = |line: &str| whole.replacen(header, &format!("{header}{line}"), 1);
    for text in [
        format!("{whole}x\n"),
        whole.trim_end().to_string(),
        format!("{header}NETDATA_SYSTEM_INFO_END\n"),
        header.to_string(),
        String::new(),
        extra("PID123\n"),
        extra("F\tUNRECOGNIZED\t\n"),
        extra("F\tNETDATA_SYSTEM_CPU_FREQ\t\n"),
        extra(&format!("F\t{RAM}\t\n")),
        whole.replacen("F\t", "F ", 1),
        whole.replacen("\t\n", "\n", 1),
        whole.replacen("F\t", "FF\t", 1),
        whole.replace('\n', "\r\n"),
        whole.replacen(&format!("F\t{RAM}\t\n"), "", 1),
    ] {
        assert!(!accepts(&text), "{text:?}");
    }
}

#[test]
fn values_and_absences_change_the_fields_and_failures_do_not() {
    let mut info = SystemInfo::default();
    info.set_by_name(RAM, "1024");
    info.set_by_name(CPUS, "8");
    info.set_by_name(NAME, "eth0");

    let detection = RuntimeDetection::parse(
        response(&[
            (RAM, 'V', "2048"),
            (NAME, 'A', ""),
            (IP, 'A', ""),
            (METHOD, 'A', ""),
        ])
        .as_bytes(),
    )
    .unwrap();
    assert!(info.update(&detection));
    assert_eq!(info.get(SystemField::HostRamTotal), Some("2048"));
    assert_eq!(info.get(SystemField::HostCores), Some("8"));
    assert_eq!(info.get(SystemField::NetworkDefaultIface), None);
    assert!(!info.update(&detection));
}

#[test]
fn only_runtime_fields_are_detected() {
    let mut detection = RuntimeDetection::default();
    assert!(!detection.set("NETDATA_SYSTEM_L4T_VERSION", None));
    assert!(!detection.set("NETDATA_SYSTEM_CPU_FREQ", Some("3000000000")));
    assert!(!detection.set("NETDATA_SYSTEM_CPU_MODEL", Some("new model")));
}
