// SPDX-License-Identifier: GPL-3.0-or-later
//! Walks sysfs and builds the chips.
//!
//! The layouts that exist: attributes in the directory of the hwmon class device (the usual one),
//! or in the directory of the device behind it (old drivers), or no class at all and only the
//! devices of the i2c bus (kernels before 2.6.14).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nix::fcntl::{OFlag, open};
use nix::sys::stat::Mode;

use crate::attribute::{self, Attribute};
use crate::bus::{self, Bus};
use crate::config::{ChipName, Config};
use crate::sensor::{Chip, Sensor, Source, Variables};

/// Enough for any real chain of parent devices.
const MAX_PARENTS: usize = 32;

/// Finds the chips under `sysfs` (`/sys`) and what `config` says about them. A system without
/// sensors gives an empty list.
pub fn scan(sysfs: &Path, config: &Config) -> io::Result<Vec<Chip>> {
    let scanner = Scanner {
        sysfs,
        config,
        adapters: adapters(sysfs)?,
    };

    let chips = match entries(&sysfs.join("class/hwmon"))? {
        Some(devices) => devices
            .iter()
            .filter_map(|path| scanner.class_device(path))
            .collect(),
        None => entries(&sysfs.join("bus/i2c/devices"))?
            .unwrap_or_default()
            .iter()
            .filter_map(|path| scanner.chip(path, Some(path)))
            .collect::<Vec<_>>(),
    };

    Ok(chips
        .into_iter()
        .filter(|chip| !chip.sensors.is_empty())
        .collect())
}

/// The entries of a directory, numbered ones in their order; `None` if there is no directory.
fn entries(dir: &Path) -> io::Result<Option<Vec<PathBuf>>> {
    let listing = match fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut paths = listing
        .map(|entry| entry.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.retain(|path| !base_name(path).starts_with('.'));
    // hwmon10 after hwmon9
    paths.sort_by_key(|path| (path.as_os_str().len(), path.clone()));
    Ok(Some(paths))
}

/// The i2c adapters, as number and name.
fn adapters(sysfs: &Path) -> io::Result<Vec<(u32, String)>> {
    let devices = match entries(&sysfs.join("class/i2c-adapter"))? {
        Some(devices) => devices,
        None => entries(&sysfs.join("bus/i2c/devices"))?.unwrap_or_default(),
    };
    Ok(devices
        .iter()
        .filter_map(|path| {
            let number = base_name(path).strip_prefix("i2c-")?.parse().ok()?;
            let name =
                line_of(&path.join("name")).or_else(|| line_of(&path.join("device/name")))?;
            (number != 9191).then_some((number, name))
        })
        .collect())
}

fn base_name(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
}

/// The content of an attribute that holds one line of text.
fn line_of(path: &Path) -> Option<String> {
    let mut bytes = fs::read(path).ok()?;
    bytes.pop()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The device behind a directory. Only a link counts: an SDIO function has a file `device` with a
/// number.
fn device_of(dir: &Path) -> Option<PathBuf> {
    let link = dir.join("device");
    fs::read_link(&link).ok()?;
    fs::canonicalize(link).ok()
}

/// The last part of what a symbolic link points to.
fn link_name(path: &Path) -> Option<String> {
    let target = fs::read_link(path).ok()?;
    Some(target.file_name()?.to_string_lossy().into_owned())
}

struct Scanner<'a> {
    sysfs: &'a Path,
    config: &'a Config,
    adapters: Vec<(u32, String)>,
}

impl Scanner<'_> {
    fn class_device(&self, path: &Path) -> Option<Chip> {
        match device_of(path) {
            Some(device) => self
                .chip(path, Some(&device))
                .or_else(|| self.chip(&device, Some(&device))),
            None => self.chip(path, None),
        }
    }

    /// The chip whose attributes are in `dir`, if it is one: it has a name and an attribute.
    fn chip(&self, dir: &Path, device: Option<&Path>) -> Option<Chip> {
        let flags = OFlag::O_PATH | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
        let directory = Arc::new(open(dir, flags, Mode::empty()).ok()?);
        let driver = line_of(&dir.join("name"))?;
        let files = attribute_files(dir);
        if files.is_empty() {
            return None;
        }

        let bus = device.and_then(|d| self.bus_of(d)).unwrap_or(Bus::VIRTUAL);
        let name = ChipName {
            driver: &driver,
            bus,
            adapters: &self.adapters,
        };
        let sensors = self.sensors(dir, &directory, &name, &files);

        Some(Chip {
            id: bus.chip_id(&driver),
            bus,
            path: dir.to_owned(),
            device_path: device.map(Path::to_owned),
            device: link_name(&dir.join("device")),
            subsystem: link_name(&dir.join("device/subsystem")),
            sensors,
            driver,
        })
    }

    /// The bus of the device, or of the nearest parent that tells it.
    fn bus_of(&self, device: &Path) -> Option<Bus> {
        let mut device = device.to_owned();
        for _ in 0..MAX_PARENTS {
            // `bus` is what kernels up to 2.6.17 have in place of `subsystem`.
            let subsystem =
                link_name(&device.join("subsystem")).or_else(|| link_name(&device.join("bus")));
            let found = bus::classify(base_name(&device), subsystem.as_deref(), |number| {
                let adapter = self
                    .sysfs
                    .join(format!("class/i2c-adapter/i2c-{number}/device/name"));
                line_of(&adapter).is_some_and(|name| name.starts_with("ISA "))
            });
            if found.is_some() {
                return found;
            }
            device = device_of(&device)?;
        }
        None
    }

    fn sensors(
        &self,
        dir: &Path,
        directory: &Arc<OwnedFd>,
        chip: &ChipName<'_>,
        files: &[(String, bool)],
    ) -> Vec<Sensor> {
        let mut variables = Variables::new();
        let mut features = BTreeMap::new();
        let mut computes = HashMap::new();

        for (file, readable) in files {
            let Some(Attribute {
                feature,
                kind,
                channel,
                role,
                divisor,
                computed,
            }) = attribute::parse(file)
            else {
                continue;
            };

            let source = readable.then(|| {
                let compute = computed
                    .then(|| {
                        computes
                            .entry(feature)
                            .or_insert_with(|| self.config.compute(chip, feature))
                            .clone()
                    })
                    .flatten();
                Arc::new(Source {
                    directory: Arc::clone(directory),
                    name: file.clone(),
                    path: dir.join(file),
                    divisor,
                    compute,
                })
            });
            if let Some(source) = &source {
                variables.insert(file.clone(), Arc::clone(source));
            }

            if let Some(kind) = kind {
                let (_, sources) = features
                    .entry((kind, channel))
                    .or_insert_with(|| (feature, Vec::new()));
                // `ignore temp1_min` takes one attribute away; expressions may still refer to it
                let wanted = |_: &(_, _)| !self.config.ignores(chip, file);
                if let Some((role, source)) = role.zip(source).filter(wanted) {
                    sources.push((role, source));
                }
            }
        }

        let variables = Arc::new(variables);
        features
            .into_iter()
            .filter(|(_, (feature, _))| !self.config.ignores(chip, feature))
            .map(|((kind, _), (feature, sources))| {
                let label = match self.config.label(chip, feature) {
                    Some(label) => Some(label.to_owned()),
                    None => line_of(&dir.join(format!("{feature}_label"))),
                };
                Sensor {
                    kind,
                    feature: feature.to_owned(),
                    label: label.filter(|label| label != feature),
                    sources,
                    variables: Arc::clone(&variables),
                }
            })
            .collect()
    }
}

/// The sensor attributes of a directory, sorted by name, each with whether it can be read.
fn attribute_files(dir: &Path) -> Vec<(String, bool)> {
    let Ok(listing) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<_> = listing
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            attribute::parse(&name)?;
            // What the mode says, not what we may: root may read a write-only attribute too.
            let readable = entry
                .metadata()
                .is_ok_and(|m| m.permissions().mode() & 0o400 != 0);
            Some((name, readable))
        })
        .collect();
    files.sort();
    files
}
