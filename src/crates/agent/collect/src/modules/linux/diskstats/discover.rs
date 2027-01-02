// SPDX-License-Identifier: GPL-3.0-or-later
//! What a disk is: its name, ids, type and mount point. Asked once, when the disk appears.

use std::{
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};

use nd_text::{SimplePattern, sanitize};

use crate::{Env, read_once};

/// The device numbers of a block device, following links. A test has no block devices, so it gives its own.
pub(super) type Probe = fn(&Path) -> Option<(u64, u64)>;

pub(super) fn block_device(path: &Path) -> Option<(u64, u64)> {
    let metadata = fs::metadata(path).ok()?;
    let device = metadata.rdev();
    metadata
        .file_type()
        .is_block_device()
        .then(|| (nix::sys::stat::major(device), nix::sys::stat::minor(device)))
}

/// Puts `values` in the places of `%s` and `%lu`, in order.
pub(super) fn fill(template: &str, values: &[&str]) -> PathBuf {
    let mut values = values.iter();
    let mut out = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while let Some(at) = rest.find('%') {
        let (before, place) = rest.split_at(at);
        out.push_str(before);
        let size = ["%lu", "%s", "%u", "%d"]
            .iter()
            .find(|p| place.starts_with(**p))
            .map(|p| p.len());
        match size {
            Some(_) => out.push_str(values.next().copied().unwrap_or_default()),
            None => out.push('%'),
        }
        rest = place.get(size.unwrap_or(1)..).unwrap_or_default();
    }
    out.push_str(rest);
    out.into()
}

/// Where to look, from the options.
pub(super) struct Paths {
    block_device: String,
    bcache: String,
    virtual_device: String,
    device_info: String,
    device_mapper: String,
    dev_disk: String,
    sys_block: String,
    by_label: String,
    by_id: String,
    veritas: String,
}

impl Paths {
    pub fn read(env: &Env) -> Self {
        let options = env.options();
        let path = |name: &str, default: &str| {
            let prefix = env.setup.host_prefix.to_string_lossy();
            options.text(name, &format!("{prefix}{default}"))
        };
        Self {
            block_device: path("path to get block device", "/sys/block/%s"),
            bcache: path("path to get block device bcache", "/sys/block/%s/bcache"),
            virtual_device: path(
                "path to get virtual block device",
                "/sys/devices/virtual/block/%s",
            ),
            device_info: path(
                "path to get block device infos",
                "/sys/dev/block/%lu:%lu/%s",
            ),
            device_mapper: path("path to device mapper", "/dev/mapper"),
            dev_disk: path("path to /dev/disk", "/dev/disk"),
            sys_block: path("path to /sys/block", "/sys/block"),
            by_label: path("path to /dev/disk/by-label", "/dev/disk/by-label"),
            by_id: path("path to /dev/disk/by-id", "/dev/disk/by-id"),
            veritas: path("path to /dev/vx/dsk", "/dev/vx/dsk"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Unknown,
    Physical,
    Partition,
    Virtual,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Physical => "physical",
            Self::Partition => "partition",
            Self::Virtual => "virtual",
        }
    }
}

pub(super) struct Found {
    /// What users see.
    pub name: String,
    /// The id of its charts.
    pub chart_id: String,
    pub kind: Kind,
    pub by_id: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub bcache: Option<PathBuf>,
}

pub(super) struct Naming {
    pub paths: Paths,
    pub by_id: bool,
    pub preferred: SimplePattern,
    pub probe: Probe,
}

impl Naming {
    /// The name of a link to the device in this directory: the first that the preferred ids match, else the first.
    fn link_in(
        &self,
        dir: &Path,
        device: (u64, u64),
        disk: &str,
        prefix: &str,
        depth: u32,
    ) -> Option<String> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) => {
                tracing::debug!("cannot open the directory '{}': {error}", dir.display());
                return None;
            }
        };
        let mut first = None;
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let file_name = entry.file_name();
            let file_name = file_name.to_string_lossy();
            let name = if prefix.is_empty() {
                file_name.to_string()
            } else {
                format!("{prefix}_{file_name}")
            };
            if kind.is_dir() {
                if depth > 0
                    && let Some(found) = self.link_in(&entry.path(), device, disk, &name, depth - 1)
                {
                    return Some(found);
                }
                continue;
            }
            let target = if kind.is_symlink() {
                match fs::read_link(entry.path()) {
                    Ok(target) => dir.join(target),
                    Err(error) => {
                        tracing::error!(
                            "cannot read the link '{}': {error}",
                            entry.path().display()
                        );
                        continue;
                    }
                }
            } else if kind.is_block_device() || kind.is_file() {
                entry.path()
            } else {
                continue;
            };
            if (self.probe)(&target) != Some(device)
                || target.file_name().is_none_or(|of| of != disk)
            {
                continue;
            }
            if self.preferred.matches(&name) {
                return Some(name);
            }
            first.get_or_insert(name);
        }
        first
    }

    fn name(&self, device: (u64, u64), disk: &str) -> String {
        let paths = &self.paths;
        let find = |dir: &str, prefix: &str, depth| {
            if dir.is_empty() {
                None
            } else {
                self.link_in(Path::new(dir), device, disk, prefix, depth)
            }
        };
        let name = find(&paths.device_mapper, "", 0)
            .or_else(|| find(&paths.by_label, "", 0))
            .or_else(|| find(&paths.veritas, "vx", 2))
            .or_else(|| find(&paths.by_id, "", 0).filter(|_| self.by_id));
        let name = sanitize::fix_chart_name(name.as_deref().unwrap_or(disk));
        String::from_utf8_lossy(&name).into_owned()
    }

    /// Its first link in `by-id` that is not a uuid.
    fn id(&self, disk: &str) -> Option<String> {
        const SKIPPED: [&str; 5] = ["md-uuid-", "dm-uuid-", "nvme-eui.", "wwn-", "lvm-pv-uuid-"];
        let dir = Path::new(&self.paths.dev_disk).join("by-id");
        fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if SKIPPED.iter().any(|skipped| name.starts_with(skipped)) {
                return None;
            }
            let target = fs::read_link(entry.path()).ok()?;
            (target.file_name()? == disk).then_some(name)
        })
    }

    /// A file of `/sys/block/X/device`, without the space around it; None when there is nothing in it.
    fn attribute(&self, disk: &str, files: &[&str]) -> Option<String> {
        let dir = Path::new(&self.paths.sys_block).join(disk).join("device");
        let text = files
            .iter()
            .find_map(|file| read_once(&dir.join(file)).ok())?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }

    fn kind(&self, (major, minor): (u64, u64), disk: &str) -> Kind {
        let paths = &self.paths;
        let (major, minor) = (major.to_string(), minor.to_string());
        let info = |what| fill(&paths.device_info, &[&major, &minor, what]);
        if info("partition").exists() {
            return Kind::Partition;
        }
        let has_slaves =
            || fs::read_dir(info("slaves/")).is_ok_and(|mut entries| entries.next().is_some());
        if fill(&paths.virtual_device, &[disk]).exists() || has_slaves() {
            Kind::Virtual
        } else if fill(&paths.block_device, &[disk]).exists() {
            Kind::Physical
        } else {
            Kind::Unknown
        }
    }

    /// The id of an LVM volume also has its uuid, which stays when the number changes.
    fn chart_id(&self, disk: &str) -> String {
        if disk.starts_with("dm-") {
            let uuid = fill(&self.paths.virtual_device, &[disk]).join("dm/uuid");
            if let Ok(uuid) = read_once(&uuid)
                && let Some(uuid) = uuid.trim().strip_prefix("LVM-")
            {
                return format!("{disk}-{uuid}");
            }
        }
        disk.into()
    }

    pub fn discover(&self, device: (u64, u64), disk: &str) -> Found {
        let bcache = fill(&self.paths.bcache, &[disk]);
        Found {
            name: self.name(device, disk),
            chart_id: self.chart_id(disk),
            kind: self.kind(device, disk),
            by_id: self.id(disk),
            model: self.attribute(disk, &["model", "name"]),
            serial: self.attribute(disk, &["serial"]),
            bcache: bcache.is_dir().then_some(bcache),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parts_of_a_path_template_are_filled_in_order() {
        assert_eq!(
            fill("/sys/dev/block/%lu:%lu/%s", &["8", "1", "partition"]),
            PathBuf::from("/sys/dev/block/8:1/partition")
        );
        assert_eq!(fill("/a/%s/b%", &["x"]), PathBuf::from("/a/x/b%"));
    }
}
