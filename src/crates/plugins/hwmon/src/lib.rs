// SPDX-License-Identifier: GPL-3.0-or-later
//! The hardware sensors that Linux shows under /sys/class/hwmon.
//!
//! It does the part of libsensors that monitoring needs: it finds the chips and names them as
//! `sensors(1)` does, reads their values, and applies the `label`, `compute`, `ignore`, `chip` and
//! `bus` statements of `sensors.conf`. It never writes to a chip: `set` statements are checked and
//! dropped, as they act only through `sensors -s`.
//!
//! # Use
//!
//! ```no_run
//! use std::path::Path;
//! use hwmon::{Config, ConfigDirs, Role};
//!
//! let (config, warnings) = Config::load(&ConfigDirs {
//!     system: "/etc".into(),
//!     netdata_user: "/etc/netdata".into(),     // $NETDATA_CONFIG_DIR
//!     netdata_stock: "/usr/lib/netdata/conf.d".into(), // $NETDATA_STOCK_CONFIG_DIR
//! });
//! for warning in &warnings {
//!     eprintln!("{warning}");
//! }
//!
//! // Once: which chips and sensors there are. It opens no file that it keeps open.
//! let chips = hwmon::scan(Path::new("/sys"), &config)?;
//!
//! // Every cycle: read what you need. Each call reads the file anew.
//! for chip in &chips {
//!     for sensor in &chip.sensors {
//!         match sensor.read(Role::Input) {
//!             None => {}           // this sensor has no such attribute
//!             Some(Ok(value)) => println!("{} {} {value}", chip.id, sensor.feature),
//!             Some(Err(error)) => println!("no value now: {error}"),
//!         }
//!     }
//! }
//! # Ok::<(), std::io::Error>(())
//! ```
//!
//! # What the caller has to know
//!
//! - Values are in volts, rpm, degrees Celsius, watts, joules, amperes and percent, after
//!   `compute`. Alarms and faults are numbers too: raised when greater than zero.
//! - Every feature of a known [`Kind`] is a [`Sensor`], also one with nothing to read (a fan with
//!   only a divisor, an intrusion switch without `alarm`). [`Sensor::has`] tells what there is.
//! - An error of [`Sensor::read`] means "no value now": a disabled input, a bus that did not answer,
//!   a removed device, a `compute` that cannot be applied. Ask again next cycle, or give up on the
//!   attribute, as fits the chart.
//! - For charts and tables: a sensor is named by [`Kind::name`], [`Chip::id`], [`Sensor::feature`]
//!   and, if there is one, [`Sensor::label`]; `driver`, `path`, `device` and `subsystem` of its
//!   [`Chip`] describe it. Chart ids still have to be made safe for netdata.
//! - Chips are the ones that existed at [`scan`]. Scan again to see new ones. The sensors of one that
//!   is gone fail to read, also when another chip got its `hwmonN`.
//! - [`Chip::id`] is not always unique: two virtual devices of one driver share it (`x-virtual-0`).
//!   [`Chip::path`] tells them apart.
//! - `sysfs` is `/sys`; tests give a tree of their own.
//!
//! # The way of the data
//!
//! [`Config::load`] picks the files and parses them into chip blocks. [`scan`] walks
//! `class/hwmon`, finds the bus of each chip ([`Chip::id`] comes from it), groups the attribute
//! files into features, asks the configuration for ignores, labels and computes, and keeps the
//! paths. [`Sensor::read`] reads one file and applies the expression.

mod attribute;
mod bus;
mod config;
mod scan;
mod sensor;

pub use attribute::{Kind, Role};
pub use bus::{Bus, BusKind};
pub use config::{Config, ConfigDirs, Warning};
pub use scan::scan;
pub use sensor::{Chip, ReadError, Sensor};
