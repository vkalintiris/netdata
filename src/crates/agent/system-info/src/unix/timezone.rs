// SPDX-License-Identifier: GPL-3.0-or-later
//! The timezone by the files of a Unix system: `/etc/localtime`, `/etc/timezone` and the zone database.

use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use jiff::tz::TimeZone;

use crate::timezone::{info_at, is_name_byte};

const ZONEINFO: &str = "/usr/share/zoneinfo/";
/// What comes before the name in the link `/etc/localtime`. On macOS that leads to `/var/db/timezone/zoneinfo/`.
const BEFORE_NAME: &str = if cfg!(target_os = "macos") {
    "/zoneinfo/"
} else {
    ZONEINFO
};
/// `FILENAME_MAX` of C, which bounds the file of a name.
const NAME_MAX: u64 = 4096;
/// Zone files are a few KiB; more than this is not read.
const ZONE_FILE_MAX: u64 = 64 * 1024;

/// Where the name of the timezone is looked for.
#[derive(Clone, Debug)]
pub struct Sources {
    pub(crate) localtime: PathBuf,
    pub(crate) timezone_file: PathBuf,
    /// Where the zone files are: `TZDIR`.
    pub(crate) zoneinfo: PathBuf,
}

impl Sources {
    /// The files of this machine.
    pub fn system() -> Self {
        let zoneinfo = std::env::var_os("TZDIR")
            .filter(|d| !d.is_empty())
            .map_or_else(|| PathBuf::from(ZONEINFO), PathBuf::from);
        Self {
            localtime: PathBuf::from("/etc/localtime"),
            timezone_file: PathBuf::from(nd_sys::unix::TIMEZONE_NAME),
            zoneinfo,
        }
    }

    /// The name that `TZ` gives, unless it is a path, or else the files of the machine.
    pub(crate) fn current_name(&self, tz: Option<&str>) -> Option<String> {
        tz.filter(|tz| !tz.is_empty() && !tz.starts_with(':'))
            .map(str::to_string)
            .or_else(|| detect_name(self))
    }

    /// A name without a zone file may be a rule such as `JST-9`, which `TZ` allows.
    pub(crate) fn named_at(&self, name: &str, now: i64) -> Option<(String, i32)> {
        read_zone(&self.zoneinfo.join(name), now)
            .or_else(|| info_at(&TimeZone::posix(name).ok()?, now))
    }

    pub(crate) fn local_at(&self, now: i64) -> Option<(String, i32)> {
        read_zone(&self.localtime, now)
    }
}

/// `detect_system_timezone_name()`: from the target of `/etc/localtime`, else from `/etc/timezone`.
pub(crate) fn detect_name(sources: &Sources) -> Option<String> {
    // the link is authoritative: the file can lag behind it
    let from_link = std::fs::read_link(&sources.localtime)
        .ok()
        .and_then(|target| {
            let target = target.into_os_string().into_vec();
            let at = target
                .windows(BEFORE_NAME.len())
                .position(|w| w == BEFORE_NAME.as_bytes())?;
            let name = target.get(at + BEFORE_NAME.len()..)?.to_vec();
            (!name.is_empty()).then_some(name)
        });
    let raw = match from_link {
        Some(name) => name,
        None => nd_files::read(&sources.timezone_file, NAME_MAX).ok()?,
    };
    let name: String = raw
        .into_iter()
        .take_while(|&c| c != 0)
        .filter(|&c| is_name_byte(c))
        .map(char::from)
        .collect();
    (!name.is_empty()).then_some(name)
}

/// The abbreviation and offset at `now` that a zone file gives.
fn read_zone(path: &Path, now: i64) -> Option<(String, i32)> {
    let mut data = Vec::new();
    File::open(path)
        .ok()?
        .take(ZONE_FILE_MAX)
        .read_to_end(&mut data)
        .ok()?;
    info_at(&TimeZone::tzif("local", &data).ok()?, now)
}
