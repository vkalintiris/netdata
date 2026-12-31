// SPDX-License-Identifier: GPL-3.0-or-later
//! The chips and sensors that a scan found, and the reading of their values.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::Arc;

use nix::fcntl::{OFlag, openat};
use nix::sys::stat::Mode;

use crate::attribute::{Kind, Role};
use crate::bus::Bus;
use crate::config::Expr;

/// How deep attributes may refer to each other in `compute`; more is taken for a circle.
const MAX_DEPTH: u32 = 8;

/// A chip with at least one sensor.
#[derive(Debug)]
pub struct Chip {
    /// The name that `sensors(1)` prints and `sensors.conf` selects: `coretemp-isa-0000`.
    pub id: String,
    /// The first part of the id: what the driver calls itself.
    pub driver: String,
    pub bus: Bus,
    /// The directory of the attributes, as found: `/sys/class/hwmon/hwmon2`. The number in it may
    /// be given to another chip later, so nothing is read through it after the scan.
    pub path: PathBuf,
    /// The canonical directory of the device behind the chip. It stays the same between boots,
    /// unlike the number of `hwmon2`; virtual devices have none.
    pub device_path: Option<PathBuf>,
    /// The name of the device behind it, e.g. `coretemp.0`; virtual devices have none.
    pub device: Option<String>,
    /// The subsystem of that device, e.g. `platform`.
    pub subsystem: Option<String>,
    /// By kind, then by number.
    pub sensors: Vec<Sensor>,
}

/// One feature of a chip: a temperature, a fan, a voltage...
#[derive(Debug)]
pub struct Sensor {
    pub kind: Kind,
    /// `temp1`, `in0`: the stable identifier within the chip.
    pub feature: String,
    /// The name from `sensors.conf`, else from the driver, if it differs from `feature`.
    pub label: Option<String>,
    pub(crate) sources: Vec<(Role, Arc<Source>)>,
    pub(crate) variables: Arc<Variables>,
}

impl Sensor {
    /// Whether there is a readable attribute for this role.
    pub fn has(&self, role: Role) -> bool {
        self.sources.iter().any(|(r, _)| *r == role)
    }

    /// The value now; `None` if the sensor has no such attribute. An `Ok` value is finite.
    pub fn read(&self, role: Role) -> Option<Result<f64, ReadError>> {
        let (_, source) = self.sources.iter().find(|(r, _)| *r == role)?;
        Some(source.value(&self.variables, 0))
    }
}

/// Why there is no value now.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// The kernel refused: no data, a bus error, a device that is gone.
    #[error("cannot read {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("{0} holds no number")]
    NotANumber(PathBuf),
    #[error("compute divides by zero, or takes the logarithm of a negative number")]
    Undefined,
    #[error("compute refers to '{0}', which the chip cannot be asked for")]
    UnknownName(String),
    #[error("compute statements refer to each other in a circle")]
    Circle,
    #[error("compute gives no finite number")]
    Infinite,
}

/// The attributes of a chip by file name, for expressions that refer to them.
pub(crate) type Variables = HashMap<String, Arc<Source>>;

/// One attribute file and how its number becomes a value.
#[derive(Debug)]
pub(crate) struct Source {
    /// The directory of the chip, held open since the scan: when the chip is gone, reading fails,
    /// whatever else has taken its path.
    pub directory: Arc<OwnedFd>,
    pub name: String,
    /// For messages.
    pub path: PathBuf,
    pub divisor: f64,
    pub compute: Option<Arc<Expr>>,
}

impl Source {
    fn value(&self, variables: &Variables, depth: u32) -> Result<f64, ReadError> {
        if depth >= MAX_DEPTH {
            return Err(ReadError::Circle);
        }
        let raw = self.number()? / self.divisor;
        let Some(expr) = &self.compute else {
            return Ok(raw);
        };
        let value = expr.eval(raw, &mut |name| match variables.get(name) {
            Some(source) => source.value(variables, depth + 1),
            None => Err(ReadError::UnknownName(name.to_owned())),
        })?;
        if value.is_finite() {
            Ok(value)
        } else {
            Err(ReadError::Infinite)
        }
    }

    /// Opens the file for every reading: an attribute is generated when read, and a held file
    /// would cost one descriptor for each of hundreds of attributes.
    fn number(&self) -> Result<f64, ReadError> {
        let failed = |source| ReadError::Io {
            path: self.path.clone(),
            source,
        };
        let mut buffer = [0_u8; 64];
        let flags = OFlag::O_RDONLY | OFlag::O_CLOEXEC;
        let length = openat(&*self.directory, self.name.as_str(), flags, Mode::empty())
            .map_err(io::Error::from)
            .and_then(|file| File::from(file).read(&mut buffer))
            .map_err(failed)?;

        buffer
            .get(..length)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .and_then(|text| text.trim().parse::<f64>().ok())
            .filter(|number| number.is_finite())
            .ok_or_else(|| ReadError::NotANumber(self.path.clone()))
    }
}
