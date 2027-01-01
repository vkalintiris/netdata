// SPDX-License-Identifier: GPL-3.0-or-later
//! The timezone of the machine: its name, its abbreviation and its offset from UTC now.

use jiff::Timestamp;
use jiff::tz::TimeZone;

pub use crate::system::timezone::Sources;

/// The size of the C abbreviation buffers.
const ABBREVIATION_MAX: usize = 63;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timezone {
    pub name: String,
    pub abbreviation: String,
    /// Seconds east of UTC.
    pub offset: i32,
    /// The name is one of the zone database, not an abbreviation from the C library.
    pub(crate) is_tzdb_name: bool,
    /// The user set `[global] timezone`.
    pub(crate) user_configured: bool,
}

/// What the machine says, before the configuration has its say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detected {
    /// The default of `[global] timezone`.
    pub name: String,
    pub(crate) is_tzdb_name: bool,
}

pub(crate) fn is_name_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"_/-+".contains(&c)
}

/// `timezone_name_is_safe_tzdb_path()`: relative, and without dots.
pub(crate) fn is_safe_tzdb_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('/') && name.bytes().all(is_name_byte)
}

/// An abbreviation holds no `/` and nothing outside the name characters.
fn is_abbreviation(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= ABBREVIATION_MAX
        && !text.contains('/')
        && text.bytes().all(is_name_byte)
}

/// `get_system_timezone()` up to the configuration. `tz` is the `TZ` of the daemon, which is
/// `[environment variables] TZ` (default `:/etc/localtime`) when the environment has none.
pub fn detect(sources: &Sources, tz: Option<&str>, now: i64) -> Detected {
    if let Some(name) = sources.current_name(tz) {
        let name = if is_safe_tzdb_name(&name) {
            name
        } else {
            tracing::error!("TIMEZONE: detected unsafe tzdb timezone '{name}', ignoring");
            "unknown".to_string()
        };
        return Detected {
            name,
            is_tzdb_name: true,
        };
    }

    // without a name, the abbreviation of the local zone stands in for it
    let name = sources
        .local_at(now)
        .map(|(abbreviation, _)| abbreviation)
        .filter(|a| is_abbreviation(a))
        .unwrap_or_else(|| "unknown".to_string());
    Detected {
        name,
        is_tzdb_name: false,
    }
}

impl Detected {
    /// Applies the `[global] timezone` of `netdata.conf`, `None` when the file does not set it. An empty value
    /// counts as not set. A value the user set is taken for a name of the zone database.
    pub fn resolve(&self, sources: &Sources, configured: Option<&str>, now: i64) -> Timezone {
        let configured = configured.filter(|c| !c.is_empty());
        let user_configured = configured.is_some();
        zone_at(
            sources,
            configured.unwrap_or(&self.name),
            self.is_tzdb_name || user_configured,
            user_configured,
            now,
        )
    }
}

impl Timezone {
    /// The timezone at `now`, to be asked for every half hour: summer time begins and ends, and the zone of the machine
    /// can change. A name that the user configured stays. `tz` is as in [`detect`].
    pub fn refreshed(&self, sources: &Sources, tz: Option<&str>, now: i64) -> Self {
        let detected = if self.user_configured {
            None
        } else {
            sources
                .current_name(tz)
                .filter(|name| is_safe_tzdb_name(name))
        };
        match detected {
            Some(name) => zone_at(sources, &name, true, false, now),
            None => zone_at(
                sources,
                &self.name,
                self.is_tzdb_name,
                self.user_configured,
                now,
            ),
        }
    }
}

/// A name without a zone file may be a rule such as `JST-9`, which `TZ` allows. A zone that cannot be read gives the
/// abbreviation and offset of the local zone.
fn zone_at(
    sources: &Sources,
    name: &str,
    is_tzdb_name: bool,
    user_configured: bool,
    now: i64,
) -> Timezone {
    let named = (is_tzdb_name && is_safe_tzdb_name(name))
        .then(|| sources.named_at(name, now))
        .flatten();
    let (abbreviation, offset) = match named.or_else(|| sources.local_at(now)) {
        Some((abbreviation, offset)) if is_abbreviation(&abbreviation) => (abbreviation, offset),
        Some((_, offset)) => ("UTC".to_string(), offset),
        None => ("UTC".to_string(), 0),
    };
    Timezone {
        name: name.to_string(),
        abbreviation,
        offset,
        is_tzdb_name,
        user_configured,
    }
}

/// The abbreviation and offset of a zone at `now`.
pub(crate) fn info_at(zone: &TimeZone, now: i64) -> Option<(String, i32)> {
    let info = zone.to_offset_info(Timestamp::from_second(now).ok()?);
    Some((info.abbreviation().to_string(), info.offset().seconds()))
}

#[cfg(all(test, unix))]
mod tests;
