// SPDX-License-Identifier: GPL-3.0-or-later
//! The timezone by the registry of Windows. The names of Windows are turned into those of the zone database with the
//! table that Windows brings, and the zone database is built into the program: Windows has none. So, other than in C, the
//! abbreviation and offset are those of the configured zone.

use std::env;
use std::path::PathBuf;
use std::ptr;

use jiff::tz::{TimeZone, TimeZoneDatabase};
use nd_sys::windows::registry::{number, text};
use windows_sys::Win32::Globalization::{GEO_ISO2, GEOCLASS_NATION, GetGeoInfoW, GetUserGeoID};
use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

use crate::timezone::{info_at, is_name_byte};
use crate::windows_facts::{without_summer_time, zone_of_windows};

const SETTINGS: &str = r"SYSTEM\CurrentControlSet\Control\TimeZoneInformation";
/// The table is some hundred KiB.
const MAPPING_MAX: u64 = 4 * 1024 * 1024;

/// Where the name of the timezone is looked for.
#[derive(Clone, Debug)]
pub struct Sources {
    /// `TimezoneMapping.xml`.
    mapping: PathBuf,
}

impl Sources {
    /// The files of this machine.
    pub fn system() -> Self {
        let root = env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        Self {
            mapping: PathBuf::from(root).join(r"Globalization\Time Zone\TimezoneMapping.xml"),
        }
    }

    /// The zone of the machine. `TZ` does not name it on Windows.
    pub(crate) fn current_name(&self, _tz: Option<&str>) -> Option<String> {
        let zone = text(SETTINGS, "TimeZoneKeyName").ok()?;
        let mapping = nd_files::read_text(&self.mapping, MAPPING_MAX).ok()?;
        let name: String = zone_of_windows(&mapping, &zone, &region())?
            .bytes()
            .filter(|c| is_name_byte(*c))
            .map(char::from)
            .collect();
        (!name.is_empty()).then_some(name)
    }

    /// A name that the database does not know may be a rule such as `JST-9`.
    pub(crate) fn named_at(&self, name: &str, now: i64) -> Option<(String, i32)> {
        let zone = TimeZoneDatabase::bundled()
            .get(name)
            .or_else(|_| TimeZone::posix(name))
            .ok()?;
        // the setting is that of the machine, and not of another zone that the user configured
        if has_no_summer_time() && self.current_name(None).is_some_and(|own| own == name) {
            without_summer_time(&zone, now)
        } else {
            info_at(&zone, now)
        }
    }

    pub(crate) fn local_at(&self, now: i64) -> Option<(String, i32)> {
        self.current_name(None)
            .and_then(|name| self.named_at(&name, now))
            // a zone without a name here: its offset is known, its abbreviation not
            .or_else(|| Some((String::new(), offset_of_machine()?)))
    }
}

/// The country of the user, as `US`; empty when none is set.
fn region() -> String {
    let mut buffer = [0u16; 8];
    // SAFETY: always safe to call; the room of the buffer is said, and no language is needed for the code
    let written = unsafe {
        let id = GetUserGeoID(GEOCLASS_NATION);
        GetGeoInfoW(id, GEO_ISO2, buffer.as_mut_ptr(), buffer.len() as i32, 0)
    };
    // with the zero at the end
    let length = usize::try_from(written).unwrap_or(0).saturating_sub(1);
    String::from_utf16_lossy(buffer.get(..length).unwrap_or_default())
}

/// Whether somebody switched off that the clock follows summer time.
fn has_no_summer_time() -> bool {
    number(SETTINGS, "DynamicDaylightTimeDisabled").is_ok_and(|disabled| disabled != 0)
}

/// Seconds east of UTC now.
fn offset_of_machine() -> Option<i32> {
    const STANDARD: u32 = 1;
    const DAYLIGHT: u32 = 2;
    let mut zone = TIME_ZONE_INFORMATION::default();
    // SAFETY: there is room for the answer
    let which = unsafe { GetTimeZoneInformation(ptr::from_mut(&mut zone)) };
    let more = match which {
        STANDARD => zone.StandardBias,
        DAYLIGHT => zone.DaylightBias,
        0 => 0,
        _ => return None,
    };
    zone.Bias.checked_add(more)?.checked_mul(-60)
}
