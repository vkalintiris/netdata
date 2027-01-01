// SPDX-License-Identifier: GPL-3.0-or-later
//! What Windows says about disks and volumes, and how their modules start. Every call may hang.

use std::{io, os::windows::fs::MetadataExt, path::Path, sync::Arc};

use nd_sys::windows::{
    DriveKind, device_of_volume, disks, drive_kind, file_system, paths_of_volume, volume_at,
    volume_space, volumes,
};

use super::{
    disks::{Disks, Model},
    registry::{Scan, Shared, Volume},
    volumes::{FileSystem, Look, Machine, NOWHERE, OPTICAL, Space, Volumes},
};
use crate::modules::windows::{Collector, Env, ModuleDef, windows_module};
use crate::{Failure, Module};

pub(in crate::modules::windows) const DISKS: ModuleDef = windows_module::<Disks>("PerflibStorage");
pub(in crate::modules::windows) const VOLUMES: ModuleDef = ModuleDef {
    job: "PerflibStorage volumes",
    thread: "P[windows disks]",
    ..windows_module::<Volumes>("PerflibStorage")
};

impl Collector for Disks {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self::new(env, models)))
    }
}

impl Collector for Volumes {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self::new(env, Arc::new(Windows))))
    }
}

/// The attribute of a directory that leads elsewhere.
const REPARSE_POINT: u32 = 0x400;

fn models() -> io::Result<Vec<Model>> {
    let disks = disks()?.into_iter();
    Ok(disks.map(|disk| (disk.number, disk.model)).collect())
}

struct Windows;

impl Machine for Windows {
    fn scan(&self) -> io::Result<Scan> {
        let mut scan = Scan {
            is_complete: true,
            ..Scan::default()
        };
        for id in volumes()? {
            match id {
                Ok(id) => scan.volumes.push(Volume {
                    device: device_of_volume(&id).ok(),
                    paths: paths_of_volume(&id).ok(),
                    id,
                }),
                Err(_) => scan.is_complete = false,
            }
        }
        if shared(&mut scan).is_err() {
            scan.is_complete = false;
        }
        Ok(scan)
    }

    fn look(&self, path: &Path) -> io::Result<Look> {
        let drive = match drive_kind(path)? {
            DriveKind::Unknown => "unknown",
            DriveKind::NoRoot => NOWHERE,
            DriveKind::Removable => "removable",
            DriveKind::Fixed => "fixed",
            DriveKind::Remote => "remote",
            DriveKind::Optical => OPTICAL,
            DriveKind::RamDisk => "ramdisk",
        };
        if drive == OPTICAL {
            // it has no chart, and its disc need not turn for that
            let nothing = || io::Error::from(io::ErrorKind::Unsupported);
            return Ok(Look {
                drive,
                space: Err(nothing()),
                file_system: Err(nothing()),
            });
        }
        Ok(Look {
            drive,
            space: volume_space(path).map(|space| Space {
                free: space.free,
                total: space.total,
            }),
            file_system: file_system(path).map(|f| FileSystem {
                name: f.name,
                serial: f.serial,
                is_read_only: f.is_read_only,
            }),
        })
    }
}

/// The shared volumes of a cluster are directories beside that of Windows. Most machines have none.
fn shared(scan: &mut Scan) -> io::Result<()> {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let directory = format!(r"{drive}\ClusterStorage");
    let entries = match std::fs::read_dir(&directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        if entry.metadata()?.file_attributes() & REPARSE_POINT == 0 {
            continue;
        }
        let path = format!(r"{directory}\{}", entry.file_name().to_string_lossy());
        let id = volume_at(Path::new(&path)).ok();
        // a mount point without its volume may be there under another name already
        if id.is_none() && entry.file_type()?.is_symlink() {
            scan.is_complete = false;
            continue;
        }
        scan.shared.push(Shared { id, path });
    }
    Ok(())
}
