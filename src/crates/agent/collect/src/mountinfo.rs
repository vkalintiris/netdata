// SPDX-License-Identifier: GPL-3.0-or-later
//! The mounts of the host, for the modules of disks, disk space and cgroups.

use std::{
    collections::{HashMap, HashSet},
    io,
    path::PathBuf,
};

use nd_text::sanitize;

use crate::{
    Env,
    file::{Separators, number, read_once},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    /// The number of this mount. What is mounted at the same place later has another one.
    pub number: u32,
    pub major: u32,
    pub minor: u32,
    /// What is mounted, within its filesystem.
    pub root: String,
    pub point: String,
    /// Where the mount point is seen from here.
    pub path: PathBuf,
    /// The mount point as a part of a chart id.
    pub id: String,
    /// As `ext4`.
    pub filesystem: String,
    /// As `/dev/sda1`.
    pub source: String,
    pub super_options: String,
    /// Not a filesystem with files of users, as `proc`.
    pub dummy: bool,
    pub remote: bool,
    /// Another mount shows more of the same filesystem.
    pub bind: bool,
    pub read_only: bool,
    /// systemd makes it read-only for services, so that it says nothing about the host.
    pub protected: bool,
}

impl Mount {
    /// The last part of the source.
    pub fn source_name(&self) -> &str {
        self.source.rsplit('/').next().unwrap_or_default()
    }
    pub fn has_super_option(&self, option: &str) -> bool {
        self.super_options.split(',').any(|one| one == option)
    }
}

const DUMMY: [&str; 13] = [
    "autofs",
    "proc",
    "subfs",
    "debugfs",
    "devpts",
    "fusectl",
    "mqueue",
    "rpc_pipefs",
    "sysfs",
    "devfs",
    "kernfs",
    "ignore",
    "none",
];
const PROTECTED: [&str; 11] = [
    "/home",
    "/root",
    "/usr",
    "/boot",
    "/efi",
    "/etc",
    "/run/user",
    "/lib",
    "/lib64",
    "/bin",
    "/sbin",
];

/// Reads them all, each mount point once.
pub fn read(env: &Env) -> io::Result<Vec<Mount>> {
    // in a container that has the root of the host under `<prefix>/root`
    if let Ok(text) = read_once(&env.host_path("/root/proc/1/mountinfo")) {
        let root = env.host_path("/root");
        let seen_at = |point: &str| root.join(point.trim_start_matches('/'));
        return Ok(parse(&text, seen_at));
    }
    let text = read_once(&env.host_path("/proc/self/mountinfo"))
        .or_else(|_| read_once(&env.host_path("/proc/1/mountinfo")))?;
    Ok(parse(&text, |point| PathBuf::from(point)))
}

fn parse(text: &str, seen_at: impl Fn(&str) -> PathBuf) -> Vec<Mount> {
    let mut mounts: Vec<Mount> = Vec::new();
    let mut points = HashSet::new();
    // the mount that shows most of each filesystem so far
    let mut widest: HashMap<(u32, u32), usize> = HashMap::new();
    for line in text.lines() {
        let mut words = Separators::SPACE.words(line);
        let (Some(mount_number), Some(device), Some(root), Some(point), Some(options)) = (
            words.next(),
            words.nth(1),
            words.next(),
            words.next(),
            words.next(),
        ) else {
            continue;
        };
        let Some((major, minor)) = device.split_once(':') else {
            continue;
        };
        if !points.insert(point) {
            continue;
        }
        let mut rest = words.skip_while(|word| !word.starts_with('-')).skip(1);
        let mut next = || rest.next().unwrap_or_default();
        let (filesystem, source, super_options) = (next(), unescape(next()), next());

        let point = unescape(point);
        let id = sanitize::fix_chart_name(&point);
        let device_number = |word| u32::try_from(number(word)).unwrap_or_default();
        let is_read_only = |options: &str| options.split(',').any(|one| one == "ro");
        let mut mount = Mount {
            number: device_number(mount_number),
            major: device_number(major),
            minor: device_number(minor),
            root: root.into(),
            path: seen_at(&point),
            id: String::from_utf8_lossy(&id).into_owned(),
            dummy: DUMMY.contains(&filesystem),
            remote: source.contains(':')
                || (source.starts_with("//") && matches!(filesystem, "smbfs" | "cifs"))
                || source == "-hosts",
            bind: false,
            read_only: is_read_only(options) || is_read_only(super_options),
            protected: PROTECTED.contains(&point.as_str()),
            filesystem: filesystem.into(),
            source,
            super_options: super_options.into(),
            point,
        };
        let here = mounts.len();
        let known = widest.entry((mount.major, mount.minor)).or_insert(here);
        match mounts.get_mut(*known) {
            Some(other) if mount.root.len() < other.root.len() => {
                other.bind = true;
                *known = here;
            }
            Some(_) => mount.bind = true,
            None => {}
        }
        mounts.push(mount);
    }
    mounts
}

/// `\040` is a space.
fn unescape(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((byte, after)) = rest.split_first() {
        rest = after;
        if *byte != b'\\' {
            out.push(*byte);
            continue;
        }
        match after {
            [
                a @ b'0'..=b'7',
                b @ b'0'..=b'7',
                c @ b'0'..=b'7',
                after @ ..,
            ] => {
                let digit = |byte: &u8| u32::from(byte - b'0');
                out.push((digit(a) * 64 + digit(b) * 8 + digit(c)) as u8);
                rest = after;
            }
            _ => out.push(b'_'),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounts_of_one_filesystem_are_told_apart() {
        let text = "\
22 1 8:1 /sub /mnt/part rw,relatime shared:1 master:2 - ext4 /dev/sda1 rw\n\
23 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 ro,errors=remount-ro\n\
24 1 8:1 /home /home rw - ext4 /dev/sda1 rw\n\
25 1 0:5 / /proc rw - proc proc rw\n\
26 1 0:6 / /mnt/a\\040b\\x rw - nfs4 server:/data rw,vers=4.2\n\
27 1 0:7 / / rw - tmpfs tmpfs rw\n\
broken line\n";
        let mounts = parse(text, |point| format!("/seen{point}").into());
        let points: Vec<_> = mounts.iter().map(|m| (&*m.point, m.bind)).collect();
        assert_eq!(
            points,
            [
                ("/mnt/part", true),
                ("/", false),
                ("/home", true),
                ("/proc", false),
                ("/mnt/a b_x", false)
            ]
        );
        assert!(mounts[1].read_only && !mounts[0].read_only);
        assert!(mounts[2].protected && mounts[3].dummy && mounts[4].remote);
        assert_eq!(mounts[4].path, PathBuf::from("/seen/mnt/a b_x"));
        assert_eq!(mounts[1].source_name(), "sda1");
        assert_eq!((mounts[0].number, mounts[4].number), (22, 26));
        assert!(mounts[4].has_super_option("vers=4.2") && !mounts[4].has_super_option("vers"));
    }
}
