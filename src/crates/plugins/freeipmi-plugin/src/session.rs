// SPDX-License-Identifier: GPL-3.0-or-later
//! [`Bmc`] over `libipmimonitoring`: one context, and so one session with the controller, for each read. Each thread has
//! its own [`Session`].

use std::{
    ffi::{CStr, CString},
    os::unix::ffi::OsStrExt,
    path::Path,
};

use crate::{
    bmc::{Bmc, Reading},
    ffi::{Connection, Context, Ipmi},
    options::{Options, event_flags, sensor_flags},
};

/// The library puts the host of the controller and the name of this one into the file name. Sensors and events have
/// files of their own, since two threads write them.
const SENSORS_CACHE: &CStr = c".netdata-freeipmi-sensors-%H-on-%L.sdr";
const EVENTS_CACHE: &CStr = c".netdata-freeipmi-sel-%H-on-%L.sdr";

pub struct Session {
    ipmi: &'static Ipmi,
    connection: Connection,
    cache_directory: CString,
    sensor_config: Option<CString>,
    sel_config: Option<CString>,
    sensor_flags: u32,
    event_flags: u32,
    reread_sdr_cache: bool,
}

impl Session {
    pub fn new(ipmi: &'static Ipmi, options: &Options, cache_directory: &Path) -> Self {
        Self {
            ipmi,
            connection: options.connection.clone(),
            cache_directory: CString::new(cache_directory.as_os_str().as_bytes())
                .unwrap_or_default(),
            sensor_config: options.sensor_config.clone(),
            sel_config: options.sel_config.clone(),
            sensor_flags: options.sensor_flags,
            event_flags: options.event_flags,
            reread_sdr_cache: options.reread_sdr_cache,
        }
    }

    fn context(&self, cache: &CStr) -> Result<Context, String> {
        let mut context = self.ipmi.context()?;
        context.sdr_cache(&self.cache_directory, cache)?;
        Ok(context)
    }
}

impl Bmc for Session {
    fn sensors(&mut self) -> Result<Vec<Reading>, String> {
        let flags = self.sensor_flags;
        // the cache of an earlier run is thrown away once: the hardware may have changed since
        if !self.reread_sdr_cache {
            self.sensor_flags &= !sensor_flags::REREAD_SDR_CACHE;
        }
        let mut context = self.context(SENSORS_CACHE)?;
        context.sensor_config(self.sensor_config.as_deref())?;
        context.sensors(&self.connection, flags)
    }

    fn event_count(&mut self) -> Result<u32, String> {
        let flags = self.event_flags;
        if !self.reread_sdr_cache {
            self.event_flags &= !event_flags::REREAD_SDR_CACHE;
        }
        let mut context = self.context(EVENTS_CACHE)?;
        context.sel_config(self.sel_config.as_deref())?;
        context.event_count(&self.connection, flags)
    }
}
