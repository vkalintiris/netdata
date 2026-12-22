// SPDX-License-Identifier: GPL-3.0-or-later

//! Linux capability sets, by kernel number (linux/capability.h).

use serde::{Deserialize, Serialize};

const NAMES: [&str; 41] = [
    "chown",
    "dac_override",
    "dac_read_search",
    "fowner",
    "fsetid",
    "kill",
    "setgid",
    "setuid",
    "setpcap",
    "linux_immutable",
    "net_bind_service",
    "net_broadcast",
    "net_admin",
    "net_raw",
    "ipc_lock",
    "ipc_owner",
    "sys_module",
    "sys_rawio",
    "sys_chroot",
    "sys_ptrace",
    "sys_pacct",
    "sys_admin",
    "sys_boot",
    "sys_nice",
    "sys_resource",
    "sys_time",
    "sys_tty_config",
    "mknod",
    "lease",
    "audit_write",
    "audit_control",
    "setfcap",
    "mac_override",
    "mac_admin",
    "syslog",
    "wake_alarm",
    "block_suspend",
    "audit_read",
    "perfmon",
    "bpf",
    "checkpoint_restore",
];

/// A set of capabilities, written in policy files as a list of names without the `cap_` prefix.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct CapSet(u64);

impl CapSet {
    pub const EMPTY: CapSet = CapSet(0);

    pub fn from_names<S: AsRef<str>>(names: &[S]) -> Result<Self, String> {
        names.iter().try_fold(Self::EMPTY, |set, name| {
            let name = name.as_ref();
            NAMES
                .iter()
                .position(|known| *known == name)
                .map(|bit| CapSet(set.0 | 1 << bit))
                .ok_or_else(|| format!("unknown capability '{name}'"))
        })
    }

    pub fn bits(self) -> u64 {
        self.0
    }

    pub fn contains(self, cap: u32) -> bool {
        cap < 64 && self.0 & (1 << cap) != 0
    }
}

impl TryFrom<Vec<String>> for CapSet {
    type Error = String;

    fn try_from(names: Vec<String>) -> Result<Self, String> {
        Self::from_names(&names)
    }
}

impl From<CapSet> for Vec<String> {
    fn from(set: CapSet) -> Self {
        (0..NAMES.len())
            .filter(|bit| set.contains(*bit as u32))
            .map(|bit| NAMES[bit].to_string())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_map_to_kernel_numbers() {
        let set = CapSet::from_names(&["dac_read_search", "sys_ptrace", "bpf"]).unwrap();
        assert_eq!(set.bits(), 1 << 2 | 1 << 19 | 1 << 39);
        assert_eq!(
            Vec::<String>::from(set),
            ["dac_read_search", "sys_ptrace", "bpf"]
        );
    }

    #[test]
    fn unknown_names_are_refused() {
        assert!(CapSet::from_names(&["cap_sys_admin"]).is_err());
    }
}
